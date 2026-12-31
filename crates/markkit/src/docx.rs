//! DOCX (Office Open XML word processing) → IR.
//!
//! Decision: read the package directly with `zip` + `quick-xml` instead of
//! `docx-rs`. docx-rs is primarily a writer; its reader builds a large typed model,
//! has panicked on malformed input historically, and gives no control over
//! decompression limits. A direct reader lets every part go through
//! [`ZipGuard`] (bounded decompression) and a depth-capped XML event stream, and we only
//! need a small subset of WordprocessingML: paragraphs, runs, hyperlinks,
//! numbering, tables, styles and core properties.
//!
//! Best-effort mapping (see knowledge/formats/format-support.md):
//! - Headings: `Title`/`HeadingN` style ids or names (`heading n`, resolved through
//!   `basedOn`), or `outlineLvl`; levels > 6 clamp to 6.
//! - Lists: `numPr` (direct or from the paragraph style) + numbering.xml `numFmt`;
//!   `bullet`/`none` → unordered, anything else → ordered.
//! - Tables: first row is the header; `gridSpan` pads empty cells; nested tables
//!   are flattened into the cell text; pipes are escaped.
//! - Equations (Office Math): `m:oMathPara` alone in a paragraph → `MathBlock`, other
//!   `m:oMath` → inline `Math`, as TeX (see `omml.rs`).
//! - Streaming: every part is read through [`Pull`] (no tree), with handlers that
//!   take the first child of a name where the tree code did (`child()`), so
//!   output matches the former tree walk exactly. Recursion follows wrapper
//!   elements (`sdt`, `ins`, `hyperlink`, nested tables) and is bounded by the
//!   same nesting depth limit the reader enforces.
//! - Skipped: deleted text, field instructions, drawings/text boxes, comments,
//!   headers/footers, footnotes. Macros (`vbaProject.bin`) are never read.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use crate::archive::{ArchiveError, ZipGuard};
use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::ir::{Document, Node, Source, TableCell};
use crate::limits::{Budget, LimitExceeded};
use crate::ooxml::{
    Fmt, ListEntry, Relationship, Seg, build_inline, build_list, is_blank, parse_rels_stream,
    plain_text, rel_target_by_type, resolve_target, split_dir, table_cell,
};
use crate::xml::{Element, Ev, Pull, Tag, XmlError};

/// Result of parsing a DOCX package.
pub(crate) struct DocxOutput {
    pub doc: Document,
    pub warnings: Vec<crate::extract::Warning>,
    pub title: Option<String>,
    pub paragraphs: usize,
    pub tables: usize,
}

const MAX_STYLE_CHAIN: usize = 16;

fn archive_err(e: ArchiveError) -> Error {
    match e {
        ArchiveError::Limit(m) => Error::ResourceLimit(m),
        ArchiveError::Invalid(m) => Error::DocxExtract(m),
    }
}

