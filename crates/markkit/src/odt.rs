//! OpenDocument text (`.odt`) and presentations (`.odp`) → IR.
//!
//! Decisions:
//! - Behind the `odt` feature; reuses the bounded ZIP reader (`archive`) and the
//!   depth-capped streaming XML reader (`xml::Pull`) that DOCX uses, so T6
//!   zip-bomb and entity protections apply unchanged. No XML tree is built:
//!   styles.xml is read, then content.xml in one pass that collects automatic
//!   styles and converts the body. A style that follows the body triggers a
//!   second pass so output never depends on definition order. Formula objects
//!   are read lazily, when a frame refers to them.
//! - Reads `content.xml` (required), `styles.xml` and `meta.xml` (optional).
//!   Styles from all three style containers are merged; `parent-style-name`
//!   chains are followed at most `MAX_STYLE_CHAIN` deep.
//! - Headings: `text:h` (`outline-level`, default 1, clamped to 1..6), or a
//!   paragraph style with `default-outline-level`; style `Title` → level 1 and
//!   the title fallback after `meta.xml` `dc:title`.
//! - Inline formatting comes from text properties (`font-weight` bold/≥600,
//!   `font-style` italic/oblique, `text-line-through-style` ≠ none). Content is
//!   flattened to styled runs and regrouped, so adjacent spans with the same
//!   formatting merge and edge whitespace moves outside the markers.
//! - Lists: ordered when the list style's level is `list-level-style-number`.
//!   Tables: first row is the header; `number-columns-repeated` /
//!   `number-rows-repeated` are capped by `max_sheet_cols` / `max_sheet_rows`
//!   and trailing empty cells/rows are dropped (producers pad to 1024 columns).
//! - Formulas: `draw:frame` > `draw:object` pointing at an embedded
//!   `Object N/content.xml` (or holding `math:math` inline) converts its
//!   MathML to TeX (`crate::mathml`): inline `Math`, or `MathBlock` when the
//!   paragraph holds only formulas. Object hrefs must be package-relative
//!   (no scheme, no `..`); at most `MAX_FORMULA_OBJECTS` are read, each through
//!   the bounded ZIP reader.
//! - Skipped: footnotes/endnotes, annotations, tracked-change metadata, frames
//!   and drawings, table of contents bodies, page/section layout.
//! - Hidden content (T9) is skipped unless `include_hidden_content`: styles
//!   with `text:display="none"`, hidden sections, `text:hidden-text` and
//!   `text:hidden-paragraph` fields; a `hidden_content_skipped` warning counts
//!   them.
//! - Presentations (`.odp`) reuse the same paragraph, list and table code:
//!   one `## Slide N: Title` section per `draw:page` (title from the
//!   `presentation:class="title"` frame), text boxes, custom shapes, groups
//!   and table frames in document order, speaker notes under `### Notes`, like
//!   PPTX. Pages whose style sets `presentation:visibility="hidden"` are
//!   skipped with `hidden_slide_skipped` unless `include_hidden_content`.
//!   Master-page placeholders (date, footer, page number) are not read.
//! - Shares the call's `Budget`: XML parts are bounded by depth/node count and
//!   each block ticks the deadline.
//! - Whitespace follows ODF: runs collapse to one space; `text:s c=N` (capped
//!   at 64), `text:tab` and `text:line-break` are explicit.

use std::collections::HashMap;
use std::rc::Rc;

use crate::archive::{ArchiveError, ZipGuard};
use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::{Warning, WarningCode};
use crate::ir::{Document, ListItem, Node, TableCell};
use crate::limits::{Budget, LimitExceeded};
use crate::xml::{Ev, Pull, Tag, XmlError, each_child, find_first};

const MAX_STYLE_CHAIN: usize = 16;
const MAX_SPACES: usize = 64;

/// Result of parsing an ODT package.
pub(crate) struct OdtOutput {
    pub doc: Document,
    pub title: Option<String>,
    pub warnings: Vec<Warning>,
    pub paragraphs: usize,
    pub tables: usize,
    /// Rendered slides (presentations only).
    pub slides: usize,
}

/// Which OpenDocument body to read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OdfKind {
    Text,
    Presentation,
}

impl OdfKind {
    fn mime(self) -> &'static str {
        match self {
            OdfKind::Text => "application/vnd.oasis.opendocument.text",
            OdfKind::Presentation => "application/vnd.oasis.opendocument.presentation",
        }
    }

    fn error(self, msg: String) -> Error {
        match self {
            OdfKind::Text => Error::OdtExtract(msg),
            OdfKind::Presentation => Error::OdpExtract(msg),
        }
    }
}

fn archive_err(e: ArchiveError) -> Error {
    match e {
        ArchiveError::Limit(m) => Error::ResourceLimit(m),
        ArchiveError::Invalid(m) => Error::OdtExtract(m),
    }
}

fn xml_err(part: &str, e: XmlError) -> Error {
    match e {
        XmlError::Limit(m) => {
            Error::ResourceLimit(LimitExceeded::new(m.kind, format!("{part}: {}", m.detail)))
        }
        XmlError::Invalid(m) => Error::OdtExtract(format!("{part}: {m}")),
    }
}

/// Embedded formula objects read per document.
const MAX_FORMULA_OBJECTS: usize = 1024;

/// Package path of an embedded object's `content.xml`, or `None` for hrefs
/// that leave the package (URLs, absolute or parent paths).
fn object_content_path(href: &str) -> Option<String> {
    let href = href.trim().trim_start_matches("./");
    if href.is_empty()
        || href.contains(':')
        || href.starts_with('/')
        || href.split('/').any(|seg| seg == "..")
    {
        return None;
    }
    Some(format!("{}/content.xml", href.trim_end_matches('/')))
}

/// Embedded formula objects, read on first use and cached by href.
struct Formulas<'z> {
    zip: ZipGuard<'z>,
    max_depth: usize,
    cache: HashMap<String, Option<Rc<str>>>,
}

