//! PPTX (Office Open XML presentation) → IR.
//!
//! Decisions:
//! - Same approach as DOCX: read the package directly with `zip` + the bounded
//!   XML event stream ([`Pull`], no tree); every part goes through [`ZipGuard`].
//!   No third-party PPTX crate. Handlers take the first child of a name where
//!   a tree lookup would, and bullets defaulted by the placeholder kind are
//!   resolved once the whole shape is read, so output matches the tree walk.
//!   A slide's relationships are read when its `p:sld` start tag is reached.
//! - Slides follow `p:sldIdLst` order in `presentation.xml` (the order a viewer
//!   shows), resolved through the presentation's relationships. Each slide is a
//!   `## Slide N: <title>` section; shapes render in `spTree` document order.
//! - Text in body/content placeholders renders as a bulleted list (nesting from
//!   `a:pPr@lvl`) unless a paragraph says `a:buNone`; free text boxes render as
//!   paragraphs unless a paragraph declares a bullet. `a:buAutoNum` → ordered.
//! - Tables (`a:tbl` in a graphic frame) → GFM tables, first row = header;
//!   `gridSpan`/`rowSpan` kept, merge-continuation cells dropped.
//! - Speaker notes (body placeholder of the notes slide) render under
//!   `### Notes`: they often carry the content a presenter says out loud.
//! - Hidden slides (`p:sld@show="0"`) are skipped by default with a
//!   `hidden_slide_skipped` warning, like hidden sheets (content invisible to a
//!   viewer is a prompt-injection vector); opt in with `include_hidden_content`.
//! - Zero-width spaces (U+200B) and BOMs (U+FEFF) in run text are dropped:
//!   PowerPoint leaves them at paragraph ends, they are invisible, and they
//!   break exact matching of cells and words downstream.
//! - Skipped: pictures, charts, SmartArt, media, comments, slide masters and
//!   layouts (template text), and macros (`vbaProject.bin` is never read).

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use crate::archive::{ArchiveError, ZipGuard};
use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::{Warning, WarningCode};
use crate::ir::{Document, Node, Source, TableCell};
use crate::limits::Budget;
use crate::ooxml::{
    Fmt, ListEntry, Relationship, Seg, build_inline, build_list, core_title, is_blank,
    parse_rels_stream, plain_text, rel_target_by_type, resolve_target, split_dir, table_cell,
};
use crate::xml::{Ev, Pull, Tag, XmlError, each_child, find_first, first};

/// Result of parsing a PPTX package.
pub(crate) struct PptxOutput {
    pub doc: Document,
    pub title: Option<String>,
    pub warnings: Vec<Warning>,
    pub slides: usize,
    pub tables: usize,
}

/// Deepest `a:pPr@lvl` honoured (PresentationML allows 0–8).
const MAX_LEVEL: u32 = 8;
/// Largest table span kept (matches DOCX `gridSpan` clamp).
const MAX_SPAN: u32 = 64;

fn archive_err(e: ArchiveError) -> Error {
    match e {
        ArchiveError::Limit(m) => Error::ResourceLimit(m),
        ArchiveError::Invalid(m) => Error::PptxExtract(m),
    }
}

fn xml_err(part: &str, e: XmlError) -> Error {
    match e {
        XmlError::Limit(m) => Error::ResourceLimit(crate::limits::LimitExceeded::new(
            m.kind,
            format!("{part}: {}", m.detail),
        )),
        XmlError::Invalid(m) => Error::PptxExtract(format!("{part}: {m}")),
    }
}

/// Bounded part reader: archive limits, then a [`Pull`] stream with nesting
/// depth, node count and deadline.
struct Parts<'z, 'b> {
    zip: ZipGuard<'z>,
    max_depth: usize,
    budget: &'b Budget,
}

