//! Parsed HTML page for embedders that pick and filter content themselves
//! (Fetchkit): parse once, walk events, render chosen nodes.
//!
//! Decisions (2026-12-31, design agreed with Fetchkit):
//! - Events come from the finished arena, not the tokenizer, so they are the
//!   same whether `html_renderer` streamed the page or fell back to
//!   html5ever, and the parser needs no callbacks. One extra walk over the
//!   arena is cheap next to the parse.
//! - The filter acts where element rules act (block and inline context),
//!   before them, after exclude selectors and the hidden-content check: it
//!   can drop or relabel, never add HTML or reveal hidden content (T9).
//!   Decisions are memoised per node, so a filter sees each element once
//!   per render.
//! - Limits: input size, node count and the nesting cap apply in
//!   [`HtmlPage::parse`]; every render gets a fresh deadline and the
//!   `max_output_size` cap.
//! - `HtmlPage` is not `Send`: html5ever's text buffers are reference
//!   counted without atomics and the crate has no `unsafe`. Parse and render
//!   in one synchronous step (or `spawn_blocking`).
//! - `html()` re-serializes: text and attribute values escaped, comments,
//!   non-content elements (script, style, svg, template, ...) and hidden
//!   ones dropped, `on*` attributes and `javascript:`/`vbscript:`/`data:`
//!   URLs removed, so the output is safe to re-parse or display.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use super::dom::{Edge, ElementRef, Html, Node as HtmlNode, NodeId, NodeRef};
use super::metadata::PageInfo;
use html5ever::local_name;

use super::parser::HtmlParser;
use super::select::Selector;
use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::Metadata;
use crate::limits::{Budget, LimitExceeded, LimitKind};
use crate::rules::ElementAction;

/// A parsed HTML page. Create with [`crate::Markkit::parse_html_page`].
pub struct HtmlPage {
    dom: Html,
    info: PageInfo,
    config: MarkkitBuilder,
    /// Per-node words and hidden flags, built in one pass on first use.
    index: OnceLock<Index>,
}

/// Per-node facts computed once per page, indexed by `NodeId::index()`.
/// Hidden decisions are cached here so `hidden()`, `text_len()` and
/// `html()` never re-parse `style`/`hidden` attributes per call.
struct Index {
    words: Vec<u32>,
    flags: Vec<u8>,
}

/// Hidden on its own.
const SELF_HIDDEN: u8 = 1;
/// Hidden on its own or inside a hidden element (or template contents).
const HIDDEN: u8 = 2;

impl std::fmt::Debug for HtmlPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HtmlPage")
            .field("nodes", &self.dom.tree.len())
            .finish_non_exhaustive()
    }
}

/// Stable handle of an element in one [`HtmlPage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeKey(NodeId);

/// A compiled CSS selector (markkit's matcher, see [`crate::html`] docs).
#[derive(Debug, Clone)]
pub struct CssSelector(Selector);

impl CssSelector {
    /// Compile `css`; unsupported syntax is an [`Error::HtmlParse`].
    pub fn parse(css: &str) -> crate::Result<Self> {
        Selector::parse(css)
            .map(Self)
            .map_err(|e| Error::HtmlParse(format!("invalid selector {css:?}: {}", e.0)))
    }
}

/// One step of [`HtmlPage::events`], in document order.
#[derive(Debug, Clone, Copy)]
pub enum Event<'a> {
    Start(ElementView<'a>),
    Text(TextView<'a>),
    End(ElementView<'a>),
}

/// An element of an [`HtmlPage`].
#[derive(Clone, Copy)]
pub struct ElementView<'a> {
    el: ElementRef<'a>,
    page: &'a HtmlPage,
}

impl std::fmt::Debug for ElementView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{}>", self.name())
    }
}