fn xml_err(part: &str, e: XmlError) -> Error {
    match e {
        XmlError::Limit(m) => {
            Error::ResourceLimit(LimitExceeded::new(m.kind, format!("{part}: {}", m.detail)))
        }
        XmlError::Invalid(m) => Error::DocxExtract(format!("{part}: {m}")),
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
}

/// Visit each child element of the element just started, until its end. `f`
/// must consume the child it is given (read it through, or [`Pull::skip`]).
fn each_child<'a>(
    p: &mut Pull<'a, '_>,
    mut f: impl FnMut(&mut Pull<'a, '_>, Tag<'a>) -> Result<(), XmlError>,
) -> Result<(), XmlError> {
    loop {
        match p.next()? {
            Ev::Start(t) => f(p, t)?,
            Ev::End | Ev::Eof => return Ok(()),
            Ev::Text(_) => {}
        }
    }
}

/// `val` attribute of a property element, consuming it.
fn val(p: &mut Pull<'_, '_>, t: &Tag<'_>) -> Result<Option<String>, XmlError> {
    let v = t.attr("val").map(Cow::into_owned);
    p.skip()?;
    Ok(v)
}

/// `val` of a property element into `slot` if it is the first of its name.
fn first_val(
    p: &mut Pull<'_, '_>,
    t: &Tag<'_>,
    slot: &mut Option<Option<String>>,
) -> Result<(), XmlError> {
    let v = val(p, t)?;
    first(slot, v);
    Ok(())
}

/// Keep the first occurrence only (tree lookups took the first child of a name).
fn first<T>(slot: &mut Option<T>, v: T) {
    if slot.is_none() {
        *slot = Some(v);
    }
}

// ─── Styles ─────────────────────────────────────────────────────────

#[derive(Default)]
struct StyleInfo {
    name: Option<String>,
    based_on: Option<String>,
    outline: Option<u8>,
    num: Option<(String, Option<u32>)>,
}

#[derive(Default)]
struct Styles {
    map: HashMap<String, StyleInfo>,
}

fn heading_from_name(name: &str) -> Option<u8> {
    let n: String = name
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    if n == "title" {
        return Some(1);
    }
    let digits = n.strip_prefix("heading")?;
    let level: u8 = digits.parse().ok()?;
    (1..=9).contains(&level).then_some(level.min(6))
}

/// `numPr`: (first `numId` val, first `ilvl` val), each `None` if absent.
type NumPr = (Option<Option<String>>, Option<Option<String>>);

fn num_pr(p: &mut Pull<'_, '_>) -> Result<NumPr, XmlError> {
    let (mut id, mut lvl) = (None, None);
    each_child(p, |p, t| match t.local() {
        "numId" => first_val(p, &t, &mut id),
        "ilvl" => first_val(p, &t, &mut lvl),
        _ => p.skip(),
    })?;
    Ok((id, lvl))
}

impl Styles {
    fn parse(p: &mut Pull<'_, '_>) -> Result<Self, XmlError> {
        let mut styles = Styles::default();
        let mut seen = false;
        each_child(p, |p, t| {
            if seen || t.local() != "styles" {
                return p.skip();
            }
            seen = true;
            each_child(p, |p, s| {
                if s.local() != "style" {
                    return p.skip();
                }
                let id = s.attr("styleId").map(Cow::into_owned);
                let (mut name, mut based_on, mut ppr) = (None, None, None);
                each_child(p, |p, c| match c.local() {
                    "name" => first_val(p, &c, &mut name),
                    "basedOn" => first_val(p, &c, &mut based_on),
                    "pPr" if ppr.is_none() => {
                        let (mut outline, mut num) = (None, None);
                        each_child(p, |p, c| match c.local() {
                            "outlineLvl" => first_val(p, &c, &mut outline),
                            "numPr" if num.is_none() => {
                                num = Some(num_pr(p)?);
                                Ok(())
                            }
                            _ => p.skip(),
                        })?;
                        ppr = Some((outline, num));
                        Ok(())
                    }
                    _ => p.skip(),
                })?;
                let Some(id) = id else { return Ok(()) };
                let (outline, num) = ppr.unwrap_or_default();
                let info = StyleInfo {
                    name: name.flatten(),
                    based_on: based_on.flatten(),
                    outline: outline.flatten().and_then(|v| v.parse().ok()),
                    num: num.and_then(|(id, lvl)| {
                        let id = id.flatten()?;
                        Some((id, lvl.flatten().and_then(|v| v.parse().ok())))
                    }),
                };
                styles.map.insert(id, info);
                Ok(())
            })
        })?;
        Ok(styles)
    }

    /// Walk the `basedOn` chain (bounded) and return the first `Some` from `f`.
    fn resolve<T>(
        &self,
        id: &str,
        mut f: impl FnMut(&str, Option<&StyleInfo>) -> Option<T>,
    ) -> Option<T> {
        let mut current = id.to_string();
        for _ in 0..MAX_STYLE_CHAIN {
            let info = self.map.get(&current);
            if let Some(v) = f(&current, info) {
                return Some(v);
            }
            current = info.and_then(|i| i.based_on.clone())?;
        }
        None
    }

    fn heading_level(&self, id: &str) -> Option<u8> {
        self.resolve(id, |sid, info| {
            if let Some(info) = info {
                if let Some(level) = info.name.as_deref().and_then(heading_from_name) {
                    return Some(level);
                }
                if let Some(o) = info.outline {
                    return (o < 9).then_some((o + 1).min(6));
                }
                if info.name.is_some() {
                    // Named, non-heading style: don't guess from the id.
                    return None;
                }
            }
            heading_from_name(sid)
        })
    }

    fn is_title(&self, id: &str) -> bool {
        let name = self
            .map
            .get(id)
            .and_then(|i| i.name.as_deref())
            .unwrap_or(id);
        name.eq_ignore_ascii_case("title")
    }

    fn numbering(&self, id: &str) -> Option<(String, Option<u32>)> {
        self.resolve(id, |_, info| info.and_then(|i| i.num.clone()))
    }

    /// Nesting level implied by conventional names ("List Bullet 2" → 1).
    fn list_level_from_name(&self, id: &str) -> Option<u32> {
        let name = self
            .map
            .get(id)
            .and_then(|i| i.name.as_deref())
            .unwrap_or(id)
            .to_lowercase()
            .replace(' ', "");
        let rest = ["listbullet", "listnumber", "list"]
            .iter()
            .find_map(|p| name.strip_prefix(p))?;
        let n: u32 = rest.parse().ok()?;
        (1..=9).contains(&n).then(|| n - 1)
    }

    /// Fallback list kind from conventional style names ("List Bullet", "List Number").
    fn list_kind_from_name(&self, id: &str) -> Option<bool> {
        let name = self
            .map
            .get(id)
            .and_then(|i| i.name.as_deref())
            .unwrap_or(id)
            .to_lowercase()
            .replace(' ', "");
        if name.starts_with("listbullet") {
            Some(false)
        } else if name.starts_with("listnumber") {
            Some(true)
        } else {
            None
        }
    }
}

// ─── Numbering ──────────────────────────────────────────────────────

#[derive(Default)]
struct Numbering {
    /// numId → abstractNumId
    nums: HashMap<String, String>,
    /// (abstractNumId, ilvl) → (ordered, start)
    levels: HashMap<(String, u32), (bool, Option<u64>)>,
}

impl Numbering {
    fn parse(p: &mut Pull<'_, '_>) -> Result<Self, XmlError> {
        let mut n = Numbering::default();
        let mut seen = false;
        each_child(p, |p, t| {
            if seen || t.local() != "numbering" {
                return p.skip();
            }
            seen = true;
            each_child(p, |p, e| match e.local() {
                "abstractNum" => {
                    let aid = e.attr("abstractNumId").map(Cow::into_owned);
                    each_child(p, |p, lvl| {
                        if lvl.local() != "lvl" {
                            return p.skip();
                        }
                        let ilvl: u32 = lvl.attr("ilvl").and_then(|v| v.parse().ok()).unwrap_or(0);
                        let (mut fmt, mut start) = (None, None);
                        each_child(p, |p, c| match c.local() {
                            "numFmt" => first_val(p, &c, &mut fmt),
                            "start" => first_val(p, &c, &mut start),
                            _ => p.skip(),
                        })?;
                        if let Some(aid) = &aid {
                            let fmt = fmt.flatten();
                            let ordered =
                                !matches!(fmt.as_deref().unwrap_or("decimal"), "bullet" | "none");
                            let start = start.flatten().and_then(|v| v.parse().ok());
                            n.levels.insert((aid.clone(), ilvl), (ordered, start));
                        }
                        Ok(())
                    })
                }
                "num" => {
                    let id = e.attr("numId").map(Cow::into_owned);
                    let mut aid = None;
                    each_child(p, |p, c| match c.local() {
                        "abstractNumId" => first_val(p, &c, &mut aid),
                        _ => p.skip(),
                    })?;
                    if let (Some(id), Some(Some(aid))) = (id, aid) {
                        n.nums.insert(id, aid);
                    }
                    Ok(())
                }
                _ => p.skip(),
            })
        })?;
        Ok(n)
    }

    fn kind(&self, num_id: &str, ilvl: u32) -> (bool, Option<u64>) {
        self.nums
            .get(num_id)
            .and_then(|aid| self.levels.get(&(aid.clone(), ilvl)))
            .copied()
            .unwrap_or((false, None))
    }
}

// ─── Inline content ─────────────────────────────────────────────────

/// Toggle property (`w:b`, `w:i`, ...): on unless `val` says off.
fn toggle(t: &Tag<'_>) -> bool {
    !matches!(
        t.attr("val").map(|v| v.to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "none")
    )
}

/// First-occurrence run properties.
#[derive(Default)]
struct RunProps {
    bold: Option<bool>,
    italic: Option<bool>,
    strike: Option<bool>,
    dstrike: Option<bool>,
    vanish: Option<bool>,
}

fn run_props(p: &mut Pull<'_, '_>) -> Result<RunProps, XmlError> {
    let mut r = RunProps::default();
    each_child(p, |p, t| {
        let slot = match t.local() {
            "b" => &mut r.bold,
            "i" => &mut r.italic,
            "strike" => &mut r.strike,
            "dstrike" => &mut r.dstrike,
            "vanish" => &mut r.vanish,
            _ => return p.skip(),
        };
        first(slot, toggle(&t));
        p.skip()
    })?;
    Ok(r)
}

enum RunItem<'a> {
    Text(Cow<'a, str>),
    Break,
}

struct Ctx<'a> {
    rels: &'a HashMap<String, Relationship>,
    styles: &'a Styles,
    numbering: &'a Numbering,
    /// Render `w:vanish` runs (threat model T9).
    include_hidden: bool,
    /// Hidden runs skipped so far.
    hidden_runs: std::cell::Cell<usize>,
}

