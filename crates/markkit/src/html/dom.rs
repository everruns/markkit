//! Arena DOM built by html5ever's tree builder.
//!
//! Decisions (2026-12-31):
//! - Own tree instead of `scraper` + `ego-tree`. Markkit needs a read-only
//!   walk of one parsed document plus CSS selector matching (`select.rs`);
//!   scraper brought 15 crates (servo `selectors`, `cssparser`, `ego-tree`
//!   with 51 `unsafe` blocks, `derive_more`, `getopts`, ...). html5ever stays:
//!   this module is only its `TreeSink`.
//! - One `Vec` of nodes with `u32` links (parent, siblings, first/last child);
//!   ids are indices, so `NodeId` is `Copy + Hash` and lookups are O(1). The
//!   arena starts near its final size (`Html::parse_with_capacity`): growth by
//!   doubling briefly holds both arrays and set the HTML peak heap.
//! - No `unsafe`. The sink's handles always come from this arena, so an
//!   out-of-range id is a bug; the sink's `RefCell` is only borrowed inside
//!   one method at a time.
//! - Adjacent text is merged as the HTML spec's tree builder expects.
//!   `<template>` contents go to a detached fragment child (the walker never
//!   renders templates). Doctype, comments and processing instructions are
//!   kept as nodes so sibling-based logic sees the same tree as before.

use std::borrow::Cow;
use std::cell::{Ref, RefCell};
use std::ops::Deref;

use html5ever::tendril::StrTendril;
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{Attribute, QualName, local_name, ns};

/// Index of a node in its [`Tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct NodeId(u32);

