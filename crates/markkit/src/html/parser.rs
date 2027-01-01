//! HTML → IR parser over the html5ever-built arena DOM (`dom.rs`).
//!
//! Decisions:
//! - Footnotes follow the markup GitHub (`data-footnote-ref`,
//!   `section[data-footnotes]`) and Pandoc (`role="doc-noteref"`,
//!   `.footnote-ref`, `role="doc-endnotes"`, `.footnotes`) emit. References
//!   record `target id -> label`; definitions look their `<li id>` up there
//!   and fall back to their 1-based position. Back-links are dropped.
//! - Table `colspan`/`rowspan` are clamped to the HTML limits (1000 / 65534;
//!   `rowspan=0` means "to the end", stored as 65534); the renderer lays them
//!   out under a grid budget.
//! - Provenance (`track_sources`): blocks get the absolute XPath of the
//!   element they came from. Sibling indexes are computed once per parent and
//!   cached, so cost is O(depth) per block, not O(siblings).
//! - Math: MathML `<math>` (also inside KaTeX `.katex` / `.katex-display`
//!   and MathJax `<mjx-container>`) maps to `Math` / `MathBlock` using the
//!   `application/x-tex` annotation; without one, the text content is kept as
//!   plain text. KaTeX's visual HTML duplicate is dropped.
//! - Element rules (`MarkkitBuilder::html_rule`, see `crate::rules`) are
//!   compiled once per parser and tried before the built-in mapping in both
//!   block and inline context; invalid selectors fail the parse.
//! - `<figure>` becomes `Figure` only when it has a non-empty `<figcaption>`;
//!   otherwise it stays a transparent container as before.
//! - No JavaScript runs, so html5ever parses with scripting disabled and the page
//!   is what a no-JS reader gets. `<noscript>` is markup then: one holding at
//!   least [`NOSCRIPT_MIN_WORDS`] words whose opening is not already in the page is
//!   content (Discourse serves whole threads there); a smaller one (tracking pixel,
//!   "enable JavaScript") or a repeat of the rendered page (Next.js) is dropped.
//! - Wrappers real pages put around whole articles are transparent in block
//!   context: `form` (ASP.NET wraps the body), `span` (HubSpot), sectioning
//!   elements and custom elements (`<app-root>`). Their form controls still go.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use html5ever::local_name;

use super::dom::{Edge, ElementRef, Html, Node as HtmlNode, NodeId, NodeRef};
use super::select::Selector;

use crate::config::{HtmlRenderer, MarkkitBuilder};
use crate::error::Error;
use crate::ir::{Alignment, DefinitionItem, Document, ListItem, Node, Source, TableCell};
use crate::limits::Budget;
use crate::rules::ElementAction;

use super::urls::Url;

use super::metadata::PageInfo;
use super::nesting::{self, NON_CONTENT};
use super::stream;
use super::{readability, urls};

/// Extra levels kept above `max_nesting_depth` before raw tags are dropped:
/// the walker flattens there anyway, the slack covers `html`/`body` and
/// implied elements the pre-scan does not count.
const NESTING_SLACK: usize = 8;

/// Hidden-content policy (threat model T9): an element a reader never sees is
/// skipped unless `include_hidden_content(true)`. Only signals on the element
/// itself count (`hidden`, `aria-hidden="true"`, inline `style`); stylesheet and
/// class-based hiding (`.sr-only`, off-screen positioning) is not detected.
fn is_hidden(el: super::dom::Element<'_>) -> bool {
    el.hidden_by_attrs()
}

/// [`is_hidden`] over any attribute lookup (also used by the nesting pre-scan,
/// which sees raw tags).
pub(crate) fn hidden_by<'v>(attr: impl Fn(&str) -> Option<&'v str>) -> bool {
    if attr("hidden").is_some_and(|v| !v.eq_ignore_ascii_case("until-found")) {
        return true;
    }
    if attr("aria-hidden").is_some_and(|v| v.trim().eq_ignore_ascii_case("true")) {
        return true;
    }
    let Some(style) = attr("style") else {
        return false;
    };
    style.split(';').any(|decl| {
        let Some((prop, value)) = decl.split_once(':') else {
            return false;
        };
        // No allocation: this runs for every styled element of a page.
        let prop = prop.trim();
        let mut value = value.trim();
        // Same as `trim_end_matches("!important")` on the lowercased value.
        while let Some(head) = value.len().checked_sub(10).and_then(|at| {
            value
                .get(at..)
                .filter(|t| t.eq_ignore_ascii_case("!important"))
                .map(|_| &value[..at])
        }) {
            value = head;
        }
        let value = value.trim();
        if prop.eq_ignore_ascii_case("display") {
            value.eq_ignore_ascii_case("none")
        } else if prop.eq_ignore_ascii_case("visibility") {
            value.eq_ignore_ascii_case("hidden") || value.eq_ignore_ascii_case("collapse")
        } else if prop.eq_ignore_ascii_case("opacity") || prop.eq_ignore_ascii_case("font-size") {
            let num = value.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
            num.parse::<f64>().is_ok_and(|n| n == 0.0)
        } else {
            false
        }
    })
}

/// Outcome of a matching element rule.
enum RuleHit {
    Skip,
    Unwrap,
    Node(Option<Node>),
}

/// HTML-spec clamps for table spans.
/// Most nodes a DOM arena is pre-sized for; larger documents grow it as before.
const MAX_NODE_ESTIMATE: usize = 1 << 18;

/// Rough DOM node count: start tags (elements) plus text runs (a `>` not
/// directly followed by `<`). Only a capacity hint, so it is clamped: at most one
/// node per 4 input bytes (`<b>b</b>` is 4 bytes per node; pages run 15+) and
/// `MAX_NODE_ESTIMATE` (32 MiB of arena), so hostile `<a<a<a…` cannot reserve
/// much. Pages past the clamp grow the arena as html5ever always did.
fn node_estimate(html: &str) -> usize {
    let (mut tags, mut texts) = (0usize, 0usize);
    for w in html.as_bytes().windows(2) {
        match w {
            [b'<', c] if c.is_ascii_alphabetic() => tags += 1,
            [b'>', c] if *c != b'<' => texts += 1,
            _ => {}
        }
    }
    (tags + texts + 8)
        .min(html.len() / 4)
        .min(MAX_NODE_ESTIMATE)
}

const MAX_COLSPAN: u32 = 1000;
const MAX_ROWSPAN: u32 = 65534;

enum BudgetRef<'a> {
    Owned(Budget),
    Borrowed(&'a Budget),
}

/// Parses HTML into the canonical IR.
///
/// Limits: nesting past `limits.max_nesting_depth` is flattened to text; DOM
/// node count and the deadline are enforced ([`Error::ResourceLimit`]).
pub struct HtmlParser<'a> {
    config: &'a MarkkitBuilder,
    budget: BudgetRef<'a>,
    max_depth: usize,
    /// Footnote target id (without `#`) -> label, filled by references.
    footnote_labels: RefCell<HashMap<String, String>>,
    /// Base for relative URLs (caller base, then the document `<base href>`).
    base: Option<Url>,
    /// Cached 1-based index of an element among same-name element siblings.
    sibling_index: RefCell<super::dom::IdMap<usize>>,
    /// Main-content mode: also drop "unlikely" subtrees (sidebars, share bars, ...).
    drop_unlikely: Cell<bool>,
    /// Compiled element rules, in priority order.
    rules: Vec<(Selector, ElementAction)>,
    /// First invalid rule selector, reported by `parse`.
    rule_error: Option<String>,
    /// Normalized document text outside `<noscript>`, built on first use.
    text_outside_noscript: std::cell::OnceCell<String>,
    /// Embedder filter ([`super::HtmlPage`] renders), tried before rules.
    hook: Option<&'a (dyn super::page::Decide + 'a)>,
}