impl Formulas<'_> {
    /// TeX of the formula object at `href`. Charts and other objects have no
    /// `math` root and a broken object is skipped, never failing the document.
    fn get(&mut self, href: &str, budget: &Budget) -> Option<Rc<str>> {
        if let Some(hit) = self.cache.get(href) {
            return hit.clone();
        }
        if self.cache.len() >= MAX_FORMULA_OBJECTS {
            return None;
        }
        let tex = self.read(href, budget);
        self.cache.insert(href.to_string(), tex.clone());
        tex
    }

    fn read(&mut self, href: &str, budget: &Budget) -> Option<Rc<str>> {
        budget.check_time().ok()?;
        let path = object_content_path(href)?;
        let bytes = self.zip.read(&path).ok()??;
        let mut p = Pull::new(&bytes, self.max_depth, budget);
        let mut tex = None;
        each_child(&mut p, |p, t| {
            if tex.is_some() || t.local() != "math" {
                return p.skip();
            }
            tex = Some(crate::mathml::to_tex(&p.subtree(&t)?));
            Ok(())
        })
        .ok()?;
        tex.filter(|t| !t.is_empty()).map(Rc::from)
    }
}

// ─── Styles ─────────────────────────────────────────────────────────

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Fmt {
    bold: bool,
    italic: bool,
    strike: bool,
}

#[derive(Default)]
struct Style {
    parent: Option<String>,
    bold: Option<bool>,
    italic: Option<bool>,
    strike: Option<bool>,
    outline: Option<u8>,
    display_name: Option<String>,
    /// `text:display="none"` on the style's text properties.
    hidden: Option<bool>,
    /// `presentation:visibility="hidden"` on a drawing-page style.
    slide_hidden: bool,
}

/// Styles of one part. Within a part the first definition of a name wins
/// (what the tree walk did); a later part overrides an earlier one.
#[derive(Default)]
struct StyleSet {
    styles: HashMap<String, Style>,
    /// List style name → ordered flag per level (index 0 = level 1).
    lists: HashMap<String, Vec<bool>>,
}

/// Elements whose children hold style definitions (and the document root).
fn is_style_container(name: &str) -> bool {
    matches!(
        name,
        "document-styles" | "document-content" | "styles" | "automatic-styles" | "master-styles"
    )
}

impl StyleSet {
    /// A `style:style` or `text:list-style` element just started; consumed.
    fn add(&mut self, p: &mut Pull<'_, '_>, t: &Tag<'_>) -> Result<(), XmlError> {
        let name = t.attr("name").map(|n| n.into_owned());
        if t.local() == "style" {
            let style = parse_style(p, t)?;
            if let Some(name) = name {
                self.styles.entry(name).or_insert(style);
            }
            return Ok(());
        }
        let mut levels: Vec<(usize, bool)> = Vec::new();
        each_child(p, |p, l| {
            if let Some(level) = l.attr("level").and_then(|v| v.parse::<usize>().ok())
                && (1..=10).contains(&level)
            {
                levels.push((level, l.local() == "list-level-style-number"));
            }
            p.skip()
        })?;
        if let Some(name) = name {
            levels.sort_unstable();
            let mut v = vec![false; 10];
            for (l, ordered) in levels {
                v[l - 1] = ordered;
            }
            self.lists.entry(name).or_insert(v);
        }
        Ok(())
    }

    /// Every definition in a styles-only part.
    fn read(p: &mut Pull<'_, '_>) -> Result<Self, XmlError> {
        let mut set = StyleSet::default();
        set.walk(p)?;
        Ok(set)
    }

    /// Children of a container (or the root): definitions and nested containers.
    fn walk(&mut self, p: &mut Pull<'_, '_>) -> Result<(), XmlError> {
        each_child(p, |p, t| match t.local() {
            "style" | "list-style" => self.add(p, &t),
            n if is_style_container(n) => self.walk(p),
            _ => p.skip(),
        })
    }
}

#[derive(Default)]
struct Styles {
    /// `styles.xml`.
    base: StyleSet,
    /// `content.xml` (automatic styles), consulted first.
    content: StyleSet,
}

impl Styles {
    fn style(&self, name: &str) -> Option<&Style> {
        self.content
            .styles
            .get(name)
            .or_else(|| self.base.styles.get(name))
    }

    fn list(&self, name: &str) -> Option<&Vec<bool>> {
        self.content
            .lists
            .get(name)
            .or_else(|| self.base.lists.get(name))
    }

    /// Resolve a style chain into (text formatting, outline level, is_title).
    fn resolve(&self, name: Option<&str>) -> (Fmt, Option<u8>, bool) {
        let mut fmt = (None, None, None);
        let mut outline = None;
        let mut title = false;
        let mut cur = name;
        for _ in 0..MAX_STYLE_CHAIN {
            let Some(n) = cur else { break };
            let Some(s) = self.style(n) else { break };
            fmt.0 = fmt.0.or(s.bold);
            fmt.1 = fmt.1.or(s.italic);
            fmt.2 = fmt.2.or(s.strike);
            outline = outline.or(s.outline);
            let shown = s.display_name.as_deref().unwrap_or(n);
            title |= shown.eq_ignore_ascii_case("title");
            cur = s.parent.as_deref();
        }
        (
            Fmt {
                bold: fmt.0.unwrap_or(false),
                italic: fmt.1.unwrap_or(false),
                strike: fmt.2.unwrap_or(false),
            },
            outline,
            title,
        )
    }

    /// Whether a style chain hides its text (`text:display="none"`).
    fn hidden(&self, name: Option<&str>) -> bool {
        let mut cur = name;
        for _ in 0..MAX_STYLE_CHAIN {
            let Some(s) = cur.and_then(|n| self.style(n)) else {
                break;
            };
            if let Some(h) = s.hidden {
                return h;
            }
            cur = s.parent.as_deref();
        }
        false
    }

    fn slide_hidden(&self, name: Option<&str>) -> bool {
        name.and_then(|n| self.style(n))
            .is_some_and(|s| s.slide_hidden)
    }

    fn list_ordered(&self, style: Option<&str>, level: usize) -> bool {
        style
            .and_then(|s| self.list(s))
            .and_then(|v| v.get(level.min(9)))
            .copied()
            .unwrap_or(false)
    }
}