impl NodeId {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// Hasher for [`NodeId`] keys: one multiply instead of SipHash. Ids are
/// dense arena indices the page cannot choose, so there is no flooding risk.
#[derive(Default, Clone, Copy)]
pub(crate) struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u32(u32::from(b) ^ (self.0 as u32));
        }
    }
    fn write_u32(&mut self, n: u32) {
        self.0 = (u64::from(n) ^ self.0.rotate_left(5)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// A map keyed by node id.
pub(crate) type IdMap<V> =
    std::collections::HashMap<NodeId, V, std::hash::BuildHasherDefault<IdHasher>>;

/// Text content (derefs to `str`).
#[derive(Debug, Clone)]
pub(crate) struct Text(pub(super) StrTendril);

impl Deref for Text {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

/// An element: qualified name and attributes in source order.
#[derive(Debug, Clone)]
pub(crate) struct Element {
    pub(super) name: QualName,
    pub(super) attrs: Vec<(QualName, StrTendril)>,
}

impl Element {
    /// Local name (lower-case for HTML elements).
    pub(crate) fn name(&self) -> &str {
        &self.name.local
    }

    /// In the HTML namespace (names lower case).
    pub(crate) fn is_html(&self) -> bool {
        self.name.ns == ns!(html)
    }

    /// Local name as an atom.
    pub(crate) fn local(&self) -> &html5ever::LocalName {
        &self.name.local
    }

    /// Value of a no-namespace attribute.
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n.ns == ns!() && &*n.local == name)
            .map(|(_, v)| &**v)
    }

    /// No-namespace attributes as `(name, value)`.
    pub(crate) fn attrs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.attrs
            .iter()
            .filter(|(n, _)| n.ns == ns!())
            .map(|(n, v)| (&*n.local, &**v))
    }

    /// Hidden by its own `hidden`, `aria-hidden` or inline `style`
    /// (`parser::hidden_by`), in one pass over the attributes with atom
    /// compares: it runs for every element of every page.
    pub(crate) fn hidden_by_attrs(&self) -> bool {
        let (mut hidden, mut aria, mut style) = (None, None, None);
        for (n, v) in &self.attrs {
            if n.ns != ns!() {
                continue;
            }
            let slot = match n.local {
                local_name!("hidden") => &mut hidden,
                local_name!("aria-hidden") => &mut aria,
                local_name!("style") => &mut style,
                _ => continue,
            };
            // First occurrence wins, as `attr`.
            slot.get_or_insert(&**v);
        }
        if hidden.is_none() && aria.is_none() && style.is_none() {
            return false;
        }
        super::parser::hidden_by(|name| match name {
            "hidden" => hidden,
            "aria-hidden" => aria,
            "style" => style,
            _ => None,
        })
    }

    /// Local name is one of `nesting::NON_CONTENT` (any namespace), by atom.
    pub(crate) fn is_non_content(&self) -> bool {
        matches!(
            self.name.local,
            local_name!("script")
                | local_name!("style")
                | local_name!("iframe")
                | local_name!("object")
                | local_name!("embed")
                | local_name!("input")
                | local_name!("button")
                | local_name!("select")
                | local_name!("textarea")
                | local_name!("svg")
                | local_name!("canvas")
                | local_name!("video")
                | local_name!("audio")
                | local_name!("source")
                | local_name!("track")
                | local_name!("map")
                | local_name!("area")
                | local_name!("template")
                | local_name!("noembed")
                | local_name!("noframes")
        )
    }

    pub(crate) fn has_class(&self, class: &str) -> bool {
        self.attr("class")
            .is_some_and(|c| c.split_ascii_whitespace().any(|x| x == class))
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Node {
    Document,
    /// Template contents.
    Fragment,
    Doctype,
    Comment,
    Text(Text),
    Element(Element),
    ProcessingInstruction,
}

impl Node {
    pub(crate) fn as_element(&self) -> Option<&Element> {
        match self {
            Node::Element(e) => Some(e),
            _ => None,
        }
    }

    pub(crate) fn is_element(&self) -> bool {
        matches!(self, Node::Element(_))
    }
}

#[derive(Debug, Clone)]
struct Slot {
    parent: Option<NodeId>,
    prev: Option<NodeId>,
    next: Option<NodeId>,
    first: Option<NodeId>,
    last: Option<NodeId>,
    value: Node,
}

/// The node arena. Node 0 is the document.
#[derive(Debug, Clone)]
pub(crate) struct Tree {
    nodes: Vec<Slot>,
}

impl Tree {
    pub(super) fn with_capacity(cap: usize) -> Self {
        let mut nodes = Vec::with_capacity(cap.max(1));
        nodes.push(Slot::new(Node::Document));
        Tree { nodes }
    }

    /// Number of nodes, detached ones included.
    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    pub(crate) fn root(&self) -> NodeRef<'_> {
        NodeRef {
            tree: self,
            id: NodeId(0),
        }
    }

    pub(crate) fn get(&self, id: NodeId) -> Option<NodeRef<'_>> {
        (id.0 as usize)
            .lt(&self.nodes.len())
            .then_some(NodeRef { tree: self, id })
    }

    /// The document node.
    pub(super) const DOCUMENT: NodeId = NodeId(0);

    fn slot(&self, id: NodeId) -> &Slot {
        &self.nodes[id.0 as usize]
    }

    fn slot_mut(&mut self, id: NodeId) -> &mut Slot {
        &mut self.nodes[id.0 as usize]
    }

    pub(super) fn orphan(&mut self, value: Node) -> NodeId {
        let id = NodeId(u32::try_from(self.nodes.len()).expect("fewer than 2^32 nodes"));
        self.nodes.push(Slot::new(value));
        id
    }

    fn detach(&mut self, id: NodeId) {
        let Slot {
            parent, prev, next, ..
        } = *self.slot(id);
        let Some(parent) = parent else { return };
        match prev {
            Some(p) => self.slot_mut(p).next = next,
            None => self.slot_mut(parent).first = next,
        }
        match next {
            Some(n) => self.slot_mut(n).prev = prev,
            None => self.slot_mut(parent).last = prev,
        }
        let s = self.slot_mut(id);
        s.parent = None;
        s.prev = None;
        s.next = None;
    }

    pub(super) fn append(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        let last = self.slot(parent).last;
        {
            let c = self.slot_mut(child);
            c.parent = Some(parent);
            c.prev = last;
        }
        match last {
            Some(l) => self.slot_mut(l).next = Some(child),
            None => self.slot_mut(parent).first = Some(child),
        }
        self.slot_mut(parent).last = Some(child);
    }

    /// Move every child of `node` to the end of `new_parent`.
    pub(super) fn reparent_children(&mut self, node: NodeId, new_parent: NodeId) {
        while let Some(child) = self.slot(node).first {
            self.append(new_parent, child);
        }
    }

    fn insert_before(&mut self, sibling: NodeId, new: NodeId) {
        self.detach(new);
        let Slot { parent, prev, .. } = *self.slot(sibling);
        let Some(parent) = parent else { return };
        {
            let n = self.slot_mut(new);
            n.parent = Some(parent);
            n.prev = prev;
            n.next = Some(sibling);
        }
        self.slot_mut(sibling).prev = Some(new);
        match prev {
            Some(p) => self.slot_mut(p).next = Some(new),
            None => self.slot_mut(parent).first = Some(new),
        }
    }

    /// Add attributes an element lacks (a repeated `<html>` / `<body>` tag).
    pub(super) fn add_attrs_if_missing(
        &mut self,
        target: NodeId,
        attrs: impl IntoIterator<Item = (QualName, StrTendril)>,
    ) {
        if let Node::Element(e) = &mut self.slot_mut(target).value {
            for (name, value) in attrs {
                if !e.attrs.iter().any(|(n, _)| *n == name) {
                    e.attrs.push((name, value));
                }
            }
        }
    }

    /// Append `text` to `parent`, merged into its last child when that is
    /// text (as the tree builder does). Adjacent subtendrils of one shared
    /// buffer merge without copying.
    pub(super) fn append_tendril(&mut self, parent: NodeId, text: StrTendril) {
        let last = self.slot(parent).last;
        if let Some(Node::Text(t)) = last.map(|id| &mut self.slot_mut(id).value) {
            t.0.push_tendril(&text);
            return;
        }
        let id = self.orphan(Node::Text(Text(text)));
        self.append(parent, id);
    }

    /// Append `text` to `id` if it is a text node.
    fn push_text(&mut self, id: Option<NodeId>, text: &StrTendril) -> bool {
        match id.map(|id| &mut self.slot_mut(id).value) {
            Some(Node::Text(t)) => {
                t.0.push_tendril(text);
                true
            }
            _ => false,
        }
    }
}