/// Compile rule selectors; keep the first invalid one for `parse` to report.
fn compile_rules(config: &MarkkitBuilder) -> (Vec<(Selector, ElementAction)>, Option<String>) {
    let mut rules = Vec::with_capacity(config.html_rules.len());
    let mut rule_error = None;
    for r in &config.html_rules {
        match Selector::parse(&r.selector) {
            Ok(sel) => rules.push((sel, r.action.clone())),
            Err(e) => {
                rule_error
                    .get_or_insert_with(|| format!("invalid rule selector {:?}: {e}", r.selector));
            }
        }
    }
    (rules, rule_error)
}

impl<'a> HtmlParser<'a> {
    /// Parser with a fresh per-call budget (deadline starts now).
    pub fn new(config: &'a MarkkitBuilder) -> Self {
        let (rules, rule_error) = compile_rules(config);
        Self {
            config,
            budget: BudgetRef::Owned(Budget::new(&config.limits)),
            max_depth: config.limits.nesting_depth(),
            footnote_labels: RefCell::new(Default::default()),
            base: urls::parse_base(config.base_url.as_deref()),
            sibling_index: RefCell::new(Default::default()),
            drop_unlikely: Cell::new(false),
            rules,
            rule_error,
            text_outside_noscript: std::cell::OnceCell::new(),
            hook: None,
        }
    }

    pub(crate) fn with_budget(config: &'a MarkkitBuilder, budget: &'a Budget) -> Self {
        let (rules, rule_error) = compile_rules(config);
        Self {
            config,
            budget: BudgetRef::Borrowed(budget),
            max_depth: config.limits.nesting_depth(),
            footnote_labels: RefCell::new(Default::default()),
            base: urls::parse_base(config.base_url.as_deref()),
            sibling_index: RefCell::new(Default::default()),
            drop_unlikely: Cell::new(false),
            rules,
            rule_error,
            text_outside_noscript: std::cell::OnceCell::new(),
            hook: None,
        }
    }

    fn budget(&self) -> &Budget {
        match &self.budget {
            BudgetRef::Owned(b) => b,
            BudgetRef::Borrowed(b) => b,
        }
    }

    /// Parse an HTML string into a [`Document`].
    pub fn parse(&self, html: &str) -> Result<Document, Error> {
        self.parse_dom(&self.parse_tree(html)?)
    }

    /// Element tree of `html` per `html_renderer`: the one-pass builder
    /// (`stream.rs`) when allowed and the input fits it, else html5ever.
    /// Both see the same nesting cap, so they build the same tree.
    pub(super) fn parse_tree(&self, html: &str) -> Result<Html, Error> {
        let cap = self.max_depth + NESTING_SLACK;
        match self.config.html_renderer {
            HtmlRenderer::Tree => {}
            HtmlRenderer::Streaming => {
                return stream::build(html, cap, stream::node_estimate(html, MAX_NODE_ESTIMATE))
                    .map_err(|e| {
                        Error::HtmlParse(format!(
                            "streaming HTML renderer does not support {}",
                            e.0
                        ))
                    });
            }
            HtmlRenderer::Auto => {
                if let Ok(dom) =
                    stream::build(html, cap, stream::node_estimate(html, MAX_NODE_ESTIMATE))
                {
                    return Ok(dom);
                }
            }
        }
        let html = nesting::cap_nesting(html, cap, !self.config.include_hidden_content);
        // The node arena starts near its final size: growing it by doubling
        // briefly holds old and new arrays, which set the HTML peak heap.
        Ok(Html::parse_with_capacity(&html, node_estimate(&html)))
    }

    /// Parse an HTML string into a [`Document`] plus page title and metadata.
    pub(crate) fn parse_page(&self, html: &str) -> Result<(Document, PageInfo), Error> {
        let dom = self.parse_tree(html)?;
        let this = self.for_document(&dom);
        Ok((
            this.convert_dom(&dom)?,
            super::metadata::extract(&dom, this.base.as_ref()),
        ))
    }

    /// Tree and page info for [`super::HtmlPage`]: node limit and deadline
    /// checked, rule selectors validated.
    pub(super) fn parse_for_page(&self, html: &str) -> Result<(Html, PageInfo), Error> {
        if let Some(e) = &self.rule_error {
            return Err(Error::HtmlParse(e.clone()));
        }
        let dom = self.parse_tree(html)?;
        self.budget().check_time()?;
        self.budget().add_nodes(dom.tree.len())?;
        let base = urls::document_base(&dom, self.base.clone());
        let info = super::metadata::extract(&dom, base.as_ref());
        Ok((dom, info))
    }

    /// Convert the subtree at `root` with `hook` deciding per element.
    pub(super) fn convert_from(
        &self,
        dom: &Html,
        root: NodeId,
        hook: &dyn super::page::Decide,
    ) -> Result<Document, Error> {
        let mut this = self.for_document(dom);
        this.hook = Some(hook);
        let el = dom
            .tree
            .get(root)
            .and_then(ElementRef::wrap)
            .ok_or_else(|| Error::HtmlParse("not an element".into()))?;
        let exclude: Vec<Selector> = this
            .config
            .exclude_selectors
            .iter()
            .filter_map(|s| Selector::parse(s).ok())
            .collect();
        let mut nodes = Vec::new();
        let name = el.value().name();
        if name == "body" || name == "html" || is_transparent_container(name) {
            this.convert_children(el, &exclude, &mut nodes, 0);
        } else if let Some(mut node) = this.convert_element(el, &exclude, 1) {
            this.mark_source(&mut node, el);
            nodes.push(node);
        }
        this.budget().check_time()?;
        Ok(Document::new(normalize_blocks(nodes)))
    }

    fn parse_dom(&self, dom: &Html) -> Result<Document, Error> {
        if let Some(e) = &self.rule_error {
            return Err(Error::HtmlParse(e.clone()));
        }
        self.for_document(dom).convert_dom(dom)
    }