impl Ctx<'_> {
    fn hyperlink_url(&self, el: &Tag<'_>) -> Option<String> {
        if let Some(rel) = el.attr_prefixed("id").and_then(|id| self.rels.get(&*id)) {
            let mut url = rel.target.replace(' ', "%20");
            if let Some(anchor) = el.attr("anchor") {
                url.push('#');
                url.push_str(&anchor);
            }
            return Some(url);
        }
        el.attr("anchor")
            .map(|a| format!("#{}", a.replace(' ', "%20")))
    }

    /// Inline segments of every child of the element just started.
    fn collect<'a>(
        &self,
        p: &mut Pull<'a, '_>,
        link: Option<&Rc<str>>,
        segs: &mut Vec<Seg<'a>>,
    ) -> Result<(), XmlError> {
        each_child(p, |p, t| self.inline_el(p, t, link, segs).map(|_| ()))
    }

    /// One inline element, consumed. Returns whether it was a run holding
    /// nothing but properties.
    fn inline_el<'a>(
        &self,
        p: &mut Pull<'a, '_>,
        t: Tag<'a>,
        link: Option<&Rc<str>>,
        segs: &mut Vec<Seg<'a>>,
    ) -> Result<bool, XmlError> {
        match t.local() {
            "r" => return self.run(p, link, segs),
            "hyperlink" => {
                let url = self.hyperlink_url(&t).map(Rc::from);
                self.collect(p, url.as_ref().or(link), segs)?;
            }
            "sdt" => sdt_content(p, |p| self.collect(p, link, segs))?,
            "ins" | "moveTo" | "smartTag" | "customXml" | "fldSimple" | "dir" | "bdo" => {
                self.collect(p, link, segs)?
            }
            // Office Math: inline equations (a lone `oMathPara` becomes display math
            // in `paragraph`).
            "oMath" | "oMathPara" => {
                let el = p.subtree(&t)?;
                push_math(&el, link, segs);
            }
            _ => p.skip()?,
        }
        Ok(false)
    }

    /// A run, consumed. Returns whether it held nothing but `rPr`.
    fn run<'a>(
        &self,
        p: &mut Pull<'a, '_>,
        link: Option<&Rc<str>>,
        segs: &mut Vec<Seg<'a>>,
    ) -> Result<bool, XmlError> {
        let mut props: Option<RunProps> = None;
        let mut items: Vec<RunItem<'a>> = Vec::new();
        let mut only_props = true;
        each_child(p, |p, c| {
            let name = c.local();
            if name != "rPr" {
                only_props = false;
            }
            match name {
                "rPr" if props.is_none() => props = Some(run_props(p)?),
                "t" => items.push(RunItem::Text(p.text()?)),
                "tab" | "ptab" => {
                    p.skip()?;
                    items.push(RunItem::Text(Cow::Borrowed(" ")));
                }
                "noBreakHyphen" => {
                    p.skip()?;
                    items.push(RunItem::Text(Cow::Borrowed("-")));
                }
                "br" | "cr" => {
                    let kind = c.attr("type");
                    if !matches!(kind.as_deref(), Some("page" | "column")) {
                        items.push(RunItem::Break);
                    }
                    p.skip()?;
                }
                _ => p.skip()?,
            }
            Ok(())
        })?;
        let props = props.unwrap_or_default();
        if !self.include_hidden && props.vanish == Some(true) {
            self.hidden_runs.set(self.hidden_runs.get() + 1);
            return Ok(only_props);
        }
        let fmt = Fmt {
            bold: props.bold == Some(true),
            italic: props.italic == Some(true),
            strike: props.strike == Some(true) || props.dstrike == Some(true),
        };
        for item in items {
            segs.push(match item {
                RunItem::Text(text) => Seg::Text {
                    text,
                    fmt,
                    link: link.cloned(),
                },
                RunItem::Break => Seg::Break {
                    link: link.cloned(),
                },
            });
        }
        Ok(only_props)
    }

    /// Inline content of the element just started.
    fn inline(&self, p: &mut Pull<'_, '_>) -> Result<Vec<Node>, XmlError> {
        let mut segs = Vec::new();
        self.collect(p, None, &mut segs)?;
        Ok(build_inline(segs))
    }
}