/// A `style:style` just started; consumed. Properties come from its first
/// `style:text-properties` and first `style:drawing-page-properties`.
fn parse_style(p: &mut Pull<'_, '_>, e: &Tag<'_>) -> Result<Style, XmlError> {
    let (mut bold, mut italic, mut strike, mut hidden) = (None, None, None, None);
    let (mut props_seen, mut page_seen, mut slide_hidden) = (false, false, false);
    each_child(p, |p, c| {
        match c.local() {
            "text-properties" if !props_seen => {
                props_seen = true;
                bold = c
                    .attr("font-weight")
                    .map(|w| w == "bold" || w.parse::<u32>().map(|n| n >= 600).unwrap_or(false));
                italic = c
                    .attr("font-style")
                    .map(|s| s == "italic" || s == "oblique");
                strike = c.attr("text-line-through-style").map(|s| s != "none");
                hidden = c.attr("display").map(|d| d == "none");
            }
            "drawing-page-properties" if !page_seen => {
                page_seen = true;
                slide_hidden = c.attr("visibility").as_deref() == Some("hidden");
            }
            _ => {}
        }
        p.skip()
    })?;
    Ok(Style {
        parent: e.attr("parent-style-name").map(|v| v.into_owned()),
        bold,
        italic,
        strike,
        outline: e
            .attr("default-outline-level")
            .and_then(|l| l.parse::<u8>().ok())
            .filter(|l| *l > 0)
            .map(|l| l.min(6)),
        display_name: e.attr("display-name").map(|v| v.into_owned()),
        hidden,
        slide_hidden,
    })
}

// ─── Inline runs ────────────────────────────────────────────────────

enum Run {
    Text {
        text: String,
        fmt: Fmt,
        link: Option<String>,
    },
    Break,
    Math(Rc<str>),
}

/// What [`Inline::walk`] does after one event.
enum Step {
    Done,
    Next,
    /// Walk the child just started with this format and, if `Some`, link.
    Into(Fmt, Option<String>),
}

struct Inline<'s> {
    styles: &'s Styles,
    include_hidden: bool,
    /// Hidden spans/fields skipped.
    hidden: usize,
    runs: Vec<Run>,
    /// Text events not yet collapsed: adjacent text (split by entity
    /// references or comments) is one text node, as in a tree.
    pending: String,
}

impl Inline<'_> {
    fn push_text(&mut self, text: &str, fmt: Fmt, link: &Option<String>) {
        if text.is_empty() {
            return;
        }
        if let Some(Run::Text {
            text: prev,
            fmt: f,
            link: l,
        }) = self.runs.last_mut()
            && *f == fmt
            && l == link
        {
            prev.push_str(text);
            return;
        }
        self.runs.push(Run::Text {
            text: text.to_string(),
            fmt,
            link: link.clone(),
        });
    }

    fn flush(&mut self, fmt: Fmt, link: &Option<String>) {
        if !self.pending.is_empty() {
            let text = collapse(&std::mem::take(&mut self.pending));
            self.push_text(&text, fmt, link);
        }
    }

    /// Inline content of the element just started, consumed. Recursion follows
    /// element nesting, which the reader caps; each level's frame stays small
    /// because the per-child work lives in [`Inline::step`].
    fn walk(
        &mut self,
        p: &mut Pull<'_, '_>,
        formulas: &mut Formulas<'_>,
        budget: &Budget,
        fmt: Fmt,
        link: &Option<String>,
    ) -> Result<(), XmlError> {
        loop {
            match self.step(p, formulas, budget, fmt, link)? {
                Step::Done => return Ok(()),
                Step::Next => {}
                Step::Into(f, None) => self.walk(p, formulas, budget, f, link)?,
                Step::Into(f, Some(l)) => self.walk(p, formulas, budget, f, &Some(l))?,
            }
        }
    }

    /// Handle the next event of the element being walked.
    #[inline(never)]
    fn step(
        &mut self,
        p: &mut Pull<'_, '_>,
        formulas: &mut Formulas<'_>,
        budget: &Budget,
        fmt: Fmt,
        link: &Option<String>,
    ) -> Result<Step, XmlError> {
        loop {
            let e = match p.next()? {
                Ev::Text(t) => {
                    self.pending.push_str(&t);
                    continue;
                }
                Ev::End | Ev::Eof => {
                    self.flush(fmt, link);
                    return Ok(Step::Done);
                }
                Ev::Start(e) => e,
            };
            self.flush(fmt, link);
            match e.local() {
                "span"
                    if !self.include_hidden
                        && self.styles.hidden(e.attr("style-name").as_deref()) =>
                {
                    self.hidden += 1;
                    p.skip()?;
                }
                "hidden-text" | "hidden-paragraph" if !self.include_hidden => {
                    self.hidden += 1;
                    p.skip()?;
                }
                "span" => {
                    let (f, _, _) = self.styles.resolve(e.attr("style-name").as_deref());
                    let merged = Fmt {
                        bold: fmt.bold || f.bold,
                        italic: fmt.italic || f.italic,
                        strike: fmt.strike || f.strike,
                    };
                    return Ok(Step::Into(merged, None));
                }
                "a" => {
                    let href = e
                        .attr("href")
                        .map(|h| h.trim().to_string())
                        .filter(|h| !h.is_empty())
                        .map(|h| h.replace(' ', "%20"));
                    return Ok(match href {
                        Some(h) => Step::Into(fmt, Some(h)),
                        None => Step::Into(fmt, None),
                    });
                }
                "s" => {
                    let n = e
                        .attr("c")
                        .and_then(|c| c.parse::<usize>().ok())
                        .unwrap_or(1)
                        .clamp(1, MAX_SPACES);
                    p.skip()?;
                    self.push_text(&" ".repeat(n), fmt, link);
                }
                "tab" => {
                    p.skip()?;
                    self.push_text(" ", fmt, link);
                }
                "line-break" => {
                    p.skip()?;
                    self.runs.push(Run::Break);
                }
                "frame" => {
                    if let Some(tex) = frame_formula(p, formulas, budget)? {
                        self.runs.push(Run::Math(tex));
                    }
                }
                // Not body text.
                "note"
                | "annotation"
                | "annotation-end"
                | "custom-shape"
                | "bookmark"
                | "bookmark-start"
                | "bookmark-end"
                | "reference-mark"
                | "reference-mark-start"
                | "reference-mark-end"
                | "change"
                | "change-start"
                | "change-end"
                | "soft-page-break"
                | "toc-mark"
                | "alphabetical-index-mark"
                | "user-index-mark" => p.skip()?,
                // Fields (dates, page numbers, …) and anything else: keep text.
                _ => return Ok(Step::Into(fmt, None)),
            }
            return Ok(Step::Next);
        }
    }

    fn into_nodes(self) -> Vec<Node> {
        let mut out: Vec<Node> = Vec::new();
        let mut runs = self.runs.into_iter().peekable();
        while let Some(run) = runs.next() {
            match run {
                Run::Break => out.push(Node::LineBreak),
                Run::Math(tex) => out.push(Node::Math {
                    tex: tex.to_string(),
                }),
                Run::Text { text, fmt, link } => {
                    // Group following runs that share the link into one link node.
                    let mut group = vec![(text, fmt)];
                    while let Some(Run::Text { link: l, .. }) = runs.peek() {
                        if *l != link {
                            break;
                        }
                        if let Some(Run::Text { text, fmt, .. }) = runs.next() {
                            group.push((text, fmt));
                        }
                    }
                    let mut children = Vec::new();
                    for (text, fmt) in group {
                        children.extend(styled(text, fmt));
                    }
                    match link {
                        Some(url) => {
                            let (lead, inner, trail) = split_edges(children);
                            out.extend(lead);
                            if !inner.is_empty() {
                                out.push(Node::Link {
                                    url,
                                    title: None,
                                    children: inner,
                                });
                            }
                            out.extend(trail);
                        }
                        None => out.extend(children),
                    }
                }
            }
        }
        tidy(out)
    }
}