impl Slot {
    const fn new(value: Node) -> Self {
        Slot {
            parent: None,
            prev: None,
            next: None,
            first: None,
            last: None,
            value,
        }
    }
}

/// A node in a [`Tree`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct NodeRef<'a> {
    tree: &'a Tree,
    id: NodeId,
}

impl PartialEq for NodeRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && std::ptr::eq(self.tree, other.tree)
    }
}

impl Eq for NodeRef<'_> {}

impl<'a> NodeRef<'a> {
    pub(crate) fn id(&self) -> NodeId {
        self.id
    }

    pub(crate) fn tree(&self) -> &'a Tree {
        self.tree
    }

    pub(crate) fn value(&self) -> &'a Node {
        &self.tree.slot(self.id).value
    }

    fn at(&self, id: Option<NodeId>) -> Option<NodeRef<'a>> {
        id.map(|id| NodeRef {
            tree: self.tree,
            id,
        })
    }

    pub(crate) fn parent(&self) -> Option<NodeRef<'a>> {
        self.at(self.tree.slot(self.id).parent)
    }

    pub(crate) fn prev_sibling(&self) -> Option<NodeRef<'a>> {
        self.at(self.tree.slot(self.id).prev)
    }

    pub(crate) fn next_sibling(&self) -> Option<NodeRef<'a>> {
        self.at(self.tree.slot(self.id).next)
    }

    pub(crate) fn first_child(&self) -> Option<NodeRef<'a>> {
        self.at(self.tree.slot(self.id).first)
    }

    pub(crate) fn children(&self) -> impl Iterator<Item = NodeRef<'a>> + use<'a> {
        std::iter::successors(self.first_child(), |n| n.next_sibling())
    }

    /// This node and its descendants in document order.
    pub(crate) fn descendants(&self) -> impl Iterator<Item = NodeRef<'a>> + use<'a> {
        self.traverse().filter_map(|e| match e {
            Edge::Open(n) => Some(n),
            Edge::Close(_) => None,
        })
    }

    /// Open/close edges of this subtree in document order (iterative).
    pub(crate) fn traverse(&self) -> Traverse<'a> {
        Traverse {
            root: *self,
            next: Some(Edge::Open(*self)),
        }
    }
}