fn push_math(el: &Element, link: Option<&Rc<str>>, segs: &mut Vec<Seg<'_>>) {
    let tex = crate::omml::to_tex(el);
    if !tex.is_empty() {
        segs.push(Seg::Math {
            tex,
            link: link.cloned(),
        });
    }
}

/// Run `f` on the first `sdtContent` child of the `sdt` just started; skip the rest.
fn sdt_content<'a>(
    p: &mut Pull<'a, '_>,
    mut f: impl FnMut(&mut Pull<'a, '_>) -> Result<(), XmlError>,
) -> Result<(), XmlError> {
    let mut seen = false;
    each_child(p, |p, t| {
        if !seen && t.local() == "sdtContent" {
            seen = true;
            f(p)
        } else {
            p.skip()
        }
    })
}

// ─── Block content ──────────────────────────────────────────────────

#[derive(Default)]
struct Body {
    blocks: Vec<Node>,
    list: Vec<ListEntry>,
    title_text: Option<String>,
    paragraphs: usize,
    tables: usize,
    /// Record `Source::index` on blocks (`track_sources`).
    track: bool,
    /// Next body block index (every `w:p` / `w:tbl`, in document order,
    /// including those inside `w:sdt` / `w:ins` wrappers and blank ones).
    next_index: usize,
}