impl<'a> ElementView<'a> {
    /// Lower-case tag name (SVG names keep their case).
    pub fn name(&self) -> &'a str {
        self.el.value().name()
    }

    /// Decoded value of an attribute.
    pub fn attr(&self, name: &str) -> Option<&'a str> {
        self.el.value().attr(name)
    }

    /// Attributes as `(name, value)`, in source order.
    pub fn attrs(&self) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a> {
        self.el.value().attrs()
    }

    pub fn key(&self) -> NodeKey {
        NodeKey(self.el.id())
    }

    pub fn parent(&self) -> Option<ElementView<'a>> {
        let page = self.page;
        self.el
            .parent()
            .and_then(ElementRef::wrap)
            .map(|el| ElementView { el, page })
    }

    /// Element ancestors, nearest first.
    pub fn ancestors(&self) -> impl Iterator<Item = ElementView<'a>> + use<'a> {
        std::iter::successors(self.parent(), ElementView::parent)
    }

    /// Element ancestors above this one (`<html>` is 0).
    pub fn depth(&self) -> usize {
        self.ancestors().count()
    }

    /// Whether markkit renders nothing of it: hidden by attribute or inline
    /// style (unless `include_hidden_content`), a non-content element
    /// (`script`, `style`, `svg`, `template`, form controls, ...), `head`,
    /// or inside one of those.
    pub fn hidden(&self) -> bool {
        self.page.flags(self.el.id()) & HIDDEN != 0
    }

    /// Whether `selector` matches this element.
    pub fn matches(&self, selector: &CssSelector) -> bool {
        selector.0.matches(&self.el)
    }

    /// Words of rendered (not hidden) text under this element. The counts for
    /// the whole page are built in one pass on first use, then cached.
    pub fn text_len(&self) -> usize {
        self.page.index().words[self.el.id().index()] as usize
    }
}

/// A text run and the element it is in.
#[derive(Clone, Copy)]
pub struct TextView<'a> {
    text: &'a str,
    parent: Option<ElementView<'a>>,
}

impl std::fmt::Debug for TextView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.text)
    }
}

impl<'a> TextView<'a> {
    /// Decoded text, whitespace as in the source.
    pub fn text(&self) -> &'a str {
        self.text
    }

    pub fn parent(&self) -> Option<ElementView<'a>> {
        self.parent
    }
}

/// What a [`HtmlFilter`] does with an element.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Action {
    /// Normal handling.
    Keep,
    /// Drop the element and everything in it.
    Skip,
    /// Ignore the element; render its children in place.
    Unwrap,
    /// Map it like an element rule.
    As(ElementAction),
}

/// Embedder decisions while rendering. Trusted like element rules.
pub trait HtmlFilter {
    fn element(&mut self, el: &ElementView<'_>) -> Action;
}

/// Keeps everything.
impl HtmlFilter for () {
    fn element(&mut self, _: &ElementView<'_>) -> Action {
        Action::Keep
    }
}

impl<F: FnMut(&ElementView<'_>) -> Action> HtmlFilter for F {
    fn element(&mut self, el: &ElementView<'_>) -> Action {
        self(el)
    }
}

/// Per-render options; unset fields use the builder's settings.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct RenderOptions {
    exclude_selectors: Option<Vec<String>>,
}

impl RenderOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the builder's exclude selectors for this render (for example
    /// only `script` and `style`, keeping `nav`/`header`/`footer`/`aside`).
    pub fn exclude_selectors<S: Into<String>>(mut self, sels: impl IntoIterator<Item = S>) -> Self {
        self.exclude_selectors = Some(sels.into_iter().map(Into::into).collect());
        self
    }
}

/// The filter as the parser sees it: memoised per node.
pub(crate) struct FilterHook<'a> {
    page: &'a HtmlPage,
    filter: RefCell<&'a mut dyn HtmlFilter>,
    memo: RefCell<HashMap<NodeId, Action>>,
}

/// Object-safe view of [`FilterHook`] for the parser.
pub(crate) trait Decide {
    fn decide(&self, el: ElementRef<'_>) -> Action;
}

impl Decide for FilterHook<'_> {
    fn decide(&self, el: ElementRef<'_>) -> Action {
        if let Some(a) = self.memo.borrow().get(&el.id()) {
            return a.clone();
        }
        let Some(el) = self.page.dom.tree.get(el.id()).and_then(ElementRef::wrap) else {
            return Action::Keep;
        };
        let view = ElementView {
            el,
            page: self.page,
        };
        let a = self.filter.borrow_mut().element(&view);
        self.memo.borrow_mut().insert(el.id(), a.clone());
        a
    }
}