/// Formula in the `draw:frame` just started (consumed): its first
/// `draw:object`, holding MathML inline or naming an embedded object.
fn frame_formula(
    p: &mut Pull<'_, '_>,
    formulas: &mut Formulas<'_>,
    budget: &Budget,
) -> Result<Option<Rc<str>>, XmlError> {
    let mut out: Option<Option<Rc<str>>> = None;
    each_child(p, |p, o| {
        if out.is_some() || o.local() != "object" {
            return p.skip();
        }
        let href = o.attr("href").map(|h| h.into_owned());
        let mut math: Option<String> = None;
        each_child(p, |p, m| {
            if math.is_none() && m.local() == "math" {
                math = Some(crate::mathml::to_tex(&p.subtree(&m)?));
                Ok(())
            } else {
                p.skip()
            }
        })?;
        out = Some(match math {
            Some(tex) => (!tex.is_empty()).then(|| Rc::from(tex)),
            None => href.and_then(|h| formulas.get(&h, budget)),
        });
        Ok(())
    })?;
    Ok(out.flatten())
}

/// Collapse XML whitespace runs to single spaces (ODF text semantics).
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        // Invisible editing artefacts (zero-width space, BOM) carried over
        // from Office files: same rule as the PPTX reader.
        if matches!(c, '\u{200B}' | '\u{FEFF}') {
            continue;
        }
        if c.is_whitespace() {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

/// Wrap text in formatting, keeping edge whitespace outside the markers.
fn styled(text: String, fmt: Fmt) -> Vec<Node> {
    if fmt == Fmt::default() || text.trim().is_empty() {
        return vec![Node::Text(text)];
    }
    let start = text.len() - text.trim_start().len();
    let end = text.trim_end().len();
    let mut node = Node::Text(text[start..end].to_string());
    if fmt.strike {
        node = Node::Strikethrough {
            children: vec![node],
        };
    }
    if fmt.italic {
        node = Node::Italic {
            children: vec![node],
        };
    }
    if fmt.bold {
        node = Node::Bold {
            children: vec![node],
        };
    }
    let mut out = Vec::new();
    if start > 0 {
        out.push(Node::Text(text[..start].to_string()));
    }
    out.push(node);
    if end < text.len() {
        out.push(Node::Text(text[end..].to_string()));
    }
    out
}

/// Split leading/trailing whitespace-only text nodes off a node list.
fn split_edges(mut nodes: Vec<Node>) -> (Vec<Node>, Vec<Node>, Vec<Node>) {
    let mut lead = Vec::new();
    while matches!(nodes.first(), Some(Node::Text(t)) if t.trim().is_empty()) {
        lead.push(nodes.remove(0));
    }
    let mut trail = Vec::new();
    while matches!(nodes.last(), Some(Node::Text(t)) if t.trim().is_empty()) {
        trail.insert(0, nodes.pop().expect("non-empty"));
    }
    (lead, nodes, trail)
}

fn tidy(nodes: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(nodes.len());
    for n in nodes {
        match (out.last_mut(), n) {
            (Some(Node::Text(prev)), Node::Text(t)) => {
                if prev.ends_with(' ') && t.starts_with(' ') {
                    prev.push_str(t.trim_start());
                } else {
                    prev.push_str(&t);
                }
            }
            (_, Node::Text(t)) if t.is_empty() => {}
            (_, n) => out.push(n),
        }
    }
    while matches!(out.first(), Some(Node::LineBreak)) {
        out.remove(0);
    }
    while matches!(out.last(), Some(Node::LineBreak)) {
        out.pop();
    }
    out
}

fn is_blank(nodes: &[Node]) -> bool {
    nodes.iter().all(|n| match n {
        Node::Text(t) => t.trim().is_empty(),
        Node::LineBreak => true,
        Node::Bold { children }
        | Node::Italic { children }
        | Node::Strikethrough { children }
        | Node::Link { children, .. } => is_blank(children),
        _ => false,
    })
}

/// A paragraph of formulas only (whitespace aside) becomes display math.
fn display_formulas(nodes: &[Node]) -> Option<Vec<Node>> {
    let mut blocks = Vec::new();
    for n in nodes {
        match n {
            Node::Math { tex } => blocks.push(Node::MathBlock {
                tex: tex.clone(),
                source: None,
            }),
            Node::Text(t) if t.trim().is_empty() => {}
            Node::LineBreak => {}
            _ => return None,
        }
    }
    (!blocks.is_empty()).then_some(blocks)
}

/// Append a list. Producers split one visual list into consecutive
/// `text:list`s (LibreOffice writes one per outline paragraph in ODP) and put
/// a deeper level in an item holding only the nested list; so a directly
/// preceding list of the same kind is continued (bullets always, numbers only
/// with `continue-numbering` / `continue-list`), and a nested-list-only item
/// folds into the previous item.
fn push_list(out: &mut Vec<Node>, ordered: bool, continues: bool, items: Vec<ListItem>) {
    if continues
        && let Some(Node::List {
            ordered: o,
            items: prev,
            ..
        }) = out.last_mut()
        && *o == ordered
    {
        for item in items {
            push_item(prev, item);
        }
        return;
    }
    let mut merged = Vec::with_capacity(items.len());
    for item in items {
        push_item(&mut merged, item);
    }
    out.push(Node::List {
        ordered,
        start: None,
        items: merged,
        source: None,
    });
}

fn push_item(items: &mut Vec<ListItem>, item: ListItem) {
    if let [Node::List { .. }] = item.children.as_slice()
        && let Some(prev) = items.last_mut()
    {
        if let Some(Node::List {
            ordered,
            items: nested,
            ..
        }) = item.children.into_iter().next()
        {
            // Nested levels are bullets or continue their own numbering.
            push_list(&mut prev.children, ordered, true, nested);
        }
        return;
    }
    items.push(item);
}

fn plain(nodes: &[Node]) -> String {
    let mut out = String::new();
    let mut stack: Vec<&Node> = nodes.iter().rev().collect();
    while let Some(n) = stack.pop() {
        match n {
            Node::Text(t) => out.push_str(t),
            Node::LineBreak => out.push(' '),
            Node::Math { tex } => out.push_str(tex),
            Node::Bold { children }
            | Node::Italic { children }
            | Node::Strikethrough { children }
            | Node::Link { children, .. } => stack.extend(children.iter().rev()),
            _ => {}
        }
    }
    out
}

// ─── Blocks ─────────────────────────────────────────────────────────

struct Ctx<'c, 'z> {
    styles: &'c Styles,
    formulas: &'c mut Formulas<'z>,
    config: &'c MarkkitBuilder,
    budget: &'c Budget,
    /// Hidden paragraphs, sections, spans and fields skipped.
    hidden: usize,
    title: Option<String>,
    warnings: Vec<Warning>,
    paragraphs: usize,
    tables: usize,
}

type R<T> = Result<T, XmlError>;

impl Ctx<'_, '_> {
    /// Inline content of the element just started, consumed.
    fn inline(&mut self, p: &mut Pull<'_, '_>, fmt: Fmt) -> R<Vec<Node>> {
        let mut inline = Inline {
            styles: self.styles,
            include_hidden: self.config.include_hidden_content,
            hidden: 0,
            runs: Vec::new(),
            pending: String::new(),
        };
        inline.walk(p, self.formulas, self.budget, fmt, &None)?;
        self.hidden += inline.hidden;
        Ok(inline.into_nodes())
    }

    fn is_hidden(&self, el: &Tag<'_>) -> bool {
        !self.config.include_hidden_content
            && (el.attr("display").as_deref() == Some("none")
                || self.styles.hidden(el.attr("style-name").as_deref()))
    }

    fn deadline(&self) -> R<()> {
        if self.budget.expired() {
            return Err(XmlError::Limit(timeout(self.budget)));
        }
        Ok(())
    }

    /// Convert block-level children of the element just started (named
    /// `parent`). `list` carries the active list style and nesting level for
    /// `text:list` children.
    fn blocks(
        &mut self,
        p: &mut Pull<'_, '_>,
        parent: &str,
        list: (Option<&str>, usize),
        out: &mut Vec<Node>,
    ) -> R<()> {
        each_child(p, |p, child| {
            self.deadline()?;
            let name = child.local();
            if matches!(name, "h" | "p" | "section") && self.is_hidden(&child) {
                self.hidden += 1;
                return p.skip();
            }
            match name {
                "h" | "p" => self.paragraph(p, &child, out),
                "list" => {
                    let own = child.attr("style-name").map(|s| s.into_owned());
                    let style = own.as_deref().or(list.0);
                    let level = if parent == "list-item" || parent == "list-header" {
                        list.1 + 1
                    } else {
                        0
                    };
                    let ordered = self.styles.list_ordered(style, level);
                    let mut items = Vec::new();
                    each_child(p, |p, item| {
                        let kind = item.local();
                        if kind != "list-item" && kind != "list-header" {
                            return p.skip();
                        }
                        let mut children = Vec::new();
                        self.blocks(p, kind, (style, level), &mut children)?;
                        if !children.is_empty() {
                            items.push(ListItem::new(children));
                        }
                        Ok(())
                    })?;
                    if !items.is_empty() {
                        let continues = !ordered
                            || child.attr("continue-numbering").as_deref() == Some("true")
                            || child.attr("continue-list").is_some();
                        push_list(out, ordered, continues, items);
                    }
                    Ok(())
                }
                "table" => self.table(p, out),
                "section" => self.blocks(p, "section", list, out),
                _ => p.skip(),
            }
        })
    }

    fn paragraph(&mut self, p: &mut Pull<'_, '_>, el: &Tag<'_>, out: &mut Vec<Node>) -> R<()> {
        let (fmt, outline, is_title) = self.styles.resolve(el.attr("style-name").as_deref());
        // Paragraph-level weight usually means "styled heading", not inline bold.
        let level = if el.local() == "h" {
            Some(
                el.attr("outline-level")
                    .and_then(|l| l.parse::<u8>().ok())
                    .unwrap_or(1)
                    .clamp(1, 6),
            )
        } else if is_title {
            Some(1)
        } else {
            outline
        };
        let base = if level.is_some() { Fmt::default() } else { fmt };
        let children = self.inline(p, base)?;
        if is_blank(&children) {
            return Ok(());
        }
        self.paragraphs += 1;
        if is_title && self.title.is_none() {
            let t = plain(&children).trim().to_string();
            if !t.is_empty() {
                self.title = Some(t);
            }
        }
        if level.is_none()
            && let Some(blocks) = display_formulas(&children)
        {
            out.extend(blocks);
            return Ok(());
        }
        out.push(match level {
            Some(level) => Node::heading(level, children),
            None => Node::paragraph(children),
        });
        Ok(())
    }

    /// The `table:table` just started, consumed.
    fn table(&mut self, p: &mut Pull<'_, '_>, out: &mut Vec<Node>) -> R<()> {
        let max_cols = self.config.limits.max_sheet_cols.max(1);
        let max_rows = self.config.limits.max_sheet_rows.saturating_add(1);
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut truncated = false;
        let mut full = false;
        // Rows may sit in header-rows / row-groups; walk them in order.
        self.table_rows(p, max_rows, max_cols, &mut rows, &mut truncated, &mut full)?;
        while rows.last().is_some_and(|r| r.iter().all(String::is_empty)) {
            rows.pop();
        }
        let width = rows
            .iter()
            .map(|r| r.iter().rposition(|c| !c.is_empty()).map_or(0, |i| i + 1))
            .max()
            .unwrap_or(0);
        if width == 0 {
            return Ok(());
        }
        if truncated {
            self.warnings.push(Warning::new(
                WarningCode::TruncatedTable,
                format!(
                    "table truncated to {} rows / {max_cols} columns",
                    max_rows - 1
                ),
            ));
        }
        let cell = |s: &String| {
            TableCell::new(if s.is_empty() {
                vec![]
            } else {
                vec![Node::Text(s.clone())]
            })
        };
        let mut iter = rows.iter().map(|r| {
            let mut cells: Vec<TableCell> = r.iter().take(width).map(cell).collect();
            cells.resize_with(width, || TableCell::new(vec![]));
            cells
        });
        let headers = iter.next().unwrap_or_default();
        self.tables += 1;
        out.push(Node::Table {
            alignments: Vec::new(),
            headers,
            rows: iter.collect(),
            source: None,
        });
        Ok(())
    }

    /// Rows of the table (or row group) just started. Once `full`, the rest of
    /// the table is skipped unread, like the tree walk that stopped there.
    fn table_rows(
        &mut self,
        p: &mut Pull<'_, '_>,
        max_rows: usize,
        max_cols: usize,
        rows: &mut Vec<Vec<String>>,
        truncated: &mut bool,
        full: &mut bool,
    ) -> R<()> {
        each_child(p, |p, e| {
            if *full {
                return p.skip();
            }
            match e.local() {
                "table-header-rows" | "table-rows" | "table-row-group" => {
                    self.table_rows(p, max_rows, max_cols, rows, truncated, full)
                }
                "table-row" => {
                    let repeat = e
                        .attr("number-rows-repeated")
                        .and_then(|r| r.parse::<usize>().ok())
                        .unwrap_or(1)
                        .max(1);
                    let row = self.table_row(p, max_cols, truncated)?;
                    for _ in 0..repeat {
                        if rows.len() >= max_rows {
                            // Padding rows past the cap are common and empty.
                            if row.iter().any(|c| !c.is_empty()) {
                                *truncated = true;
                            }
                            *full = true;
                            break;
                        }
                        rows.push(row.clone());
                    }
                    Ok(())
                }
                _ => p.skip(),
            }
        })
    }

    /// The `table:table-row` just started, consumed.
    fn table_row(
        &mut self,
        p: &mut Pull<'_, '_>,
        max_cols: usize,
        truncated: &mut bool,
    ) -> R<Vec<String>> {
        let mut cells = Vec::new();
        let mut done = false;
        each_child(p, |p, c| {
            let kind = c.local();
            if done || (kind != "table-cell" && kind != "covered-table-cell") {
                return p.skip();
            }
            let repeat = c
                .attr("number-columns-repeated")
                .and_then(|r| r.parse::<usize>().ok())
                .unwrap_or(1)
                .max(1);
            let text = if kind == "table-cell" {
                let mut parts = Vec::new();
                // Paragraph text of the cell in document order (nested tables flattened).
                self.cell_text(p, &mut parts)?;
                parts.join(" ")
            } else {
                p.skip()?;
                String::new()
            };
            for _ in 0..repeat {
                if cells.len() >= max_cols {
                    if !text.is_empty() {
                        *truncated = true;
                    }
                    done = true;
                    return Ok(());
                }
                cells.push(text.clone());
            }
            Ok(())
        })?;
        Ok(cells)
    }

    fn cell_text(&mut self, p: &mut Pull<'_, '_>, parts: &mut Vec<String>) -> R<()> {
        each_child(p, |p, child| match child.local() {
            "p" | "h" if self.is_hidden(&child) => {
                self.hidden += 1;
                p.skip()
            }
            "p" | "h" => {
                let t = plain(&self.inline(p, Fmt::default())?);
                if !t.trim().is_empty() {
                    parts.push(t.trim().to_string());
                }
                Ok(())
            }
            _ => self.cell_text(p, parts),
        })
    }
}

fn timeout(budget: &Budget) -> LimitExceeded {
    match budget.timeout_error() {
        Error::ResourceLimit(m) => m,
        other => LimitExceeded::new(crate::limits::LimitKind::Timeout, other.to_string()),
    }
}

/// Result of converting a body.
struct BodyOut {
    nodes: Vec<Node>,
    slides: usize,
    hidden: usize,
    title: Option<String>,
    warnings: Vec<Warning>,
    paragraphs: usize,
    tables: usize,
}

struct ContentRun {
    /// A style definition came after the body was converted.
    late_styles: bool,
    body: Option<BodyOut>,
}

struct PassEnv<'a> {
    content: &'a [u8],
    depth: usize,
    budget: &'a Budget,
    config: &'a MarkkitBuilder,
    body_name: &'a str,
}