impl Body {
    fn flush_list(&mut self) {
        if self.list.is_empty() {
            return;
        }
        let entries = std::mem::take(&mut self.list);
        let base = entries.iter().map(|e| e.level).min().unwrap_or(0);
        let mut pos = 0;
        while pos < entries.len() {
            let index = entries[pos].index;
            let list = build_list(&entries, &mut pos, base);
            self.push(list, index);
        }
    }

    fn push(&mut self, mut node: Node, index: usize) {
        if self.track {
            node.set_source(Source::index(index));
        }
        self.blocks.push(node);
    }
}

/// Paragraph properties used for block mapping (first occurrences).
#[derive(Default)]
struct ParaProps {
    style: Option<Option<String>>,
    outline: Option<Option<String>>,
    num: Option<NumPr>,
}

fn para_props(p: &mut Pull<'_, '_>) -> Result<ParaProps, XmlError> {
    let mut pp = ParaProps::default();
    each_child(p, |p, t| match t.local() {
        "pStyle" => first_val(p, &t, &mut pp.style),
        "outlineLvl" => first_val(p, &t, &mut pp.outline),
        "numPr" if pp.num.is_none() => {
            pp.num = Some(num_pr(p)?);
            Ok(())
        }
        _ => p.skip(),
    })?;
    Ok(pp)
}