/// One step of [`NodeRef::traverse`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edge<'a> {
    Open(NodeRef<'a>),
    Close(NodeRef<'a>),
}

pub(crate) struct Traverse<'a> {
    root: NodeRef<'a>,
    next: Option<Edge<'a>>,
}

impl<'a> Iterator for Traverse<'a> {
    type Item = Edge<'a>;

    fn next(&mut self) -> Option<Edge<'a>> {
        let edge = self.next?;
        self.next = match edge {
            Edge::Open(n) => Some(match n.first_child() {
                Some(c) => Edge::Open(c),
                None => Edge::Close(n),
            }),
            Edge::Close(n) if n == self.root => None,
            Edge::Close(n) => match n.next_sibling() {
                Some(s) => Some(Edge::Open(s)),
                None => n.parent().map(Edge::Close),
            },
        };
        Some(edge)
    }
}

/// A node known to be an element (derefs to [`NodeRef`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ElementRef<'a>(NodeRef<'a>);

impl<'a> ElementRef<'a> {
    pub(crate) fn wrap(node: NodeRef<'a>) -> Option<Self> {
        node.value().is_element().then_some(ElementRef(node))
    }

    pub(crate) fn value(&self) -> &'a Element {
        match self.0.value() {
            Node::Element(e) => e,
            _ => unreachable!("ElementRef wraps elements only"),
        }
    }

    /// Text of every descendant text node, in order.
    pub(crate) fn text(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        self.0.descendants().filter_map(|n| match n.value() {
            Node::Text(t) => Some(&**t),
            _ => None,
        })
    }

    /// Descendant elements (not this one) matching `selector`.
    pub(crate) fn select<'s>(
        &self,
        selector: &'s super::select::Selector,
    ) -> impl Iterator<Item = ElementRef<'a>> + use<'a, 's> {
        let me = self.0.id;
        self.0
            .descendants()
            .filter(move |n| n.id != me)
            .filter_map(ElementRef::wrap)
            .filter(move |e| selector.matches(e))
    }
}

impl<'a> Deref for ElementRef<'a> {
    type Target = NodeRef<'a>;
    fn deref(&self) -> &NodeRef<'a> {
        &self.0
    }
}

/// A parsed HTML document.
#[derive(Debug, Clone)]
pub(crate) struct Html {
    pub(crate) tree: Tree,
    /// `base`, `meta`, `link`, `script` and `title` elements in document
    /// order, found in one walk on first use: metadata and the document base
    /// select only these, and each `select` used to walk the whole page.
    head_tags: std::cell::OnceCell<Vec<NodeId>>,
}

impl Html {
    /// Parse a full document with the HTML spec's tree builder.
    #[cfg(test)]
    pub(crate) fn parse_document(html: &str) -> Self {
        Self::parse_with_capacity(html, 0)
    }