impl PassEnv<'_> {
    /// Stream content.xml: collect its styles (when `collect`) and convert the
    /// first `office:body`'s `office:text` / `office:presentation`.
    fn run(
        &self,
        styles: &mut Styles,
        formulas: &mut Formulas<'_>,
        collect: bool,
    ) -> R<ContentRun> {
        let mut run = ContentRun {
            late_styles: false,
            body: None,
        };
        let mut body_seen = false;
        let mut p = Pull::new(self.content, self.depth, self.budget);
        self.walk(
            &mut p,
            true,
            collect,
            styles,
            formulas,
            &mut body_seen,
            &mut run,
        )?;
        Ok(run)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        &self,
        p: &mut Pull<'_, '_>,
        container: bool,
        collect: bool,
        styles: &mut Styles,
        formulas: &mut Formulas<'_>,
        body_seen: &mut bool,
        run: &mut ContentRun,
    ) -> R<()> {
        each_child(p, |p, t| match t.local() {
            "body" if !*body_seen => {
                *body_seen = true;
                let mut done = false;
                each_child(p, |p, b| {
                    if done || b.local() != self.body_name {
                        return p.skip();
                    }
                    done = true;
                    run.body = Some(self.body(p, styles, formulas)?);
                    Ok(())
                })
            }
            "style" | "list-style" if container => {
                if !collect {
                    return p.skip();
                }
                run.late_styles |= *body_seen;
                styles.content.add(p, &t)
            }
            n => {
                let container = container && is_style_container(n);
                self.walk(p, container, collect, styles, formulas, body_seen, run)
            }
        })
    }

    fn body(
        &self,
        p: &mut Pull<'_, '_>,
        styles: &Styles,
        formulas: &mut Formulas<'_>,
    ) -> R<BodyOut> {
        let mut ctx = Ctx {
            styles,
            formulas,
            config: self.config,
            budget: self.budget,
            hidden: 0,
            title: None,
            warnings: Vec::new(),
            paragraphs: 0,
            tables: 0,
        };
        let mut nodes = Vec::new();
        let mut slides = 0;
        if self.body_name == "text" {
            ctx.blocks(p, "text", (None, 0), &mut nodes)?;
        } else {
            slides = ctx.slides(p, &mut nodes)?;
        }
        Ok(BodyOut {
            nodes,
            slides,
            hidden: ctx.hidden,
            title: ctx.title,
            warnings: ctx.warnings,
            paragraphs: ctx.paragraphs,
            tables: ctx.tables,
        })
    }
}