impl Ctx<'_> {
    /// Block children of the element just started.
    fn blocks(&self, p: &mut Pull<'_, '_>, body: &mut Body) -> Result<(), XmlError> {
        each_child(p, |p, t| self.block(p, t, body))
    }

    fn block(&self, p: &mut Pull<'_, '_>, t: Tag<'_>, body: &mut Body) -> Result<(), XmlError> {
        match t.local() {
            "p" => {
                let index = body.next_index;
                body.next_index += 1;
                self.paragraph(p, body, index)
            }
            "tbl" => {
                let index = body.next_index;
                body.next_index += 1;
                body.flush_list();
                if let Some(t) = self.table(p)? {
                    body.tables += 1;
                    body.push(t, index);
                }
                Ok(())
            }
            "sdt" => sdt_content(p, |p| self.blocks(p, body)),
            "ins" | "moveTo" | "customXml" | "smartTag" => self.blocks(p, body),
            _ => p.skip(),
        }
    }

    fn paragraph(
        &self,
        p: &mut Pull<'_, '_>,
        body: &mut Body,
        index: usize,
    ) -> Result<(), XmlError> {
        let mut ppr: Option<ParaProps> = None;
        let mut segs = Vec::new();
        // A paragraph holding only display equations (`m:oMathPara`, no text runs).
        let mut equations = Vec::new();
        let mut only_math = true;
        each_child(p, |p, t| {
            match t.local() {
                "pPr" if ppr.is_none() => ppr = Some(para_props(p)?),
                "pPr" | "bookmarkStart" | "bookmarkEnd" | "proofErr" => p.skip()?,
                "oMathPara" => {
                    let el = p.subtree(&t)?;
                    equations.extend(crate::omml::display_equations(&el));
                    push_math(&el, None, &mut segs);
                }
                "r" => only_math &= self.run(p, None, &mut segs)?,
                _ => {
                    only_math = false;
                    self.inline_el(p, t, None, &mut segs)?;
                }
            }
            Ok(())
        })?;
        if only_math && !equations.is_empty() {
            body.flush_list();
            body.paragraphs += 1;
            for tex in equations {
                body.push(Node::MathBlock { tex, source: None }, index);
            }
            return Ok(());
        }
        let ppr = ppr.unwrap_or_default();
        let style = ppr.style.flatten();
        let style = style.as_deref();
        let content = build_inline(segs);
        if is_blank(&content) {
            return Ok(());
        }
        body.paragraphs += 1;

        let heading = style
            .and_then(|s| self.styles.heading_level(s))
            .or_else(|| {
                ppr.outline
                    .flatten()
                    .and_then(|v| v.parse::<u8>().ok())
                    .filter(|&o| o < 9)
                    .map(|o| (o + 1).min(6))
            });
        if let Some(level) = heading {
            if body.title_text.is_none() && style.is_some_and(|s| self.styles.is_title(s)) {
                let mut t = String::new();
                plain_text(&content, &mut t);
                body.title_text = Some(t.trim().to_string());
            }
            body.flush_list();
            body.push(
                Node::Heading {
                    level,
                    children: content,
                    source: None,
                },
                index,
            );
            return Ok(());
        }

        let direct = ppr.num.map(|(id, lvl)| {
            (
                id.flatten(),
                lvl.flatten().and_then(|v| v.parse::<u32>().ok()),
            )
        });
        let from_style = style.and_then(|s| self.styles.numbering(s));
        let style_level = || style.and_then(|s| self.styles.list_level_from_name(s));
        let num = match direct {
            Some((id, lvl)) => id
                .or_else(|| from_style.as_ref().map(|f| f.0.clone()))
                .map(|id| (id, lvl.or(from_style.as_ref().and_then(|f| f.1)))),
            None => from_style,
        };
        let list = match num {
            // numId 0 explicitly removes numbering.
            Some((id, _)) if id == "0" => None,
            Some((id, lvl)) => {
                let lvl = lvl.or_else(style_level).unwrap_or(0);
                let (ordered, start) = self.numbering.kind(&id, lvl);
                Some((lvl.min(8), ordered, start))
            }
            None => style
                .and_then(|s| self.styles.list_kind_from_name(s))
                .map(|ordered| (style_level().unwrap_or(0).min(8), ordered, None)),
        };

        match list {
            Some((level, ordered, start)) => body.list.push(ListEntry {
                level,
                ordered,
                start,
                content,
                index,
            }),
            None => {
                body.flush_list();
                body.push(
                    Node::Paragraph {
                        children: content,
                        source: None,
                    },
                    index,
                );
            }
        }
        Ok(())
    }

    /// Text of a cell-like container, consumed: paragraphs joined by spaces,
    /// nested tables flattened.
    fn cell_content(
        &self,
        p: &mut Pull<'_, '_>,
        t: &Tag<'_>,
        out: &mut Vec<Node>,
    ) -> Result<(), XmlError> {
        match t.local() {
            "p" => {
                let inline = self.inline(p)?;
                if !is_blank(&inline) {
                    if !out.is_empty() {
                        out.push(Node::Text(" ".into()));
                    }
                    out.extend(inline);
                }
                Ok(())
            }
            "tbl" => each_child(p, |p, tr| {
                if tr.local() != "tr" {
                    return p.skip();
                }
                each_child(p, |p, tc| {
                    if tc.local() != "tc" {
                        return p.skip();
                    }
                    each_child(p, |p, c| self.cell_content(p, &c, out))
                })
            }),
            "sdt" => sdt_content(p, |p| each_child(p, |p, c| self.cell_content(p, &c, out))),
            "ins" | "moveTo" | "customXml" => each_child(p, |p, c| self.cell_content(p, &c, out)),
            _ => p.skip(),
        }
    }

    /// Cells of a row container (`tr`, or `sdtContent` / `customXml` inside it).
    fn row_cells(&self, p: &mut Pull<'_, '_>, row: &mut Vec<TableCell>) -> Result<(), XmlError> {
        each_child(p, |p, c| match c.local() {
            "tc" => {
                let mut content = Vec::new();
                let mut span = None;
                each_child(p, |p, c| match c.local() {
                    "tcPr" if span.is_none() => {
                        let mut grid = None;
                        each_child(p, |p, g| match g.local() {
                            "gridSpan" => first_val(p, &g, &mut grid),
                            _ => p.skip(),
                        })?;
                        span = Some(grid.flatten());
                        Ok(())
                    }
                    _ => self.cell_content(p, &c, &mut content),
                })?;
                let span: u32 = span.flatten().and_then(|v| v.parse().ok()).unwrap_or(1);
                row.push(TableCell::new(table_cell(content)).with_span(span.min(64), 1));
                Ok(())
            }
            "sdt" => sdt_content(p, |p| self.row_cells(p, row)),
            "customXml" => self.row_cells(p, row),
            _ => p.skip(),
        })
    }

    fn table(&self, p: &mut Pull<'_, '_>) -> Result<Option<Node>, XmlError> {
        let mut rows: Vec<Vec<TableCell>> = Vec::new();
        each_child(p, |p, tr| {
            if tr.local() != "tr" {
                return p.skip();
            }
            let mut row = Vec::new();
            self.row_cells(p, &mut row)?;
            rows.push(row);
            Ok(())
        })?;
        if rows.iter().all(|r| r.iter().all(|c| is_blank(&c.children))) {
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

/// Text of the first `title` element anywhere (core properties `dc:title`).
fn core_title(p: &mut Pull<'_, '_>) -> Result<Option<String>, XmlError> {
    let mut title = None;
    find_first(p, "title", &mut |p| {
        title = Some(p.text()?.trim().to_string());
        Ok(())
    })?;
    Ok(title)
}

/// Depth-first (document order) search for the first element named `name`;
/// `f` consumes it, the rest of the part is skipped.
fn find_first(
    p: &mut Pull<'_, '_>,
    name: &str,
    f: &mut dyn FnMut(&mut Pull<'_, '_>) -> Result<(), XmlError>,
) -> Result<(), XmlError> {
    let mut found = false;
    loop {
        match p.next()? {
            Ev::Start(t) if !found && t.local() == name => {
                found = true;
                f(p)?;
            }
            Ev::Eof => return Ok(()),
            _ => {}
        }
    }
}

// ─── Entry point ────────────────────────────────────────────────────

pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<DocxOutput, Error> {
    let mut zip = Parts {
        zip: ZipGuard::open(bytes, config).map_err(archive_err)?,
        max_depth: config.limits.nesting_depth(),
        budget,
    };

    let root_rels = zip.with("_rels/.rels", parse_rels_stream)?;
    let main_path = rel_target_by_type(&root_rels, "/officeDocument")
        .map(|t| resolve_target("", t))
        .unwrap_or_else(|| "word/document.xml".to_string());
    let core_path = rel_target_by_type(&root_rels, "/core-properties")
        .map(|t| resolve_target("", t))
        .unwrap_or_else(|| "docProps/core.xml".to_string());

    let (dir, file) = split_dir(&main_path);
    let rels = zip.with(&format!("{dir}/_rels/{file}.rels"), parse_rels_stream)?;

    let part = |suffix: &str, default: &str| {
        rel_target_by_type(&rels, suffix)
            .map(|t| resolve_target(dir, t))
            .unwrap_or_else(|| default.to_string())
    };
    let styles_path = part("/styles", "word/styles.xml");
    let numbering_path = part("/numbering", "word/numbering.xml");

    let styles = zip.with(&styles_path, Styles::parse)?;
    let numbering = zip.with(&numbering_path, Numbering::parse)?;
    let core_title = zip.with(&core_path, core_title)?.filter(|t| !t.is_empty());

    // Hyperlinks only resolve through external relationships or explicit targets.
    let ctx = Ctx {
        rels: &rels,
        styles: &styles,
        numbering: &numbering,
        include_hidden: config.include_hidden_content,
        hidden_runs: std::cell::Cell::new(0),
    };
    let mut body = Body {
        track: config.track_sources,
        ..Body::default()
    };
    // Body blocks are converted while the part streams by; no tree is built.
    let bytes = zip
        .read(&main_path)?
        .ok_or_else(|| Error::DocxExtract("missing main document part".into()))?;
    // (first `document` seen, whether it had a `body`)
    let mut shape: Option<bool> = None;
    each_child(&mut zip.pull(&bytes), |p, t| {
        if t.local() != "document" {
            return p.skip();
        }
        let mut has_body = false;
        each_child(p, |p, b| {
            if b.local() != "body" {
                return p.skip();
            }
            has_body = true;
            ctx.blocks(p, &mut body)
        })?;
        first(&mut shape, has_body);
        Ok(())
    })
    .map_err(|e| xml_err(&main_path, e))?;
    match shape {
        None => return Err(Error::DocxExtract("main part is not a w:document".into())),
        Some(false) => return Err(Error::DocxExtract("document has no body".into())),
        Some(true) => {}
    }
    budget.check_time()?;
    body.flush_list();

    Ok(DocxOutput {
        title: core_title.or(body.title_text.filter(|t| !t.is_empty())),
        paragraphs: body.paragraphs,
        tables: body.tables,
        doc: Document::new(body.blocks),
        warnings: match ctx.hidden_runs.get() {
            0 => Vec::new(),
            n => vec![crate::extract::Warning::new(
                crate::extract::WarningCode::HiddenContentSkipped,
                format!("{n} hidden text run(s) skipped"),
            )],
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_targets() {
        assert_eq!(resolve_target("word", "styles.xml"), "word/styles.xml");
        assert_eq!(
            resolve_target("word", "../docProps/x.xml"),
            "docProps/x.xml"
        );
        assert_eq!(resolve_target("word", "/abs/y.xml"), "abs/y.xml");
        assert_eq!(resolve_target("", "../../a.xml"), "a.xml");
    }

    #[test]
    fn heading_names() {
        assert_eq!(heading_from_name("heading 1"), Some(1));
        assert_eq!(heading_from_name("Heading9"), Some(6));
        assert_eq!(heading_from_name("Title"), Some(1));
        assert_eq!(heading_from_name("Heading"), None);
        assert_eq!(heading_from_name("Heading 0"), None);
        assert_eq!(heading_from_name("Normal"), None);
    }
}