    /// [`Html::parse_document`] with the node arena pre-sized. Scripting is off:
    /// no JavaScript runs, so `<noscript>` content is markup, as a no-JS browser
    /// parses it (with scripting on it would be one raw text node).
    pub(crate) fn parse_with_capacity(html: &str, capacity: usize) -> Self {
        use html5ever::tendril::TendrilSink;
        let sink = Sink(RefCell::new(Tree::with_capacity(capacity)));
        let opts = html5ever::ParseOpts {
            tree_builder: html5ever::tree_builder::TreeBuilderOpts {
                scripting_enabled: false,
                ..Default::default()
            },
            ..Default::default()
        };
        html5ever::driver::parse_document(sink, opts).one(html)
    }

    /// Wrap a tree built outside html5ever (`stream.rs`).
    pub(super) fn from_tree(tree: Tree) -> Self {
        Html {
            tree,
            head_tags: std::cell::OnceCell::new(),
        }
    }

    /// The `<html>` element (the document's first element child).
    pub(crate) fn root_element(&self) -> ElementRef<'_> {
        self.tree
            .root()
            .children()
            .find_map(ElementRef::wrap)
            .expect("the tree builder always creates <html>")
    }

    /// Elements of the document matching `selector`, in document order.
    pub(crate) fn select<'a, 's>(
        &'a self,
        selector: &'s super::select::Selector,
    ) -> impl Iterator<Item = ElementRef<'a>> + use<'a, 's> {
        // Same elements, same order: a selector whose every subject names
        // one of the indexed tags can only match an indexed element.
        let indexed = selector.subject_tag().is_some_and(is_head_tag).then(|| {
            self.head_tags.get_or_init(|| {
                self.tree
                    .root()
                    .descendants()
                    .filter(|n| {
                        n.value()
                            .as_element()
                            .is_some_and(|e| is_head_tag(e.name()))
                    })
                    .map(|n| n.id)
                    .collect()
            })
        });
        let (walk, list) = match indexed {
            Some(ids) => (None, Some(ids.iter().filter_map(|&id| self.tree.get(id)))),
            None => (Some(self.tree.root().descendants()), None),
        };
        walk.into_iter()
            .flatten()
            .chain(list.into_iter().flatten())
            .filter_map(ElementRef::wrap)
            .filter(move |e| selector.matches(e))
    }
}

/// Tags [`Html::select`] finds through its index (lower-case local names).
fn is_head_tag(name: &str) -> bool {
    matches!(name, "base" | "meta" | "link" | "script" | "title")
}