// ─── Entry point ────────────────────────────────────────────────────

pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
    kind: OdfKind,
) -> Result<OdtOutput, Error> {
    // Low-level archive/XML errors are `OdtExtract`; the ODP entry point
    // re-labels them.
    let mut zip = ZipGuard::open(bytes, config).map_err(archive_err)?;
    let depth = config.limits.nesting_depth();
    if let Some(mime) = zip.read("mimetype").map_err(archive_err)? {
        let mime = String::from_utf8_lossy(&mime);
        let mime = mime.trim();
        if !mime.starts_with(kind.mime()) {
            return Err(kind.error(format!(
                "not an OpenDocument {} ({mime})",
                match kind {
                    OdfKind::Text => "text document",
                    OdfKind::Presentation => "presentation",
                }
            )));
        }
    }
    let content = zip
        .read("content.xml")
        .map_err(archive_err)?
        .ok_or_else(|| kind.error("missing content.xml".into()))?;
    let mut styles = Styles::default();
    if let Some(bytes) = zip.read("styles.xml").map_err(archive_err)? {
        styles.base = StyleSet::read(&mut Pull::new(&bytes, depth, budget))
            .map_err(|e| xml_err("styles.xml", e))?;
    }
    let meta_title = match zip.read("meta.xml").map_err(archive_err)? {
        Some(bytes) => {
            let mut title = None;
            find_first(
                &mut Pull::new(&bytes, depth, budget),
                "title",
                &mut |p, _| {
                    title = Some(collapse(&p.text()?).trim().to_string());
                    Ok(())
                },
            )
            .map_err(|e| xml_err("meta.xml", e))?;
            title.filter(|t| !t.is_empty())
        }
        None => None,
    };

    let body_name = match kind {
        OdfKind::Text => "text",
        OdfKind::Presentation => "presentation",
    };
    let mut formulas = Formulas {
        zip,
        max_depth: depth,
        cache: HashMap::new(),
    };
    // One pass over content.xml: automatic styles (which precede the body in
    // a conforming file) are collected as they come and the body is converted
    // when reached. Should a style definition follow the body, the body is
    // converted again with every style known, as the tree walk would have.
    let env = PassEnv {
        content: &content,
        depth,
        budget,
        config,
        body_name,
    };
    let before = budget.nodes_used();
    let mut run = env
        .run(&mut styles, &mut formulas, true)
        .map_err(|e| xml_err("content.xml", e))?;
    if run.late_styles {
        // The second pass re-reads bytes already charged: count them once,
        // as a single tree build would.
        let after = budget.nodes_used();
        budget.set_nodes_used(before);
        run = env
            .run(&mut styles, &mut formulas, false)
            .map_err(|e| xml_err("content.xml", e))?;
        budget.set_nodes_used(budget.nodes_used().max(after));
    }
    let Some(mut ctx) = run.body else {
        return Err(kind.error(format!("content.xml has no office:{body_name} body")));
    };
    let (nodes, slides) = (std::mem::take(&mut ctx.nodes), ctx.slides);
    budget.check_time()?;
    if ctx.hidden > 0 {
        ctx.warnings.push(Warning::new(
            WarningCode::HiddenContentSkipped,
            format!("{} hidden element(s) skipped", ctx.hidden),
        ));
    }
    Ok(OdtOutput {
        doc: Document::new(nodes),
        title: meta_title.or(ctx.title),
        warnings: ctx.warnings,
        paragraphs: ctx.paragraphs,
        tables: ctx.tables,
        slides,
    })
}