impl<'b> Parts<'_, 'b> {
    fn read(&mut self, path: &str) -> Result<Option<Vec<u8>>, Error> {
        self.zip.read(path).map_err(archive_err)
    }

    fn pull<'a>(&self, bytes: &'a [u8]) -> Pull<'a, 'b> {
        Pull::new(bytes, self.max_depth, self.budget)
    }

    /// Stream a part through `f`; a missing part gives `T::default()`.
    fn with<T: Default>(
        &mut self,
        path: &str,
        f: impl FnOnce(&mut Pull<'_, 'b>) -> Result<T, XmlError>,
    ) -> Result<T, Error> {
        match self.read(path)? {
            Some(bytes) => f(&mut self.pull(&bytes)).map_err(|e| xml_err(path, e)),
            None => Ok(T::default()),
        }
    }

    /// Relationships of `part` (`dir/_rels/file.rels`).
    fn part_rels(&mut self, part: &str) -> Result<HashMap<String, Relationship>, Error> {
        let (dir, file) = split_dir(part);
        self.with(&format!("{dir}/_rels/{file}.rels"), parse_rels_stream)
    }
}

/// Internal part a relationship id points to, if its type ends with `suffix`.
fn internal_target(
    rels: &HashMap<String, Relationship>,
    id: &str,
    suffix: &str,
    base_dir: &str,
) -> Option<String> {
    rels.get(id)
        .filter(|r| !r.external && r.rel_type.ends_with(suffix))
        .map(|r| resolve_target(base_dir, &r.target))
}

// ─── Text ───────────────────────────────────────────────────────────

fn attr_on(t: &Tag<'_>, name: &str) -> bool {
    matches!(t.attr(name).as_deref(), Some("1" | "true"))
}

/// Placeholder kind of a shape (`p:nvSpPr/p:nvPr/p:ph`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Placeholder {
    /// Not a placeholder: a free text box.
    None,
    Title,
    /// Body / content placeholder: bulleted by default.
    Body,
    /// Subtitle, date, footer, slide number and other text placeholders.
    Other,
}

/// Placeholder kind from the `nvSpPr` just started (first `nvPr`, first `ph`).
fn placeholder(p: &mut Pull<'_, '_>) -> Result<Placeholder, XmlError> {
    let mut kind = None;
    each_child(p, |p, nv| {
        if kind.is_some() || nv.local() != "nvPr" {
            return p.skip();
        }
        let mut found = None;
        each_child(p, |p, ph| {
            if found.is_none() && ph.local() == "ph" {
                found = Some(match ph.attr("type").as_deref() {
                    Some("title" | "ctrTitle") => Placeholder::Title,
                    // A placeholder without a type is the generic content placeholder.
                    None | Some("body" | "obj") => Placeholder::Body,
                    _ => Placeholder::Other,
                });
            }
            p.skip()
        })?;
        kind = Some(found.unwrap_or(Placeholder::None));
        Ok(())
    })?;
    Ok(kind.unwrap_or(Placeholder::None))
}

/// List-item decision of a paragraph: from its `a:pPr`, or the shape's default
/// (known only once the whole shape is read).
#[derive(Clone, Copy)]
enum Bullet {
    Default,
    Explicit(Option<(bool, Option<u64>)>),
}

struct Para {
    inline: Vec<Node>,
    level: u32,
    bullet: Bullet,
}

impl Para {
    fn bullet(&self, default_bullet: bool) -> Option<(bool, Option<u64>)> {
        match self.bullet {
            Bullet::Explicit(b) => b,
            Bullet::Default => default_bullet.then_some((false, None)),
        }
    }
}

struct SlideCtx<'a> {
    rels: &'a HashMap<String, Relationship>,
}

/// Run text without zero-width spaces and BOMs (see the module decisions).
fn visible(text: Cow<'_, str>) -> Cow<'_, str> {
    if text.contains(INVISIBLE) {
        Cow::Owned(text.replace(INVISIBLE, ""))
    } else {
        text
    }
}

const INVISIBLE: [char; 2] = ['\u{200B}', '\u{FEFF}'];

/// `a:pPr`: level and explicit bullet.
fn para_props(p: &mut Pull<'_, '_>, t: &Tag<'_>) -> Result<(u32, Bullet), XmlError> {
    let level = t
        .attr("lvl")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0u32)
        .min(MAX_LEVEL);
    let (mut none, mut auto, mut chr) = (false, None, false);
    each_child(p, |p, c| {
        match c.local() {
            "buNone" => none = true,
            "buAutoNum" => first(&mut auto, c.attr("startAt").and_then(|s| s.parse().ok())),
            "buChar" | "buBlip" => chr = true,
            _ => {}
        }
        p.skip()
    })?;
    let bullet = if none {
        Bullet::Explicit(None)
    } else if let Some(start) = auto {
        Bullet::Explicit(Some((true, start)))
    } else if chr {
        Bullet::Explicit(Some((false, None)))
    } else {
        Bullet::Default
    };
    Ok((level, bullet))
}