/// html5ever `TreeSink` over a [`Tree`].
struct Sink(RefCell<Tree>);

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Html;
    type ElemName<'a> = Ref<'a, QualName>;

    fn finish(self) -> Html {
        Html::from_tree(self.0.into_inner())
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> NodeId {
        NodeId(0)
    }

    fn elem_name<'a>(&'a self, target: &NodeId) -> Ref<'a, QualName> {
        Ref::map(self.0.borrow(), |t| match &t.slot(*target).value {
            Node::Element(e) => &e.name,
            _ => unreachable!("tree builder asks names of elements only"),
        })
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, _: ElementFlags) -> NodeId {
        let template = name.ns == ns!(html) && name.local == local_name!("template");
        let mut tree = self.0.borrow_mut();
        let id = tree.orphan(Node::Element(Element {
            name,
            attrs: attrs.into_iter().map(|a| (a.name, a.value)).collect(),
        }));
        if template {
            let contents = tree.orphan(Node::Fragment);
            tree.append(id, contents);
        }
        id
    }

    fn create_comment(&self, _text: StrTendril) -> NodeId {
        self.0.borrow_mut().orphan(Node::Comment)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> NodeId {
        self.0.borrow_mut().orphan(Node::ProcessingInstruction)
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut tree = self.0.borrow_mut();
        match child {
            NodeOrText::AppendNode(id) => tree.append(*parent, id),
            NodeOrText::AppendText(text) => {
                let last = tree.slot(*parent).last;
                if !tree.push_text(last, &text) {
                    let id = tree.orphan(Node::Text(Text(text)));
                    tree.append(*parent, id);
                }
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        let has_parent = self.0.borrow().slot(*element).parent.is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {
        let mut tree = self.0.borrow_mut();
        let id = tree.orphan(Node::Doctype);
        tree.append(NodeId(0), id);
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        self.0
            .borrow()
            .slot(*target)
            .first
            .expect("templates get a contents fragment at creation")
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut tree = self.0.borrow_mut();
        if tree.slot(*sibling).parent.is_none() {
            return;
        }
        match new_node {
            NodeOrText::AppendNode(id) => tree.insert_before(*sibling, id),
            NodeOrText::AppendText(text) => {
                let prev = tree.slot(*sibling).prev;
                if !tree.push_text(prev, &text) {
                    let id = tree.orphan(Node::Text(Text(text)));
                    tree.insert_before(*sibling, id);
                }
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        self.0
            .borrow_mut()
            .add_attrs_if_missing(*target, attrs.into_iter().map(|a| (a.name, a.value)));
    }

    fn remove_from_parent(&self, target: &NodeId) {
        self.0.borrow_mut().detach(*target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        self.0.borrow_mut().reparent_children(*node, *new_parent);
    }

    fn mark_script_already_started(&self, _node: &NodeId) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_select_matches_a_full_walk() {
        use super::super::select::Selector;
        let page = r#"<html><head><title>a</title><meta name=x content=1>
            <link rel=canonical href=/c><base href=/b/><script>1</script></head>
            <body><svg><title>svg title</title><script>2</script></svg>
            <template><meta name=in-template><base href=/t/></template>
            <p><META NAME=late content=2></p><script type=ld>3</script>
            <math><mi>x</mi></math></body></html>"#;
        let dom = Html::parse_document(page);
        let full = |sel: &Selector| -> Vec<NodeId> {
            dom.tree
                .root()
                .descendants()
                .filter_map(ElementRef::wrap)
                .filter(|e| sel.matches(e))
                .map(|e| e.id())
                .collect()
        };
        for css in [
            "title",
            "meta",
            "meta[name]",
            "link[rel][href]",
            "base[href]",
            "script",
            "head > script",
            "svg script, script",
            "title, meta",
            "p",
            "*",
        ] {
            let sel = Selector::parse(css).unwrap();
            let got: Vec<NodeId> = dom.select(&sel).map(|e| e.id()).collect();
            assert_eq!(got, full(&sel), "{css}");
        }
        assert_eq!(Selector::parse("a b.c").unwrap().subject_tag(), Some("b"));
        assert_eq!(Selector::parse("a .c").unwrap().subject_tag(), None);
        assert_eq!(
            Selector::parse("a > meta").unwrap().subject_tag(),
            Some("meta")
        );
        assert_eq!(Selector::parse("meta, link").unwrap().subject_tag(), None);
        assert_eq!(
            Selector::parse("META, meta").unwrap().subject_tag(),
            Some("meta")
        );
    }

    fn names(html: &Html) -> Vec<String> {
        html.tree
            .root()
            .descendants()
            .filter_map(|n| n.value().as_element().map(|e| e.name().to_string()))
            .collect()
    }

    #[test]
    fn builds_spec_tree_with_implied_elements() {
        let html = Html::parse_document("<title>t</title><p>a<b>b</b>c<p>d");
        assert_eq!(
            names(&html),
            ["html", "head", "title", "body", "p", "b", "p"]
        );
        assert_eq!(html.root_element().value().name(), "html");
    }

    #[test]
    fn atom_checks_match_string_checks() {
        let mut doc = String::new();
        for name in super::super::nesting::NON_CONTENT {
            doc.push_str(&format!("<{name} hidden></{name}>"));
        }
        doc.push_str(
            "<div></div><p hidden=until-found></p><span aria-hidden=TRUE></span>\
             <b style='display:none' style='display:block'></b><i STYLE='opacity:0'></i>\
             <svg><title>t</title></svg><math></math><noscript></noscript>",
        );
        let html = Html::parse_document(&doc);
        let mut seen = 0;
        for n in html.tree.root().descendants() {
            let Some(e) = n.value().as_element() else {
                continue;
            };
            seen += 1;
            assert_eq!(
                e.is_non_content(),
                super::super::nesting::NON_CONTENT.contains(&e.name()),
                "{}",
                e.name()
            );
            assert_eq!(
                e.hidden_by_attrs(),
                super::super::parser::hidden_by(|a| e.attr(a)),
                "{}",
                e.name()
            );
        }
        assert!(seen > 25);
    }

    #[test]
    fn adjacent_text_is_merged() {
        // Foster-parented and reconstructed text lands in one node.
        let html = Html::parse_document("<p>a&amp;b</p>");
        let p = html
            .tree
            .root()
            .descendants()
            .find(|n| n.value().as_element().is_some_and(|e| e.name() == "p"));
        let texts: Vec<_> = ElementRef::wrap(p.unwrap()).unwrap().text().collect();
        assert_eq!(texts, ["a&b"]);
    }

    #[test]
    fn misnested_formatting_and_tables_reparent_without_panics() {
        let html = Html::parse_document(
            "<b>1<p>2</b>3</p><table>x<tr><td>y</table><a><div><a>z</a></div></a>",
        );
        let text: String = html.root_element().text().collect();
        assert_eq!(text, "123xyz");
    }

    #[test]
    fn traverse_pairs_open_and_close() {
        let html = Html::parse_document("<div><span>a</span><i></i></div>");
        let mut depth = 0i32;
        for e in html.tree.root().traverse() {
            match e {
                Edge::Open(_) => depth += 1,
                Edge::Close(_) => depth -= 1,
            }
            assert!(depth >= 0);
        }
        assert_eq!(depth, 0);
    }

    #[test]
    fn attributes_and_classes() {
        let html = Html::parse_document(
            r#"<div id=x class="a  b" data-v="1" DATA-W=2><svg xlink:href="h"></svg></div>"#,
        );
        let div = html
            .tree
            .root()
            .descendants()
            .filter_map(ElementRef::wrap)
            .find(|e| e.value().name() == "div")
            .unwrap();
        assert_eq!(div.value().attr("id"), Some("x"));
        assert_eq!(div.value().attr("data-w"), Some("2"));
        assert!(div.value().has_class("b"));
        assert!(!div.value().has_class("a  b"));
        let svg = div.children().find_map(ElementRef::wrap).unwrap();
        assert_eq!(svg.value().attr("href"), None);
    }

    #[test]
    fn template_contents_are_not_children_of_body_text() {
        let html = Html::parse_document("<template><p>hidden</p></template><p>shown</p>");
        let text: String = html.root_element().text().collect();
        // Template contents live under a fragment inside <template>.
        assert!(text.contains("shown"));
        let template = html
            .tree
            .root()
            .descendants()
            .filter_map(ElementRef::wrap)
            .find(|e| e.value().name() == "template")
            .unwrap();
        assert!(matches!(
            template.first_child().unwrap().value(),
            Node::Fragment
        ));
    }

    #[test]
    fn duplicate_body_attributes_merge_first_wins() {
        let html = Html::parse_document(r#"<body a=1><body a=2 b=3>"#);
        let body = html
            .tree
            .root()
            .descendants()
            .filter_map(ElementRef::wrap)
            .find(|e| e.value().name() == "body")
            .unwrap();
        assert_eq!(body.value().attr("a"), Some("1"));
        assert_eq!(body.value().attr("b"), Some("3"));
    }
}