impl HtmlPage {
    pub(crate) fn parse(config: &MarkkitBuilder, html: &str) -> crate::Result<Self> {
        config.limits.check_input(html.len())?;
        let budget = Budget::new(&config.limits);
        let parser = HtmlParser::with_budget(config, &budget);
        let (dom, info) = parser.parse_for_page(html)?;
        Ok(Self {
            dom,
            info,
            config: config.clone(),
            index: OnceLock::new(),
        })
    }

    /// Page title (`og:title`, JSON-LD, `<title>`, ...), as `extract_document`.
    pub fn title(&self) -> Option<&str> {
        self.info.title.as_deref()
    }

    /// Page metadata (`<meta>`, Open Graph, JSON-LD), as `extract_document`.
    pub fn metadata(&self) -> &Metadata {
        &self.info.metadata
    }

    /// The `<body>` element.
    pub fn body(&self) -> NodeKey {
        let root = self.dom.root_element();
        let body = root
            .children()
            .filter_map(ElementRef::wrap)
            .find(|e| e.value().name() == "body")
            .unwrap_or(root);
        NodeKey(body.id())
    }

    pub fn element(&self, key: NodeKey) -> Option<ElementView<'_>> {
        let el = self.dom.tree.get(key.0).and_then(ElementRef::wrap)?;
        Some(ElementView { el, page: self })
    }

    /// Every element and text run from `<html>` down, `<head>` included, in
    /// document order. Comments, doctypes and template contents are left out.
    pub fn events(&self) -> impl Iterator<Item = Event<'_>> + '_ {
        let mut skip = 0usize;
        self.dom.tree.root().traverse().filter_map(move |edge| {
            let (node, open) = match edge {
                Edge::Open(n) => (n, true),
                Edge::Close(n) => (n, false),
            };
            if matches!(node.value(), HtmlNode::Fragment) {
                if open {
                    skip += 1;
                } else {
                    skip -= 1;
                }
                return None;
            }
            if skip > 0 {
                return None;
            }
            match node.value() {
                HtmlNode::Element(_) => {
                    let el = ElementView {
                        el: ElementRef::wrap(node)?,
                        page: self,
                    };
                    Some(if open {
                        Event::Start(el)
                    } else {
                        Event::End(el)
                    })
                }
                HtmlNode::Text(t) if open => Some(Event::Text(TextView {
                    text: t,
                    parent: node
                        .parent()
                        .and_then(ElementRef::wrap)
                        .map(|el| ElementView { el, page: self }),
                })),
                _ => None,
            }
        })
    }

    /// Markdown of `node` (`None`: the body), with `filter` deciding per element.
    pub fn markdown(
        &self,
        node: Option<NodeKey>,
        opts: &RenderOptions,
        filter: &mut dyn HtmlFilter,
    ) -> crate::Result<String> {
        let (doc, budget) = self.convert(node, opts, filter)?;
        crate::render::MarkdownRenderer::new().render_bounded(
            &doc,
            self.config.limits.max_output_size,
            &budget,
        )
    }

    /// Plain text of `node`: blocks separated by a blank line.
    pub fn text(
        &self,
        node: Option<NodeKey>,
        opts: &RenderOptions,
        filter: &mut dyn HtmlFilter,
    ) -> crate::Result<String> {
        let (doc, _) = self.convert(node, opts, filter)?;
        let mut out = String::new();
        for block in &doc.nodes {
            let start = out.len();
            if start > 0 {
                out.push_str("\n\n");
            }
            let at = out.len();
            crate::chunk::plain_text(std::slice::from_ref(block), &mut out);
            if out[at..].trim().is_empty() {
                out.truncate(start);
            }
            self.check_output(out.len())?;
        }
        Ok(out)
    }

    /// Sanitized HTML of `node` (see the module notes).
    pub fn html(
        &self,
        node: Option<NodeKey>,
        opts: &RenderOptions,
        filter: &mut dyn HtmlFilter,
    ) -> crate::Result<String> {
        let budget = Budget::new(&self.config.limits);
        let config = self.render_config(opts);
        let exclude: Vec<Selector> = config
            .exclude_selectors
            .iter()
            .filter_map(|s| Selector::parse(s).ok())
            .collect();
        let root = self.root(node)?;
        let hook = self.hook(filter);
        let mut out = String::new();
        let mut stack: Vec<(NodeRef<'_>, bool)> = vec![(*root, true)];
        // Iterative pre-order with explicit close markers.
        while let Some((n, open)) = stack.pop() {
            if !open {
                if let Some(e) = n.value().as_element() {
                    out.push_str("</");
                    out.push_str(e.name());
                    out.push('>');
                }
                continue;
            }
            match n.value() {
                HtmlNode::Text(t) => escape_text(t, &mut out),
                HtmlNode::Element(e) => {
                    let el = ElementRef::wrap(n).expect("element");
                    if n != *root
                        && (self.flags(n.id()) & SELF_HIDDEN != 0
                            || exclude.iter().any(|s| s.matches(&el)))
                    {
                        continue;
                    }
                    let action = if n != *root {
                        hook.decide(el)
                    } else {
                        Action::Keep
                    };
                    match action {
                        Action::Skip => continue,
                        Action::Unwrap => {}
                        // A malformed tag name (`<a"b>`, `<x<y>`) is not
                        // re-serialized: its children are kept.
                        _ if !safe_name(e.name()) => {}
                        _ => {
                            out.push('<');
                            out.push_str(e.name());
                            for (k, v) in e.attrs() {
                                if safe_attr(k, v) {
                                    out.push(' ');
                                    out.push_str(k);
                                    out.push_str("=\"");
                                    escape_attr(v, &mut out);
                                    out.push('"');
                                }
                            }
                            out.push('>');
                            if super::nesting::one_of(e.name().as_bytes(), super::nesting::VOID) {
                                continue;
                            }
                            stack.push((n, false));
                        }
                    }
                    let mut kids: Vec<_> = n.children().collect();
                    kids.reverse();
                    stack.extend(kids.into_iter().map(|c| (c, true)));
                }
                _ => {}
            }
            self.check_output(out.len())?;
            budget.check_time()?;
        }
        Ok(out)
    }

    fn check_output(&self, len: usize) -> crate::Result<()> {
        if len > self.config.limits.max_output_size {
            return Err(Error::ResourceLimit(LimitExceeded::new(
                LimitKind::MaxOutputSize,
                format!(
                    "output exceeds max_output_size ({} bytes)",
                    self.config.limits.max_output_size
                ),
            )));
        }
        Ok(())
    }

    fn render_config(&self, opts: &RenderOptions) -> MarkkitBuilder {
        let mut config = self.config.clone();
        if let Some(ex) = &opts.exclude_selectors {
            config.exclude_selectors = ex.clone();
        }
        config
    }

    fn root(&self, node: Option<NodeKey>) -> crate::Result<ElementRef<'_>> {
        let key = node.unwrap_or_else(|| self.body());
        self.dom
            .tree
            .get(key.0)
            .and_then(ElementRef::wrap)
            .ok_or_else(|| Error::HtmlParse("node is not an element of this page".into()))
    }

    fn hook<'s>(&'s self, filter: &'s mut dyn HtmlFilter) -> FilterHook<'s> {
        FilterHook {
            page: self,
            filter: RefCell::new(filter),
            memo: RefCell::new(HashMap::new()),
        }
    }

    fn convert(
        &self,
        node: Option<NodeKey>,
        opts: &RenderOptions,
        filter: &mut dyn HtmlFilter,
    ) -> crate::Result<(crate::ir::Document, Budget)> {
        let budget = Budget::new(&self.config.limits);
        let config = self.render_config(opts);
        let root = self.root(node)?;
        let hook = self.hook(filter);
        let parser = HtmlParser::with_budget(&config, &budget);
        let mut doc = parser.convert_from(&self.dom, root.id(), &hook)?;
        config.transforms.apply(&mut doc)?;
        Ok((doc, budget))
    }

    /// Hidden on its own (not counting ancestors).
    fn self_hidden(&self, el: ElementRef<'_>) -> bool {
        let e = el.value();
        e.is_non_content()
            || e.name.local == local_name!("head")
            || (!self.config.include_hidden_content && e.hidden_by_attrs())
    }

    fn flags(&self, id: NodeId) -> u8 {
        self.index().flags[id.index()]
    }

    fn index(&self) -> &Index {
        self.index.get_or_init(|| {
            let tree = &self.dom.tree;
            let mut words = vec![0u32; tree.len()];
            let mut flags = vec![0u8; tree.len()];
            // One traversal, linear in the page: each element's own hidden
            // check runs once; words are summed on close edges.
            let mut hidden = 0usize;
            for edge in tree.root().traverse() {
                match edge {
                    Edge::Open(n) => {
                        let i = n.id().index();
                        let own = matches!(n.value(), HtmlNode::Fragment)
                            || ElementRef::wrap(n).is_some_and(|e| self.self_hidden(e));
                        if own {
                            flags[i] |= SELF_HIDDEN;
                        }
                        if hidden > 0 {
                            hidden += 1;
                            flags[i] |= HIDDEN;
                        } else if own {
                            hidden = 1;
                            flags[i] |= HIDDEN;
                        } else if let HtmlNode::Text(t) = n.value() {
                            words[i] = count_words(t);
                        }
                    }
                    Edge::Close(n) => {
                        if hidden > 0 {
                            hidden -= 1;
                            continue;
                        }
                        if let Some(p) = n.parent() {
                            let w = words[n.id().index()];
                            let pw = &mut words[p.id().index()];
                            *pw = pw.saturating_add(w);
                        }
                    }
                }
            }
            Index { words, flags }
        })
    }
}