impl SlideCtx<'_> {
    /// `a:r` / `a:fld` just started: a text segment if it has an `a:t`.
    fn run<'a>(&self, p: &mut Pull<'a, '_>) -> Result<Option<Seg<'a>>, XmlError> {
        let mut rpr: Option<(Fmt, Option<String>)> = None;
        let mut text: Option<Cow<'a, str>> = None;
        each_child(p, |p, c| match c.local() {
            "rPr" if rpr.is_none() => {
                let fmt = Fmt {
                    bold: attr_on(&c, "b"),
                    italic: attr_on(&c, "i"),
                    strike: c.attr("strike").is_some_and(|s| s != "noStrike"),
                };
                let mut link = None;
                each_child(p, |p, h| {
                    if h.local() == "hlinkClick" {
                        first(&mut link, h.attr_prefixed("id").map(Cow::into_owned));
                    }
                    p.skip()
                })?;
                rpr = Some((fmt, link.flatten()));
                Ok(())
            }
            "t" if text.is_none() => {
                text = Some(p.text()?);
                Ok(())
            }
            _ => p.skip(),
        })?;
        let Some(text) = text else { return Ok(None) };
        let (fmt, id) = rpr.unwrap_or_default();
        let link = id
            .and_then(|id| self.rels.get(&id).filter(|r| r.external))
            .map(|rel| Rc::from(rel.target.replace(' ', "%20")));
        Ok(Some(Seg::Text {
            text: visible(text),
            fmt,
            link,
        }))
    }

    /// `a:p` just started.
    fn paragraph(&self, p: &mut Pull<'_, '_>) -> Result<Para, XmlError> {
        let mut segs = Vec::new();
        let mut ppr: Option<(u32, Bullet)> = None;
        each_child(p, |p, c| {
            match c.local() {
                "r" | "fld" => {
                    if let Some(seg) = self.run(p)? {
                        segs.push(seg);
                    }
                }
                "br" => {
                    p.skip()?;
                    segs.push(Seg::Break { link: None });
                }
                // Equations: `mc:Choice` holds `a14:m` with Office Math; the fallback
                // is a picture of it.
                "AlternateContent" => {
                    let mut seen = false;
                    each_child(p, |p, ch| {
                        if seen || ch.local() != "Choice" {
                            return p.skip();
                        }
                        seen = true;
                        let choice = p.subtree(&ch)?;
                        let math = choice.find("oMathPara").or_else(|| choice.find("oMath"));
                        if let Some(math) = math {
                            let tex = crate::omml::to_tex(math);
                            if !tex.is_empty() {
                                segs.push(Seg::Math { tex, link: None });
                            }
                        }
                        Ok(())
                    })?;
                }
                "pPr" if ppr.is_none() => ppr = Some(para_props(p, &c)?),
                _ => p.skip()?,
            }
            Ok(())
        })?;
        let (level, bullet) = ppr.unwrap_or((0, Bullet::Default));
        Ok(Para {
            inline: build_inline(segs),
            level,
            bullet,
        })
    }

    /// Paragraphs of the `txBody` just started, blank ones dropped.
    fn paragraphs(&self, p: &mut Pull<'_, '_>) -> Result<Vec<Para>, XmlError> {
        let mut out = Vec::new();
        each_child(p, |p, c| {
            if c.local() != "p" {
                return p.skip();
            }
            let para = self.paragraph(p)?;
            if !is_blank(&para.inline) {
                out.push(para);
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// The `sp` just started: placeholder kind and its first `txBody`.
    fn shape_parts(
        &self,
        p: &mut Pull<'_, '_>,
    ) -> Result<(Placeholder, Option<Vec<Para>>), XmlError> {
        let (mut kind, mut body) = (None, None);
        each_child(p, |p, c| match c.local() {
            "nvSpPr" if kind.is_none() => {
                kind = Some(placeholder(p)?);
                Ok(())
            }
            "txBody" if body.is_none() => {
                body = Some(self.paragraphs(p)?);
                Ok(())
            }
            _ => p.skip(),
        })?;
        Ok((kind.unwrap_or(Placeholder::None), body))
    }
}

/// Turn paragraphs into blocks: runs of bulleted paragraphs become lists.
fn paras_to_blocks(paras: Vec<Para>, default_bullet: bool, out: &mut Vec<Node>) {
    let mut list: Vec<ListEntry> = Vec::new();
    let flush = |list: &mut Vec<ListEntry>, out: &mut Vec<Node>| {
        if list.is_empty() {
            return;
        }
        let entries = std::mem::take(list);
        let base = entries.iter().map(|e| e.level).min().unwrap_or(0);
        let mut pos = 0;
        while pos < entries.len() {
            out.push(build_list(&entries, &mut pos, base));
        }
    };
    for p in paras {
        match p.bullet(default_bullet) {
            Some((ordered, start)) => list.push(ListEntry {
                level: p.level,
                ordered,
                start,
                content: p.inline,
                index: 0,
            }),
            None => {
                flush(&mut list, out);
                out.push(Node::paragraph(p.inline));
            }
        }
    }
    flush(&mut list, out);
}

// ─── Slides ─────────────────────────────────────────────────────────

#[derive(Default)]
struct Slide {
    title: Option<Vec<Node>>,
    blocks: Vec<Node>,
    tables: usize,
}

impl SlideCtx<'_> {
    /// Walk the shape tree just started (`p:spTree` / `p:grpSp`) in document order.
    fn shapes(&self, p: &mut Pull<'_, '_>, slide: &mut Slide) -> Result<(), XmlError> {
        each_child(p, |p, shape| match shape.local() {
            "sp" => self.shape(p, slide),
            "grpSp" => self.shapes(p, slide),
            "graphicFrame" => {
                find_first(p, "tbl", &mut |p, _| {
                    if let Some(t) = self.table(p)? {
                        slide.tables += 1;
                        slide.blocks.push(t);
                    }
                    Ok(())
                })?;
                Ok(())
            }
            // Alternate content: render the first choice / fallback that has shapes.
            "AlternateContent" => {
                let mut seen = false;
                each_child(p, |p, branch| {
                    if !seen && matches!(branch.local(), "Choice" | "Fallback") {
                        seen = true;
                        self.shapes(p, slide)
                    } else {
                        p.skip()
                    }
                })
            }
            _ => p.skip(),
        })
    }

    fn shape(&self, p: &mut Pull<'_, '_>, slide: &mut Slide) -> Result<(), XmlError> {
        let (kind, body) = self.shape_parts(p)?;
        let Some(paras) = body else { return Ok(()) };
        if paras.is_empty() {
            return Ok(());
        }
        if kind == Placeholder::Title && slide.title.is_none() {
            // Multi-paragraph titles join with spaces.
            let mut title: Vec<Node> = Vec::new();
            for p in paras {
                if !title.is_empty() {
                    title.push(Node::Text(" ".into()));
                }
                title.extend(p.inline.into_iter().map(|n| match n {
                    Node::LineBreak => Node::Text(" ".into()),
                    n => n,
                }));
            }
            slide.title = Some(title);
            return Ok(());
        }
        let paras = if kind == Placeholder::Title {
            paras
                .into_iter()
                .map(|p| Para {
                    bullet: Bullet::Explicit(None),
                    ..p
                })
                .collect()
        } else {
            paras
        };
        paras_to_blocks(paras, kind == Placeholder::Body, &mut slide.blocks);
        Ok(())
    }

    /// The `a:tbl` just started.
    fn table(&self, p: &mut Pull<'_, '_>) -> Result<Option<Node>, XmlError> {
        let mut rows: Vec<Vec<TableCell>> = Vec::new();
        each_child(p, |p, tr| {
            if tr.local() != "tr" {
                return p.skip();
            }
            let mut row = Vec::new();
            each_child(p, |p, tc| {
                // Continuation cells of a merge are covered by the anchor's span.
                if tc.local() != "tc" || attr_on(&tc, "hMerge") || attr_on(&tc, "vMerge") {
                    return p.skip();
                }
                let span = |name: &str| {
                    tc.attr(name)
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(1)
                        .clamp(1, MAX_SPAN)
                };
                let (grid, rows) = (span("gridSpan"), span("rowSpan"));
                let mut content: Vec<Node> = Vec::new();
                let mut seen = false;
                each_child(p, |p, c| {
                    if seen || c.local() != "txBody" {
                        return p.skip();
                    }
                    seen = true;
                    for para in self.paragraphs(p)? {
                        if !content.is_empty() {
                            content.push(Node::Text(" ".into()));
                        }
                        content.extend(para.inline);
                    }
                    Ok(())
                })?;
                row.push(TableCell::new(table_cell(content)).with_span(grid, rows));
                Ok(())
            })?;
            rows.push(row);
            Ok(())
        })?;
        if rows.is_empty() || rows.iter().all(|r| r.iter().all(|c| is_blank(&c.children))) {
            return Ok(None);
        }
        let headers = rows.remove(0);
        Ok(Some(Node::Table {
            alignments: Vec::new(),
            headers,
            rows,
            source: None,
        }))
    }
}

/// Speaker notes: paragraphs of the body placeholder(s) of a notes slide part.
fn notes_blocks(
    p: &mut Pull<'_, '_>,
    rels: &HashMap<String, Relationship>,
) -> Result<Vec<Node>, XmlError> {
    let ctx = SlideCtx { rels };
    let mut out = Vec::new();
    find_first(p, "spTree", &mut |p, _| {
        each_child(p, |p, sp| {
            if sp.local() != "sp" {
                return p.skip();
            }
            let (kind, body) = ctx.shape_parts(p)?;
            if kind == Placeholder::Body
                && let Some(paras) = body
            {
                paras_to_blocks(paras, false, &mut out);
            }
            Ok(())
        })
    })?;
    Ok(out)
}

fn slide_heading(n: usize, title: Option<Vec<Node>>) -> Node {
    let mut children = vec![Node::Text(format!("Slide {n}"))];
    if let Some(title) = title.filter(|t| !is_blank(t)) {
        children.push(Node::Text(": ".into()));
        children.extend(title);
    }
    Node::heading(2, children)
}

/// Read the rest of a part (limits and well-formedness still apply).
fn drain(p: &mut Pull<'_, '_>) -> Result<(), XmlError> {
    while !matches!(p.next()?, Ev::Eof) {}
    Ok(())
}

// ─── Entry point ────────────────────────────────────────────────────

pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<PptxOutput, Error> {
    let mut zip = Parts {
        zip: ZipGuard::open(bytes, config).map_err(archive_err)?,
        max_depth: config.limits.nesting_depth(),
        budget,
    };

    let root_rels = zip.with("_rels/.rels", parse_rels_stream)?;
    let main_path = rel_target_by_type(&root_rels, "/officeDocument")
        .map(|t| resolve_target("", t))
        .unwrap_or_else(|| "ppt/presentation.xml".to_string());
    let core_path = rel_target_by_type(&root_rels, "/core-properties")
        .map(|t| resolve_target("", t))
        .unwrap_or_else(|| "docProps/core.xml".to_string());

    let main = zip
        .read(&main_path)?
        .ok_or_else(|| Error::PptxExtract("missing presentation part".into()))?;
    // Slide relationship ids from the first `presentation`'s first `sldIdLst`.
    let mut slide_ids: Option<Vec<String>> = None;
    each_child(&mut zip.pull(&main), |p, t| {
        if slide_ids.is_some() || t.local() != "presentation" {
            return p.skip();
        }
        let mut ids = None;
        each_child(p, |p, l| {
            if ids.is_some() || l.local() != "sldIdLst" {
                return p.skip();
            }
            let mut list = Vec::new();
            each_child(p, |p, e| {
                if e.local() == "sldId"
                    && let Some(id) = e.attr_prefixed("id")
                {
                    list.push(id.into_owned());
                }
                p.skip()
            })?;
            ids = Some(list);
            Ok(())
        })?;
        slide_ids = Some(ids.unwrap_or_default());
        Ok(())
    })
    .map_err(|e| xml_err(&main_path, e))?;
    let slide_ids =
        slide_ids.ok_or_else(|| Error::PptxExtract("main part is not a p:presentation".into()))?;
    let (dir, _) = split_dir(&main_path);
    let rels = zip.part_rels(&main_path)?;

    let mut warnings = Vec::new();
    let mut nodes = Vec::new();
    let (mut slides, mut tables) = (0usize, 0usize);
    let mut first_title = None;
    for (i, rid) in slide_ids.iter().enumerate() {
        let n = i + 1;
        budget.check_time()?;
        let Some(path) = internal_target(&rels, rid, "/slide", dir) else {
            warnings.push(Warning::new(
                WarningCode::SlideError,
                format!("slide {n}: dangling relationship"),
            ));
            continue;
        };
        let Some(xml) = zip.read(&path)? else {
            warnings.push(Warning::new(
                WarningCode::SlideError,
                format!("slide {n}: missing part {path}"),
            ));
            continue;
        };
        let err = |e| xml_err(&path, e);
        let mut p = zip.pull(&xml);
        // Stream up to the first top-level `p:sld`.
        let sld = loop {
            match p.next().map_err(err)? {
                Ev::Start(t) if t.local() == "sld" => break Some(t),
                Ev::Start(_) => p.skip().map_err(err)?,
                Ev::Eof => break None,
                _ => {}
            }
        };
        let Some(sld) = sld else {
            warnings.push(Warning::new(
                WarningCode::SlideError,
                format!("slide {n}: not a p:sld"),
            ));
            continue;
        };
        if matches!(sld.attr("show").as_deref(), Some("0" | "false"))
            && !config.include_hidden_content
        {
            // Read through, so a malformed hidden slide still fails as before.
            drain(&mut p).map_err(err)?;
            warnings.push(Warning::new(
                WarningCode::HiddenSlideSkipped,
                format!("slide {n} is hidden"),
            ));
            continue;
        }
        let slide_rels = zip.part_rels(&path)?;
        let ctx = SlideCtx { rels: &slide_rels };
        let mut slide = Slide::default();
        let mut seen = false;
        each_child(&mut p, |p, c| {
            if seen || c.local() != "cSld" {
                return p.skip();
            }
            seen = true;
            let mut tree = false;
            each_child(p, |p, t| {
                if tree || t.local() != "spTree" {
                    return p.skip();
                }
                tree = true;
                ctx.shapes(p, &mut slide)
            })
        })
        .and_then(|()| drain(&mut p))
        .map_err(err)?;
        let notes_path = slide_rels
            .iter()
            .filter(|(_, r)| !r.external && r.rel_type.ends_with("/notesSlide"))
            .map(|(_, r)| resolve_target(split_dir(&path).0, &r.target))
            .min();
        let notes = match notes_path.filter(|_| config.include_slide_notes) {
            Some(np) => {
                let notes_rels = zip.part_rels(&np)?;
                zip.with(&np, |p| notes_blocks(p, &notes_rels))?
            }
            None => Vec::new(),
        };

        if first_title.is_none()
            && let Some(t) = &slide.title
        {
            let mut s = String::new();
            plain_text(t, &mut s);
            first_title =
                Some(s.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty());
        }
        slides += 1;
        tables += slide.tables;
        let start = nodes.len();
        nodes.push(slide_heading(n, slide.title));
        nodes.extend(slide.blocks);
        if !notes.is_empty() {
            nodes.push(Node::heading(3, vec![Node::Text("Notes".into())]));
            nodes.extend(notes);
        }
        if config.track_sources {
            let page = u32::try_from(n).unwrap_or(u32::MAX);
            for node in &mut nodes[start..] {
                node.set_source(Source::default().with_page(page));
            }
        }
    }

    let core_title = zip.with(&core_path, core_title)?.filter(|t| !t.is_empty());

    Ok(PptxOutput {
        doc: Document::new(nodes),
        title: core_title.or(first_title),
        warnings,
        slides,
        tables,
    })
}