// ─── Presentations ──────────────────────────────────────────────────

impl Ctx<'_, '_> {
    /// Render every `draw:page` of the body just started; returns the number rendered.
    fn slides(&mut self, p: &mut Pull<'_, '_>, out: &mut Vec<Node>) -> R<usize> {
        let mut rendered = 0;
        let mut n = 0;
        each_child(p, |p, page| {
            if page.local() != "page" {
                return p.skip();
            }
            n += 1;
            self.deadline()?;
            if !self.config.include_hidden_content
                && self.styles.slide_hidden(page.attr("style-name").as_deref())
            {
                self.warnings.push(Warning::new(
                    WarningCode::HiddenSlideSkipped,
                    format!("slide {n} is hidden"),
                ));
                return p.skip();
            }
            let mut title: Option<Vec<Node>> = None;
            let mut blocks = Vec::new();
            let mut notes = Vec::new();
            // Notes are converted where they appear but their warnings go
            // after the slide's, as when shapes were walked first.
            let mut notes_warnings = Vec::new();
            let mut notes_seen = false;
            each_child(p, |p, c| {
                if c.local() == "notes" {
                    if notes_seen || !self.config.include_slide_notes {
                        return p.skip();
                    }
                    notes_seen = true;
                    let before = std::mem::take(&mut self.warnings);
                    let r = self.notes(p, &mut notes);
                    notes_warnings = std::mem::replace(&mut self.warnings, before);
                    return r;
                }
                self.shape(p, c, &mut title, &mut blocks)
            })?;
            self.warnings.append(&mut notes_warnings);
            if self.title.is_none()
                && let Some(t) = &title
            {
                let t = plain(t).split_whitespace().collect::<Vec<_>>().join(" ");
                if !t.is_empty() {
                    self.title = Some(t);
                }
            }
            let mut heading = vec![Node::Text(format!("Slide {n}"))];
            if let Some(t) = title.filter(|t| !is_blank(t)) {
                heading.push(Node::Text(": ".into()));
                heading.extend(t);
            }
            let start = out.len();
            out.push(Node::heading(2, heading));
            out.extend(blocks);
            if !notes.is_empty() {
                out.push(Node::heading(3, vec![Node::Text("Notes".into())]));
                out.extend(notes);
            }
            if self.config.track_sources {
                let page_no = u32::try_from(n).unwrap_or(u32::MAX);
                for node in &mut out[start..] {
                    node.set_source(crate::ir::Source::default().with_page(page_no));
                }
            }
            rendered += 1;
            Ok(())
        })?;
        Ok(rendered)
    }