    /// Parser whose base includes the document's `<base href>`; shares this
    /// parser's budget.
    fn for_document(&self, dom: &Html) -> HtmlParser<'_> {
        HtmlParser {
            config: self.config,
            budget: BudgetRef::Borrowed(self.budget()),
            max_depth: self.max_depth,
            footnote_labels: RefCell::new(Default::default()),
            sibling_index: RefCell::new(Default::default()),
            base: urls::document_base(dom, self.base.clone()),
            drop_unlikely: Cell::new(false),
            rules: self.rules.clone(),
            rule_error: None,
            text_outside_noscript: std::cell::OnceCell::new(),
            hook: self.hook,
        }
    }

    fn convert_dom(&self, dom: &Html) -> Result<Document, Error> {
        // html5ever is not interruptible: check right after it finishes.
        self.budget().check_time()?;
        self.budget().add_nodes(dom.tree.len())?;
        let root = dom.root_element();

        let exclude_selectors: Vec<Selector> = self
            .config
            .exclude_selectors
            .iter()
            .filter_map(|s| Selector::parse(s).ok())
            .collect();

        let mut nodes = Vec::new();
        if !self.config.include_selectors.is_empty() {
            let sels: Vec<Selector> = self
                .config
                .include_selectors
                .iter()
                .filter_map(|s| Selector::parse(s).ok())
                .collect();
            for content_root in sels.iter().flat_map(|sel| dom.select(sel)) {
                self.convert_children(content_root, &exclude_selectors, &mut nodes, 0);
            }
            return Ok(Document::new(normalize_blocks(nodes)));
        }
        // The walk stops early once the deadline passes; report it here.
        self.budget().check_time()?;

        let body_sel = Selector::parse("body").unwrap();
        let body = dom.select(&body_sel).next().unwrap_or(root);

        if self.config.main_content
            && let Some(roots) = readability::main_content(body, &exclude_selectors)
        {
            self.drop_unlikely.set(true);
            for r in roots {
                if r.whole && !is_transparent_container(r.el.value().name()) {
                    if let Some(mut node) = self.convert_element(r.el, &exclude_selectors, 1) {
                        self.mark_source(&mut node, r.el);
                        nodes.push(node);
                    }
                } else {
                    self.convert_children(r.el, &exclude_selectors, &mut nodes, 0);
                }
            }
            return Ok(Document::new(normalize_blocks(nodes)));
        }

        self.convert_children(body, &exclude_selectors, &mut nodes, 0);
        Ok(Document::new(normalize_blocks(nodes)))
    }

    /// Attach the element's XPath to a block that has no source yet.
    fn mark_source(&self, node: &mut Node, el: ElementRef<'_>) {
        if self.config.track_sources && node.is_block() && node.source().is_none() {
            node.set_source(Source::path(self.xpath(*el)));
        }
    }

    /// Absolute XPath (`/html[1]/body[1]/p[3]`) of an element.
    fn xpath(&self, node: NodeRef<'_>) -> String {
        let mut segs: Vec<String> = Vec::new();
        let mut cur = Some(node);
        while let Some(n) = cur {
            if let Some(e) = n.value().as_element() {
                segs.push(format!("{}[{}]", e.name(), self.index_among_siblings(n)));
            }
            cur = n.parent();
        }
        let mut out = String::new();
        for s in segs.iter().rev() {
            out.push('/');
            out.push_str(s);
        }
        out
    }

    fn index_among_siblings(&self, node: NodeRef<'_>) -> usize {
        if let Some(&i) = self.sibling_index.borrow().get(&node.id()) {
            return i;
        }
        let Some(parent) = node.parent() else {
            return 1;
        };
        // Index every element child of this parent in one pass.
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let mut cache = self.sibling_index.borrow_mut();
        for child in parent.children() {
            if let Some(e) = child.value().as_element() {
                let n = counts.entry(e.name()).or_insert(0);
                *n += 1;
                cache.insert(child.id(), *n);
            }
        }
        cache.get(&node.id()).copied().unwrap_or(1)
    }

    /// A `<noscript>` is content when it holds a real page (Discourse) and that page
    /// is not already in the document: Next.js-style sites repeat the rendered
    /// article inside `<noscript>`, which would print it twice.
    fn noscript_is_content(&self, el: ElementRef<'_>) -> bool {
        let text = normalized_words(&flat_text(el, !self.config.include_hidden_content));
        if text.split(' ').nth(NOSCRIPT_MIN_WORDS - 1).is_none() {
            return false;
        }
        let probe: String = text.split(' ').take(12).collect::<Vec<_>>().join(" ");
        let outside = self
            .text_outside_noscript
            .get_or_init(|| normalized_words(&text_outside_noscript(el.tree().root())));
        !outside.contains(&probe)
    }

    fn is_excluded(&self, el: &ElementRef<'_>, exclude: &[Selector]) -> bool {
        exclude.iter().any(|sel| sel.matches(el))
            || (self.drop_unlikely.get() && readability::is_unlikely(*el))
            || (!self.config.include_hidden_content && is_hidden(el.value()))
    }

    fn convert_children(
        &self,
        parent: ElementRef<'_>,
        exclude: &[Selector],
        out: &mut Vec<Node>,
        depth: usize,
    ) {
        self.convert_into(parent, exclude, out, depth, 0);
    }

    /// [`Self::convert_children`] appending to `out`, whose nodes before
    /// `base` belong to an enclosing run: a whitespace-only text child becomes
    /// a separator only after a node of this run.
    fn convert_into(
        &self,
        parent: ElementRef<'_>,
        exclude: &[Selector],
        out: &mut Vec<Node>,
        depth: usize,
        base: usize,
    ) {
        if self.budget().expired() {
            return;
        }
        if depth >= self.max_depth {
            // At max depth, just extract text
            let text = flat_text(parent, !self.config.include_hidden_content);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.push(Node::Text(trimmed.to_string()));
            }
            return;
        }

        for child in parent.children() {
            match child.value() {
                HtmlNode::Text(text) => {
                    let t: &str = text;
                    let collapsed = collapse_whitespace(t);
                    if !collapsed.is_empty() {
                        out.push(Node::Text(collapsed));
                    } else if t.contains(char::is_whitespace) && out.len() > base {
                        out.push(Node::Text(" ".into()));
                    }
                }
                HtmlNode::Element(_) => {
                    if let Some(el) = ElementRef::wrap(child) {
                        if self.is_excluded(&el, exclude) {
                            continue;
                        }
                        match self.apply_rule(el, exclude, depth + 1) {
                            Some(RuleHit::Skip) => continue,
                            Some(RuleHit::Unwrap) => {
                                self.convert_into(el, exclude, out, depth + 1, base);
                                continue;
                            }
                            Some(RuleHit::Node(node)) => {
                                if let Some(mut node) = node {
                                    self.mark_source(&mut node, el);
                                    out.push(node);
                                }
                                continue;
                            }
                            None => {}
                        }
                        let name = el.value().name();
                        // Captions are consumed by the enclosing figure
                        if name == "figcaption" && parent.value().name() == "figure" {
                            continue;
                        }
                        if is_footnote_section(&el) {
                            self.convert_footnotes(el, exclude, out, depth + 1);
                            continue;
                        }
                        if name == "figure"
                            && let Some(mut fig) = self.convert_figure(el, exclude, depth + 1)
                        {
                            self.mark_source(&mut fig, el);
                            out.push(fig);
                            continue;
                        }
                        if let Some(mut m) = self.math_wrapper(el) {
                            self.mark_source(&mut m, el);
                            out.push(m);
                            continue;
                        }
                        if name == "noscript" {
                            if self.noscript_is_content(el) {
                                self.convert_into(el, exclude, out, depth + 1, base);
                            }
                            continue;
                        }
                        // Transparent containers: recurse directly into their children
                        if is_transparent_container(name) {
                            if is_inline_wrapper(name) {
                                self.convert_into(el, exclude, out, depth + 1, base);
                            } else {
                                // A block wrapper ends the inline run before it and
                                // starts its own: `<div>a</div><div>b</div>` is two
                                // paragraphs, not "ab".
                                let start = out.len();
                                self.convert_into(el, exclude, out, depth + 1, start);
                                normalize_tail_always(out, start);
                            }
                        } else if let Some(mut node) = self.convert_element(el, exclude, depth + 1)
                        {
                            self.mark_source(&mut node, el);
                            out.push(node);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn convert_element(
        &self,
        el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
    ) -> Option<Node> {
        if self.budget().expired() {
            return None;
        }
        if depth >= self.max_depth {
            let text = flat_text(el, !self.config.include_hidden_content);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            return Some(Node::Text(trimmed.to_string()));
        }

        match self.apply_rule(el, exclude, depth) {
            Some(RuleHit::Skip) => return None,
            Some(RuleHit::Unwrap) => return self.convert_container(el, exclude, depth),
            Some(RuleHit::Node(node)) => return node,
            None => {}
        }

        if let Some(m) = self.math_wrapper(el) {
            return Some(m);
        }

        let tag = el.value().name();

        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = tag[1..].parse::<u8>().unwrap_or(1);
                let children = self.collect_inline(el, exclude, depth);
                if children.is_empty() {
                    return None;
                }
                Some(Node::Heading {
                    level,
                    children,
                    source: None,
                })
            }

            "p" => {
                let children = self.collect_inline(el, exclude, depth);
                if children.is_empty() {
                    return None;
                }
                Some(Node::Paragraph {
                    children,
                    source: None,
                })
            }

            "figure" => self
                .convert_figure(el, exclude, depth)
                .or_else(|| self.convert_container(el, exclude, depth)),

            "noscript" if self.noscript_is_content(el) => {
                self.convert_container(el, exclude, depth)
            }
            "noscript" => None,

            name if is_transparent_container(name) => self.convert_container(el, exclude, depth),

            "dl" => self.convert_definition_list(el, exclude, depth),

            "ul" => {
                let items = self.collect_list_items(el, exclude, depth);
                if items.is_empty() {
                    return None;
                }
                Some(Node::List {
                    ordered: false,
                    start: None,
                    items,
                    source: None,
                })
            }

            "ol" => {
                let start = el.value().attr("start").and_then(|s| s.parse::<u64>().ok());
                let items = self.collect_list_items(el, exclude, depth);
                if items.is_empty() {
                    return None;
                }
                Some(Node::List {
                    ordered: true,
                    start,
                    items,
                    source: None,
                })
            }

            "blockquote" => {
                let mut children = Vec::new();
                self.convert_children(el, exclude, &mut children, depth);
                let children = normalize_blocks(children);
                if children.is_empty() {
                    return None;
                }
                Some(Node::BlockQuote {
                    children,
                    source: None,
                })
            }

            "pre" => {
                let code_sel = Selector::parse("code").unwrap();
                if let Some(code_el) = el.select(&code_sel).next() {
                    let language = code_el
                        .value()
                        .attr("class")
                        .and_then(extract_language_from_class);
                    let code = code_el.text().collect::<String>();
                    Some(Node::CodeBlock {
                        language,
                        code,
                        source: None,
                    })
                } else {
                    let code = el.text().collect::<String>();
                    Some(Node::CodeBlock {
                        language: None,
                        code,
                        source: None,
                    })
                }
            }

            "code" => {
                let text = el.text().collect::<String>();
                Some(Node::InlineCode(text))
            }

            "table" => self.convert_table(el, exclude, depth),

            "strong" | "b" => {
                let children = self.collect_inline(el, exclude, depth);
                if children.is_empty() {
                    return None;
                }
                Some(Node::Bold { children })
            }

            "em" | "i" => {
                let children = self.collect_inline(el, exclude, depth);
                if children.is_empty() {
                    return None;
                }
                Some(Node::Italic { children })
            }

            "del" | "s" | "strike" => {
                let children = self.collect_inline(el, exclude, depth);
                if children.is_empty() {
                    return None;
                }
                Some(Node::Strikethrough { children })
            }

            "a" => {
                if is_footnote_backref(&el) {
                    return None;
                }
                if is_footnote_ref(&el)
                    && let Some(node) = self.footnote_reference(el)
                {
                    return Some(node);
                }
                if !self.config.preserve_links {
                    let children = self.collect_inline(el, exclude, depth);
                    return if children.is_empty() {
                        None
                    } else if children.len() == 1 {
                        Some(children.into_iter().next().unwrap())
                    } else {
                        Some(Node::Paragraph {
                            children,
                            source: None,
                        })
                    };
                }
                let url = urls::resolve(self.base.as_ref(), el.value().attr("href").unwrap_or(""));
                let title = el.value().attr("title").map(|s| s.to_string());
                let children = self.collect_inline(el, exclude, depth);
                if children.is_empty() {
                    return None;
                }
                Some(Node::Link {
                    url,
                    title,
                    children,
                })
            }

            "img" => {
                if !self.config.preserve_images {
                    return None;
                }
                let src = urls::resolve(self.base.as_ref(), el.value().attr("src").unwrap_or(""));
                let alt = el.value().attr("alt").unwrap_or("").to_string();
                Some(Node::Image { src, alt })
            }

            "br" => Some(Node::LineBreak),

            "hr" => Some(Node::ThematicBreak),

            // Skip non-content elements
            name if NON_CONTENT.contains(&name) => None,

            // Unknown element: try to extract inline content
            _ => {
                let children = self.collect_inline(el, exclude, depth);
                if children.is_empty() {
                    None
                } else if children.len() == 1 {
                    Some(children.into_iter().next().unwrap())
                } else {
                    Some(Node::Paragraph {
                        children,
                        source: None,
                    })
                }
            }
        }
    }

    /// First matching element rule, applied. `None` when no rule matches (or
    /// at the depth limit, where the built-in flattening takes over).
    fn apply_rule(
        &self,
        el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
    ) -> Option<RuleHit> {
        if depth >= self.max_depth {
            return None;
        }
        let decided;
        let action = match self.hook.map(|h| h.decide(el)) {
            Some(super::page::Action::Skip) => return Some(RuleHit::Skip),
            Some(super::page::Action::Unwrap) => return Some(RuleHit::Unwrap),
            Some(super::page::Action::As(a)) => {
                decided = a;
                &decided
            }
            _ => self
                .rules
                .iter()
                .find(|(sel, _)| sel.matches(&el))
                .map(|(_, a)| a)?,
        };
        let inline = |wrap: fn(Vec<Node>) -> Node| {
            let mut children = self.collect_inline(el, exclude, depth);
            trim_edge_text(&mut children);
            (!children.is_empty()).then(|| wrap(children))
        };
        let text = || {
            collapse_whitespace(&el.text().collect::<String>())
                .trim()
                .to_string()
        };
        Some(match action {
            ElementAction::Skip => RuleHit::Skip,
            ElementAction::Unwrap => RuleHit::Unwrap,
            ElementAction::Heading { level } => {
                let mut children = self.collect_inline(el, exclude, depth);
                trim_edge_text(&mut children);
                RuleHit::Node((!children.is_empty()).then(|| Node::heading(*level, children)))
            }
            ElementAction::Paragraph => RuleHit::Node(inline(Node::paragraph)),
            ElementAction::Bold => RuleHit::Node(inline(|children| Node::Bold { children })),
            ElementAction::Italic => RuleHit::Node(inline(|children| Node::Italic { children })),
            ElementAction::BlockQuote { title } => {
                let mut nodes = Vec::new();
                self.convert_children(el, exclude, &mut nodes, depth);
                let mut children = normalize_blocks(nodes);
                if !children.is_empty() && children.iter().all(Node::is_inline) {
                    trim_edge_text(&mut children);
                    children = vec![Node::paragraph(children)];
                }
                if let Some(t) = title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                    children.insert(
                        0,
                        Node::paragraph(vec![Node::Bold {
                            children: vec![Node::Text(t.to_string())],
                        }]),
                    );
                }
                RuleHit::Node((!children.is_empty()).then_some(Node::BlockQuote {
                    children,
                    source: None,
                }))
            }
            ElementAction::CodeBlock { language } => {
                let code: String = el.text().collect();
                RuleHit::Node((!code.trim().is_empty()).then(|| Node::CodeBlock {
                    language: language.clone(),
                    code,
                    source: None,
                }))
            }
            ElementAction::InlineCode => {
                let t = text();
                RuleHit::Node((!t.is_empty()).then_some(Node::InlineCode(t)))
            }
            ElementAction::Text => {
                let t = text();
                RuleHit::Node((!t.is_empty()).then_some(Node::Text(t)))
            }
        })
    }

    /// MathML or a KaTeX / MathJax wrapper around it.
    fn math_wrapper(&self, el: ElementRef<'_>) -> Option<Node> {
        let v = el.value();
        let (display, math) = match v.name() {
            "math" => (v.attr("display") == Some("block"), el),
            "mjx-container" => (v.attr("display") == Some("true"), find_math(el)?),
            // Runs for most elements: one substring probe before the splits.
            _ if !v
                .attr_local(&local_name!("class"))
                .is_some_and(|c| has_substr(c, "katex")) =>
            {
                return None;
            }
            _ if has_class(&el, "katex-display") => (true, find_math(el)?),
            _ if has_class(&el, "katex") => (false, find_math(el)?),
            _ => return None,
        };
        let display = display || math.value().attr("display") == Some("block");
        let annotation = math.descendants().filter_map(ElementRef::wrap).find(|e| {
            e.value().name() == "annotation"
                && e.value()
                    .attr("encoding")
                    .is_some_and(|enc| enc.eq_ignore_ascii_case("application/x-tex"))
        });
        match annotation {
            Some(a) => {
                let tex = a.text().collect::<String>().trim().to_string();
                if tex.is_empty() {
                    None
                } else if display {
                    Some(Node::MathBlock { tex, source: None })
                } else {
                    Some(Node::Math { tex })
                }
            }
            None => {
                let text = collapse_whitespace(&math.text().collect::<String>());
                let text = text.trim();
                (!text.is_empty()).then(|| Node::Text(text.to_string()))
            }
        }
    }

    /// Generic container (`div`, `span`, ...) in inline/element context.
    fn convert_container(
        &self,
        el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
    ) -> Option<Node> {
        let mut nodes = Vec::new();
        self.convert_children(el, exclude, &mut nodes, depth);
        if nodes.len() == 1 {
            Some(nodes.remove(0))
        } else if nodes.is_empty() {
            None
        } else if nodes.iter().all(Node::is_inline) {
            Some(Node::Paragraph {
                children: nodes,
                source: None,
            })
        } else {
            None
        }
    }

    /// `<figure>` with a non-empty `<figcaption>`; `None` otherwise.
    fn convert_figure(
        &self,
        el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
    ) -> Option<Node> {
        let figcaption = el
            .children()
            .filter_map(ElementRef::wrap)
            .find(|c| c.value().name() == "figcaption" && !self.is_excluded(c, exclude))?;
        let mut caption = self.collect_inline(figcaption, exclude, depth + 1);
        trim_edge_text(&mut caption);
        if caption.is_empty() {
            return None;
        }
        let mut nodes = Vec::new();
        self.convert_children(el, exclude, &mut nodes, depth);
        let mut children = normalize_blocks(nodes);
        if !children.is_empty() && children.iter().all(Node::is_inline) {
            trim_edge_text(&mut children);
            children = vec![Node::Paragraph {
                children,
                source: None,
            }];
        }
        Some(Node::Figure {
            children,
            caption: Some(caption),
            source: None,
        })
    }

    /// `<dl>`: `<dt>` starts a term, each `<dd>` adds a definition. `<div>`
    /// wrappers (allowed by HTML) are walked through.
    fn convert_definition_list(
        &self,
        el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
    ) -> Option<Node> {
        let mut items: Vec<DefinitionItem> = Vec::new();
        self.collect_definitions(el, exclude, depth, &mut items);
        items.retain(|i| !i.term.is_empty() || !i.definitions.is_empty());
        if items.is_empty() {
            return None;
        }
        Some(Node::DefinitionList {
            items,
            source: None,
        })
    }

    fn collect_definitions(
        &self,
        el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
        items: &mut Vec<DefinitionItem>,
    ) {
        if depth >= self.max_depth || self.budget().expired() {
            return;
        }
        for child in el.children().filter_map(ElementRef::wrap) {
            if self.is_excluded(&child, exclude) {
                continue;
            }
            match child.value().name() {
                "dt" => {
                    let mut term = self.collect_inline(child, exclude, depth + 1);
                    trim_edge_text(&mut term);
                    if term.is_empty() {
                        continue;
                    }
                    // Consecutive <dt>s share the following definitions.
                    match items.last_mut() {
                        Some(last) if last.definitions.is_empty() && !last.term.is_empty() => {
                            last.term.push(Node::LineBreak);
                            last.term.extend(term);
                        }
                        _ => items.push(DefinitionItem::new(term, Vec::new())),
                    }
                }
                "dd" => {
                    let mut nodes = Vec::new();
                    self.convert_children(child, exclude, &mut nodes, depth + 1);
                    let mut def = normalize_blocks(nodes);
                    if def.iter().all(Node::is_inline) {
                        trim_edge_text(&mut def);
                    }
                    if def.is_empty() {
                        continue;
                    }
                    match items.last_mut() {
                        Some(last) => last.definitions.push(def),
                        None => items.push(DefinitionItem::new(Vec::new(), vec![def])),
                    }
                }
                "div" => self.collect_definitions(child, exclude, depth + 1, items),
                _ => {}
            }
        }
    }

    /// Footnote section: one `FootnoteDefinition` per `<li>` of its list.
    fn convert_footnotes(
        &self,
        el: ElementRef<'_>,
        exclude: &[Selector],
        out: &mut Vec<Node>,
        depth: usize,
    ) {
        let ol_sel = Selector::parse("ol").unwrap();
        let Some(list) = (if el.value().name() == "ol" {
            Some(el)
        } else {
            el.select(&ol_sel).next()
        }) else {
            return;
        };
        let mut n = 0usize;
        for li in list.children().filter_map(ElementRef::wrap) {
            if li.value().name() != "li" || self.is_excluded(&li, exclude) {
                continue;
            }
            n += 1;
            let label = li
                .value()
                .attr("id")
                .and_then(|id| self.footnote_labels.borrow().get(id).cloned())
                .unwrap_or_else(|| n.to_string());
            let mut nodes = Vec::new();
            self.convert_children(li, exclude, &mut nodes, depth + 1);
            let mut children = normalize_blocks(nodes);
            if children.iter().all(Node::is_inline) {
                trim_edge_text(&mut children);
                if !children.is_empty() {
                    children = vec![Node::Paragraph {
                        children,
                        source: None,
                    }];
                }
            }
            if !children.is_empty() {
                let mut def = Node::FootnoteDefinition {
                    label,
                    children,
                    source: None,
                };
                self.mark_source(&mut def, li);
                out.push(def);
            }
        }
    }

    /// `<a>` that is a footnote reference: record target and build the node.
    fn footnote_reference(&self, el: ElementRef<'_>) -> Option<Node> {
        let target = el.value().attr("href")?.strip_prefix('#')?;
        let text = flat_text(el, !self.config.include_hidden_content);
        let text = text
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim();
        let label = if text.is_empty() { target } else { text }.to_string();
        self.footnote_labels
            .borrow_mut()
            .insert(target.to_string(), label.clone());
        Some(Node::FootnoteReference { label })
    }

    fn collect_inline(&self, el: ElementRef<'_>, exclude: &[Selector], depth: usize) -> Vec<Node> {
        if self.budget().expired() {
            return Vec::new();
        }
        // Each child yields at most one node: size once (most cells and
        // paragraphs hold one or two) instead of the default growth to four.
        let mut nodes = Vec::with_capacity(el.children().count().max(1));
        self.collect_inline_into(el, exclude, depth, &mut nodes);
        nodes
    }

    /// [`Self::collect_inline`] appended to `nodes`; the nodes already there
    /// belong to the caller's run, so separators and the trailing-space trim
    /// only look at what this call adds.
    fn collect_inline_into(
        &self,
        el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
        nodes: &mut Vec<Node>,
    ) {
        if self.budget().expired() {
            return;
        }
        let base = nodes.len();
        if depth >= self.max_depth {
            let text = flat_text(el, !self.config.include_hidden_content);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                nodes.push(Node::Text(trimmed.to_string()));
            }
            return;
        }

        for child in el.children() {
            match child.value() {
                HtmlNode::Text(text) => {
                    let t: &str = text;
                    let collapsed = collapse_whitespace(t);
                    if !collapsed.is_empty() {
                        nodes.push(Node::Text(collapsed));
                    } else if t.contains(char::is_whitespace) && nodes.len() > base {
                        push_separator(nodes, base);
                    }
                }
                HtmlNode::Element(_) => {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        if self.is_excluded(&child_el, exclude) {
                            continue;
                        }
                        match self.apply_rule(child_el, exclude, depth + 1) {
                            Some(RuleHit::Skip) => {}
                            Some(RuleHit::Unwrap) => {
                                self.collect_inline_into(child_el, exclude, depth + 1, nodes);
                            }
                            Some(RuleHit::Node(node)) => nodes.extend(node),
                            None if is_transparent_container(child_el.value().name()) => {
                                // A wrapper inside inline content (a card's `<div>`s
                                // inside its `<a>`) is flattened, never dropped.
                                let block = !is_inline_wrapper(child_el.value().name());
                                if block {
                                    push_separator(nodes, base);
                                }
                                self.collect_inline_into(child_el, exclude, depth + 1, nodes);
                                if block {
                                    push_separator(nodes, base);
                                }
                            }
                            None => {
                                if let Some(node) =
                                    self.convert_element(child_el, exclude, depth + 1)
                                {
                                    let block = node.is_block();
                                    if block {
                                        push_separator(nodes, base);
                                    }
                                    nodes.push(node);
                                    if block {
                                        push_separator(nodes, base);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if nodes.len() > base && matches!(nodes.last(), Some(Node::Text(t)) if t == " ") {
            nodes.pop();
        }
    }

    fn collect_list_items(
        &self,
        list_el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
    ) -> Vec<ListItem> {
        let mut items = Vec::new();
        for child in list_el.children() {
            if let Some(el) = ElementRef::wrap(child)
                && el.value().name() == "li"
                && !self.is_excluded(&el, exclude)
            {
                let mut children = Vec::new();
                self.convert_children(el, exclude, &mut children, depth + 1);
                let mut children = normalize_blocks(children);
                let checked = task_checkbox(el);
                if checked.is_some() {
                    if children.iter().all(Node::is_inline) {
                        trim_edge_text(&mut children);
                    } else if let Some(Node::Paragraph {
                        children: first, ..
                    }) = children.first_mut()
                    {
                        trim_edge_text(first);
                    }
                }
                if !children.is_empty() {
                    items.push(match checked {
                        Some(c) => ListItem::task(children, c),
                        None => ListItem::new(children),
                    });
                }
            }
        }
        items
    }

    fn convert_table(
        &self,
        table_el: ElementRef<'_>,
        exclude: &[Selector],
        depth: usize,
    ) -> Option<Node> {
        let mut headers: Vec<TableCell> = Vec::new();
        let mut alignments: Vec<Alignment> = Vec::new();
        let mut rows: Vec<Vec<TableCell>> = Vec::new();

        // Direct structure only: a descendant query would also pick up the
        // rows of nested tables, duplicating them into every enclosing table
        // (output and work grew 4x per nesting level). THREAT[T2c].
        let (head_row, body_rows) = table_rows(table_el);
        if let Some(tr) = head_row {
            let ths = row_cells(tr, &["th", "td"]);
            alignments = column_alignments(&ths);
            headers = ths
                .into_iter()
                .map(|th| self.table_cell(th, exclude, depth))
                .collect();
        }

        for tr in body_rows {
            if self.is_excluded(&tr, exclude) {
                continue;
            }
            let row = row_cells(tr, &["td", "th"]);
            // A leading all-<th> row is the header.
            if headers.is_empty()
                && rows.is_empty()
                && !row.is_empty()
                && row.iter().all(|c| c.value().name() == "th")
            {
                alignments = column_alignments(&row);
                headers = row
                    .into_iter()
                    .map(|th| self.table_cell(th, exclude, depth))
                    .collect();
                continue;
            }

            let cells: Vec<TableCell> = row
                .into_iter()
                .map(|td| self.table_cell(td, exclude, depth))
                .collect();

            if !cells.is_empty() {
                rows.push(cells);
            }
        }

        if headers.is_empty() && rows.is_empty() {
            return None;
        }
        if alignments.iter().all(|a| *a == Alignment::None) {
            alignments.clear();
        }

        Some(Node::Table {
            alignments,
            headers,
            rows,
            source: None,
        })
    }

    fn table_cell(&self, cell: ElementRef<'_>, exclude: &[Selector], depth: usize) -> TableCell {
        let colspan = span_attr(cell, "colspan").map_or(1, |n| n.clamp(1, MAX_COLSPAN));
        let rowspan = span_attr(cell, "rowspan").map_or(1, |n| {
            if n == 0 {
                MAX_ROWSPAN
            } else {
                n.min(MAX_ROWSPAN)
            }
        });
        // An excluded or hidden cell stays as an empty cell so columns keep
        // their alignment.
        let children = if self.is_excluded(&cell, exclude) {
            Vec::new()
        } else {
            self.collect_inline(cell, exclude, depth + 1)
        };
        TableCell::new(children).with_span(colspan, rowspan)
    }
}

/// Text of a subtree flattened at `max_nesting_depth`, without the content of
/// [`NON_CONTENT`] elements (`el.text()` leaked `<script>`/`<style>` bodies) and,
/// with `skip_hidden`, of hidden elements (T9). Iterative, so depth costs no stack.
fn flat_text(el: ElementRef<'_>, skip_hidden: bool) -> String {
    let mut out = String::new();
    let mut skipping = 0usize;
    for edge in el.traverse() {
        match edge {
            Edge::Open(n) => match n.value() {
                HtmlNode::Element(e)
                    if skipping > 0
                        || NON_CONTENT.contains(&e.name())
                        || (skip_hidden && is_hidden(e)) =>
                {
                    skipping += 1;
                }
                HtmlNode::Text(t) if skipping == 0 => out.push_str(t),
                _ => {}
            },
            Edge::Close(n) => {
                if skipping > 0 && n.value().is_element() {
                    skipping -= 1;
                }
            }
        }
    }
    out
}

/// First row of the first direct `<thead>`, and the body rows: `<tr>`
/// children of the table and of its direct `<tbody>` sections, in order.
fn table_rows<'a>(table: ElementRef<'a>) -> (Option<ElementRef<'a>>, Vec<ElementRef<'a>>) {
    let head = child_elements(table, "thead").find_map(|thead| child_elements(thead, "tr").next());
    let mut body = Vec::new();
    for child in table.children().filter_map(ElementRef::wrap) {
        match child.value().name() {
            "tbody" => body.extend(child_elements(child, "tr")),
            "tr" => body.push(child),
            _ => {}
        }
    }
    (head, body)
}

fn child_elements<'a>(
    el: ElementRef<'a>,
    name: &'static str,
) -> impl Iterator<Item = ElementRef<'a>> {
    el.children()
        .filter_map(ElementRef::wrap)
        .filter(move |c| c.value().name() == name)
}

/// Direct `th`/`td` children of a row (nested tables' cells excluded).
fn row_cells<'a>(tr: ElementRef<'a>, names: &[&str]) -> Vec<ElementRef<'a>> {
    tr.children()
        .filter_map(ElementRef::wrap)
        .filter(|c| names.contains(&c.value().name()))
        .collect()
}

fn span_attr(cell: ElementRef<'_>, name: &str) -> Option<u32> {
    let v = cell.value().attr(name)?.trim();
    // Very long digit strings saturate instead of failing to parse.
    let digits: String = v
        .chars()
        .take_while(char::is_ascii_digit)
        .take(10)
        .collect();
    if digits.is_empty() {
        return None;
    }
    Some(
        digits
            .parse::<u64>()
            .map_or(u32::MAX, |n| n.min(u32::MAX as u64) as u32),
    )
}

/// Per-grid-column alignment from a header row (`align` attr or `text-align` style).
fn column_alignments(cells: &[ElementRef<'_>]) -> Vec<Alignment> {
    let mut out = Vec::new();
    for cell in cells {
        let a = cell_alignment(cell);
        let span = span_attr(*cell, "colspan").map_or(1, |n| n.clamp(1, MAX_COLSPAN));
        for _ in 0..span {
            out.push(a);
        }
    }
    out
}

fn cell_alignment(cell: &ElementRef<'_>) -> Alignment {
    let from = |v: &str| match v.trim().to_ascii_lowercase().as_str() {
        "left" | "start" => Alignment::Left,
        "center" => Alignment::Center,
        "right" | "end" => Alignment::Right,
        _ => Alignment::None,
    };
    if let Some(style) = cell.value().attr("style") {
        for decl in style.split(';') {
            if let Some((k, v)) = decl.split_once(':')
                && k.trim().eq_ignore_ascii_case("text-align")
            {
                return from(v);
            }
        }
    }
    cell.value().attr("align").map_or(Alignment::None, from)
}

/// Task-list checkbox leading a `<li>` (directly or inside its first `<p>`/`<label>`).
fn task_checkbox(li: ElementRef<'_>) -> Option<bool> {
    fn first_checkbox(el: ElementRef<'_>, nested: bool) -> Option<bool> {
        for child in el.children() {
            match child.value() {
                HtmlNode::Text(t) if t.trim().is_empty() => continue,
                HtmlNode::Element(e) => {
                    if e.name() == "input" {
                        return e
                            .attr("type")
                            .filter(|t| t.eq_ignore_ascii_case("checkbox"))
                            .map(|_| e.attr("checked").is_some());
                    }
                    if !nested && matches!(e.name(), "p" | "label") {
                        return first_checkbox(ElementRef::wrap(child)?, true);
                    }
                    return None;
                }
                HtmlNode::Comment => continue,
                _ => return None,
            }
        }
        None
    }
    first_checkbox(li, false)
}

/// First `<math>` element inside a wrapper.
fn find_math(el: ElementRef<'_>) -> Option<ElementRef<'_>> {
    el.descendants()
        .filter_map(ElementRef::wrap)
        .find(|e| e.value().name() == "math")
}

fn has_class(el: &ElementRef<'_>, class: &str) -> bool {
    el.value()
        .attr_local(&local_name!("class"))
        // A token equal to `class` is a substring of the attribute: most
        // class lists fail the plain search without splitting.
        .is_some_and(|c| has_substr(c, class) && c.split_whitespace().any(|x| x == class))
}

/// `hay.contains(needle)` for the short class lists of [`has_class`]:
/// memchr for the first byte, then a prefix compare (no searcher setup).
fn has_substr(hay: &str, needle: &str) -> bool {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    let Some(&first) = n.first() else {
        return true;
    };
    let mut i = 0;
    while let Some(p) = memchr::memchr(first, &h[i..]) {
        if h[i + p..].starts_with(n) {
            return true;
        }
        i += p + 1;
    }
    false
}

fn is_footnote_ref(el: &ElementRef<'_>) -> bool {
    let v = el.value();
    v.attr("data-footnote-ref").is_some()
        || v.attr_local(&local_name!("role")) == Some("doc-noteref")
        || has_class(el, "footnote-ref")
}

fn is_footnote_backref(el: &ElementRef<'_>) -> bool {
    let v = el.value();
    v.attr("data-footnote-backref").is_some()
        || v.attr_local(&local_name!("role")) == Some("doc-backlink")
        || has_class(el, "footnote-back")
        || has_class(el, "footnote-backref")
}

fn is_footnote_section(el: &ElementRef<'_>) -> bool {
    let v = el.value();
    matches!(v.name(), "section" | "div" | "aside" | "ol")
        && (v.attr("data-footnotes").is_some()
            || matches!(v.attr("role"), Some("doc-endnotes" | "doc-footnotes"))
            || has_class(el, "footnotes"))
}

/// Extract language identifier from a class like "language-rust" or "lang-python".
fn extract_language_from_class(class: &str) -> Option<String> {
    for cls in class.split_whitespace() {
        if let Some(lang) = cls.strip_prefix("language-") {
            return Some(lang.to_string());
        }
        if let Some(lang) = cls.strip_prefix("lang-") {
            return Some(lang.to_string());
        }
    }
    None
}

/// Collapse runs of whitespace into single spaces.
/// Preserves a leading/trailing space if the original had one (important for inline context).
fn collapse_whitespace(s: &str) -> String {
    if s.is_ascii() {
        return collapse_ascii_whitespace(s.as_bytes());
    }
    // Whitespace-only text nodes are common between tags: no allocation.
    if s.trim().is_empty() {
        return String::new();
    }
    let mut result = String::with_capacity(s.len());
    if s.starts_with(char::is_whitespace) {
        result.push(' ');
    }
    // Words joined by one space (`split_whitespace` uses the same
    // `char::is_whitespace`).
    for (i, word) in s.split_whitespace().enumerate() {
        if i > 0 {
            result.push(' ');
        }
        result.push_str(word);
    }
    if s.ends_with(char::is_whitespace) {
        result.push(' ');
    }
    result
}

/// [`collapse_whitespace`] for ASCII input, in one pass: ASCII
/// `char::is_whitespace` is TAB, LF, VT, FF, CR and space.
fn collapse_ascii_whitespace(b: &[u8]) -> String {
    let ws = |c: u8| matches!(c, b'\t' | b'\n' | 0x0B | 0x0C | b'\r' | b' ');
    let mut i = 0;
    while i < b.len() && ws(b[i]) {
        i += 1;
    }
    if i == b.len() {
        return String::new();
    }
    let mut out = Vec::with_capacity(b.len() - i + 2);
    if i > 0 {
        out.push(b' ');
    }
    loop {
        let start = i;
        while i < b.len() && !ws(b[i]) {
            i += 1;
        }
        out.extend_from_slice(&b[start..i]);
        if i == b.len() {
            break;
        }
        while i < b.len() && ws(b[i]) {
            i += 1;
        }
        // One space between words, and one for trailing whitespace.
        out.push(b' ');
        if i == b.len() {
            break;
        }
    }
    // Only ASCII bytes of a `str` were copied.
    String::from_utf8(out).unwrap_or_default()
}

/// Normalize a block-context node list.
///
/// Source indentation between block elements arrives as whitespace-only text,
/// which `convert_children` keeps as `Text(" ")` (it matters between inline
/// siblings). Next to a block it is noise that breaks blank-line separation and
/// leaks a leading space into the next line, so: when the list holds any block,
/// drop whitespace-only inline runs and wrap the remaining inline runs in a
/// `Paragraph` (edge whitespace trimmed). Pure-inline lists are returned as is.
fn normalize_blocks(nodes: Vec<Node>) -> Vec<Node> {
    if nodes.iter().all(Node::is_inline) {
        return nodes;
    }
    let mut out = Vec::with_capacity(nodes.len());
    let mut run: Vec<Node> = Vec::new();
    for node in nodes {
        if node.is_inline() {
            run.push(node);
        } else {
            flush_inline_run(&mut run, &mut out);
            out.push(node);
        }
    }
    flush_inline_run(&mut run, &mut out);
    out
}

/// [`normalize_blocks`] on `out[start..]`, in place, also when every node is
/// inline: the run becomes its own paragraph instead of joining the caller's
/// run.
fn normalize_tail_always(out: &mut Vec<Node>, start: usize) {
    if start == out.len() {
        return;
    }
    let tail = out.split_off(start);
    if tail.iter().all(Node::is_inline) {
        let mut run = tail;
        flush_inline_run(&mut run, out);
        return;
    }
    let mut run: Vec<Node> = Vec::new();
    for node in tail {
        if node.is_inline() {
            run.push(node);
        } else {
            flush_inline_run(&mut run, out);
            out.push(node);
        }
    }
    flush_inline_run(&mut run, out);
}

fn flush_inline_run(run: &mut Vec<Node>, out: &mut Vec<Node>) {
    let mut children = std::mem::take(run);
    trim_edge_text(&mut children);
    if !children.is_empty() {
        out.push(Node::Paragraph {
            children,
            source: None,
        });
    }
}

/// Trim whitespace at the outer edges of an inline run, dropping emptied text nodes.
fn trim_edge_text(children: &mut Vec<Node>) {
    // Trim in place: no copy when the edge text has no whitespace to drop.
    let mut empty = 0;
    for child in children.iter_mut() {
        let Node::Text(t) = child else { break };
        let cut = t.len() - t.trim_start().len();
        if cut == t.len() {
            empty += 1;
        } else {
            t.drain(..cut);
            break;
        }
    }
    children.drain(..empty);
    while let Some(Node::Text(t)) = children.last_mut() {
        let keep = t.trim_end().len();
        if keep == 0 {
            children.pop();
        } else {
            t.truncate(keep);
            break;
        }
    }
}

/// Check if a tag is a transparent container (should be unwrapped in block context).
fn is_transparent_container(tag: &str) -> bool {
    matches!(
        tag,
        "div"
            | "section"
            | "article"
            | "main"
            | "figure"
            | "figcaption"
            | "span"
            | "form"
            | "fieldset"
            | "center"
            | "hgroup"
            | "search"
            | "address"
            | "header"
            | "footer"
            | "nav"
            | "aside"
    ) || is_custom_element(tag)
}

/// Space between flattened blocks in inline content, so `<div>a</div><div>b</div>`
/// inside a link reads "a b", not "ab". Never doubled, never leading.
fn push_separator(nodes: &mut Vec<Node>, base: usize) {
    let ends_with_space = match nodes[base..].last() {
        None => true,
        Some(Node::Text(t)) => t.ends_with(char::is_whitespace),
        Some(_) => false,
    };
    if !ends_with_space {
        nodes.push(Node::Text(" ".into()));
    }
}

/// Transparent containers that may sit inside running text (`a <span>b</span> c`).
fn is_inline_wrapper(tag: &str) -> bool {
    tag == "span" || is_custom_element(tag)
}

/// Custom element names (web components, `<app-root>`) always contain a hyphen.
fn is_custom_element(tag: &str) -> bool {
    tag.contains('-')
}

/// Words a `<noscript>` needs to count as content (see the module decisions).
const NOSCRIPT_MIN_WORDS: usize = 50;

/// Lowercased words joined by single spaces.
fn normalized_words(text: &str) -> String {
    text.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Text of the whole document except `<noscript>` and non-content elements.
fn text_outside_noscript(root: NodeRef<'_>) -> String {
    let mut out = String::new();
    let mut skipping = 0usize;
    for edge in root.traverse() {
        match edge {
            Edge::Open(n) => match n.value() {
                HtmlNode::Element(e)
                    if skipping > 0
                        || e.name() == "noscript"
                        || NON_CONTENT.contains(&e.name()) =>
                {
                    skipping += 1;
                }
                HtmlNode::Text(t) if skipping == 0 => {
                    out.push_str(t);
                    out.push(' ');
                }
                _ => {}
            },
            Edge::Close(n) => {
                if skipping > 0 && n.value().is_element() {
                    skipping -= 1;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_whitespace_ascii_and_unicode_agree() {
        // The reference: words split on `char::is_whitespace`, one space
        // between them, one space kept at each edge that had any.
        fn reference(s: &str) -> String {
            if s.trim().is_empty() {
                return String::new();
            }
            let words = s.split_whitespace().collect::<Vec<_>>().join(" ");
            let lead = if s.starts_with(char::is_whitespace) {
                " "
            } else {
                ""
            };
            let trail = if s.ends_with(char::is_whitespace) {
                " "
            } else {
                ""
            };
            format!("{lead}{words}{trail}")
        }
        for s in [
            "",
            "   ",
            "a",
            " a ",
            "a  b\t\nc",
            "\x0Ba\x0Bb\x0B",
            "\x0C a \r\n b",
            "a\u{a0}b",
            "\u{2003}x\u{3000}",
            "x\x1Fy",
            "é  ü ",
        ] {
            assert_eq!(collapse_whitespace(s), reference(s), "{s:?}");
        }
    }

    #[test]
    fn trim_edge_text_drops_blank_edges_in_place() {
        let text = |s: &str| Node::Text(s.to_string());
        let mut v = vec![
            text("  "),
            text(" \n"),
            text("  a "),
            text(" b  "),
            text(" "),
        ];
        trim_edge_text(&mut v);
        assert_eq!(v, vec![text("a "), text(" b")]);
        let mut v = vec![text(" \t")];
        trim_edge_text(&mut v);
        assert!(v.is_empty());
        let mut v = vec![text("x"), Node::LineBreak, text("y")];
        trim_edge_text(&mut v);
        assert_eq!(v, vec![text("x"), Node::LineBreak, text("y")]);
    }

    #[test]
    fn node_estimate_tracks_tags_and_text_but_is_clamped() {
        let page = "<p>a <b>b</b> c</p>".repeat(100);
        let real = Html::parse_document(&page).tree.len();
        let est = node_estimate(&page);
        assert!(
            est >= real * 9 / 10 && est <= real * 3 / 2,
            "{est} vs {real}"
        );
        // Hostile: thousands of `<a` make one element; reserve at most len / 4.
        let hostile = "<a".repeat(50_000);
        assert!(node_estimate(&hostile) <= hostile.len() / 4);
        assert_eq!(node_estimate(""), 0);
        assert!(node_estimate(&"<i>x</i>".repeat(1_000_000)) <= MAX_NODE_ESTIMATE);
    }

    #[test]
    fn test_collapse_whitespace() {
        assert_eq!(collapse_whitespace("  hello   world  "), " hello world ");
        assert_eq!(collapse_whitespace("a"), "a");
        assert_eq!(collapse_whitespace("  "), "");
        assert_eq!(collapse_whitespace("a\n  b"), "a b");
        assert_eq!(collapse_whitespace(" bold "), " bold ");
        assert_eq!(collapse_whitespace("no-spaces"), "no-spaces");
    }

    #[test]
    fn test_extract_language_from_class() {
        assert_eq!(
            extract_language_from_class("language-rust"),
            Some("rust".into())
        );
        assert_eq!(
            extract_language_from_class("lang-python"),
            Some("python".into())
        );
        assert_eq!(
            extract_language_from_class("highlight language-js extra"),
            Some("js".into())
        );
        assert_eq!(extract_language_from_class("highlight"), None);
    }
}

#[cfg(test)]
mod hidden_style_tests {
    use super::hidden_by;

    /// The allocating version `hidden_by` replaced; kept as the oracle.
    fn reference(style: &str) -> bool {
        style.split(';').any(|decl| {
            let Some((prop, value)) = decl.split_once(':') else {
                return false;
            };
            let prop = prop.trim().to_ascii_lowercase();
            let value = value.to_ascii_lowercase();
            let value = value.trim().trim_end_matches("!important").trim();
            match prop.as_str() {
                "display" => value == "none",
                "visibility" => value == "hidden" || value == "collapse",
                "opacity" | "font-size" => {
                    let num = value.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
                    num.parse::<f64>().is_ok_and(|n| n == 0.0)
                }
                _ => false,
            }
        })
    }

    #[test]
    fn style_check_matches_reference() {
        let cases = [
            "display:none",
            " DISPLAY : None ",
            "display:none!important",
            "display:none !IMPORTANT",
            "display:none!important!important",
            "display:none!important !important",
            "display: none ;color:red",
            "display:block",
            "visibility:hidden",
            "visibility:Collapse",
            "visibility:visible",
            "opacity:0",
            "opacity:0.0%",
            "opacity:0.5",
            "font-size:0px",
            "font-size:0PX !important",
            "font-size:1em",
            "!important",
            "display:",
            ":none",
            "display:noné",
            "display:é!important",
            "color:red;;display:none",
            "",
            "display:none\u{a0}",
        ];
        for style in cases {
            let got = hidden_by(|a| (a == "style").then_some(style));
            assert_eq!(got, reference(style), "{style:?}");
        }
    }
}