/// `s.split_whitespace().count()` without decoding every char: the word
/// index counts every visible text run of the page. Only lead bytes `C2`,
/// `E1`, `E2`, `E3` can start a non-ASCII White_Space char; any other byte
/// >= 0x80 (lead or continuation) is part of a non-space char.
fn count_words(s: &str) -> u32 {
    // ASCII White_Space: \t \n \x0b \x0c \r and space.
    const SPACE: u64 = (1 << b' ') | (0b11111 << b'\t');
    let bytes = s.as_bytes();
    let mut count = 0u32;
    let mut prev_space = true;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let space = if b < 0x80 {
            i += 1;
            b < 64 && (SPACE >> b) & 1 == 1
        } else if matches!(b, 0xC2 | 0xE1 | 0xE2 | 0xE3) {
            let c = s[i..].chars().next().expect("lead byte starts a char");
            i += c.len_utf8();
            c.is_whitespace()
        } else {
            i += 1;
            false
        };
        if prev_space && !space {
            count = count.saturating_add(1);
        }
        prev_space = space;
    }
    count
}

fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            c => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

/// Attribute kept by [`HtmlPage::html`]: valid name, no event handler, no
/// script-capable URL.
/// Names re-serialized by `html()`: ASCII alphanumerics and `-_:.`.
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
}

fn safe_attr(name: &str, value: &str) -> bool {
    if !safe_name(name) || name.len() > 2 && name[..2].eq_ignore_ascii_case("on") {
        return false;
    }
    let scheme: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase();
    !(scheme.starts_with("javascript:")
        || scheme.starts_with("vbscript:")
        || scheme.starts_with("data:"))
}

#[cfg(test)]
mod tests {
    use super::count_words;

    #[test]
    fn count_words_matches_split_whitespace() {
        for s in [
            "",
            " ",
            "a",
            " a  b\tc\nd ",
            "\x0bx\x0cy\rz",
            "x\u{a0}y\u{2003}z\u{3000}",
            "\u{1c}\u{85}word\u{200b}joined",
            "héllo wörld 日本語 テキスト",
            "\u{feff}bom",
        ] {
            assert_eq!(
                count_words(s) as usize,
                s.split_whitespace().count(),
                "{s:?}"
            );
        }
    }
}