    /// Speaker notes of the `presentation:notes` just started: the first text
    /// box of each `notes`-class frame.
    fn notes(&mut self, p: &mut Pull<'_, '_>, out: &mut Vec<Node>) -> R<()> {
        each_child(p, |p, frame| {
            if frame.local() != "frame" || frame.attr("class").as_deref() != Some("notes") {
                return p.skip();
            }
            let mut seen = false;
            each_child(p, |p, tb| {
                if seen || tb.local() != "text-box" {
                    return p.skip();
                }
                seen = true;
                self.blocks(p, "text-box", (None, 0), out)
            })
        })
    }

    /// Shapes of the page or group just started, in document order. Groups
    /// recurse only as deep as the reader's nesting cap.
    fn shapes(
        &mut self,
        p: &mut Pull<'_, '_>,
        title: &mut Option<Vec<Node>>,
        out: &mut Vec<Node>,
    ) -> R<()> {
        each_child(p, |p, shape| self.shape(p, shape, title, out))
    }

    fn shape(
        &mut self,
        p: &mut Pull<'_, '_>,
        shape: Tag<'_>,
        title: &mut Option<Vec<Node>>,
        out: &mut Vec<Node>,
    ) -> R<()> {
        match shape.local() {
            "frame" => {
                let class = shape.attr("class").map(|c| c.into_owned());
                if matches!(
                    class.as_deref(),
                    Some("notes" | "page-number" | "date-time" | "footer" | "header")
                ) {
                    return p.skip();
                }
                self.frame(p, class.as_deref() == Some("title"), title, out)
            }
            // Text inside drawn shapes (`draw:custom-shape`, `draw:rect`, ...).
            name @ ("custom-shape" | "rect" | "ellipse" | "polygon" | "path") => {
                let name = name.to_string();
                self.blocks(p, &name, (None, 0), out)
            }
            "g" => self.shapes(p, title, out),
            _ => p.skip(),
        }
    }

    /// A slide `draw:frame` just started: its first text box, or (when it has
    /// none) its first table.
    fn frame(
        &mut self,
        p: &mut Pull<'_, '_>,
        is_title: bool,
        title: &mut Option<Vec<Node>>,
        out: &mut Vec<Node>,
    ) -> R<()> {
        let mut text_box = false;
        // A table read before a later text box must leave no trace.
        let mut table: Option<(Vec<Node>, usize, usize, Vec<Warning>)> = None;
        each_child(p, |p, c| match c.local() {
            "text-box" if !text_box => {
                text_box = true;
                if is_title && title.is_none() {
                    let mut parts: Vec<Node> = Vec::new();
                    each_child(p, |p, para| {
                        if para.local() != "p" && para.local() != "h" {
                            return p.skip();
                        }
                        let inline = self.inline(p, Fmt::default())?;
                        if !is_blank(&inline) {
                            if !parts.is_empty() {
                                parts.push(Node::Text(" ".into()));
                            }
                            parts.extend(inline);
                        }
                        Ok(())
                    })?;
                    *title = Some(parts);
                    Ok(())
                } else {
                    // Straight into `out`: a list may continue the previous frame's.
                    self.blocks(p, "text-box", (None, 0), out)
                }
            }
            "table" if !text_box && table.is_none() => {
                let (tables, hidden) = (self.tables, self.hidden);
                let warnings = std::mem::take(&mut self.warnings);
                let mut t = Vec::new();
                let r = self.table(p, &mut t);
                let added = std::mem::replace(&mut self.warnings, warnings);
                table = Some((t, self.tables - tables, self.hidden - hidden, added));
                r
            }
            _ => p.skip(),
        })?;
        if text_box {
            if let Some((_, tables, hidden, _)) = table {
                self.tables -= tables;
                self.hidden -= hidden;
            }
        } else if let Some((mut t, _, _, mut warnings)) = table {
            self.warnings.append(&mut warnings);
            out.append(&mut t);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_whitespace() {
        assert_eq!(collapse("a \n\t b"), "a b");
        assert_eq!(collapse("  "), " ");
    }

    #[test]
    fn styled_moves_edge_whitespace() {
        let nodes = styled(
            " x ".into(),
            Fmt {
                bold: true,
                ..Fmt::default()
            },
        );
        assert_eq!(
            nodes,
            vec![
                Node::Text(" ".into()),
                Node::Bold {
                    children: vec![Node::Text("x".into())]
                },
                Node::Text(" ".into()),
            ]
        );
    }
}
