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
//! - Hot views (`view`, `value`, `wrap`) are `inline(always)` in optimized
//!   builds only: forced inlining made the recursive converters' debug frames
//!   ~6 KB, and a nesting-capped page overflowed a 2 MB test thread stack.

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

/// A byte range of the tree's text store ([`Tree::str`]): the page source
/// when the builder shared it, then copied and decoded values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Span {
    start: usize,
    len: usize,
}

/// One attribute in [`Tree::attrs`]: its local name, a span of its value
/// and its prefix + namespace as an index into [`Tree::attr_ns`] (0: none,
/// every attribute outside foreign content).
#[derive(Debug, Clone)]
pub(super) struct Attr {
    pub(super) local: html5ever::LocalName,
    pub(super) value: Span,
    pub(super) ns: u8,
}

/// An element: qualified name and attributes in source order (a view into
/// its [`Tree`]; attributes live in one array per page, values in one
/// string).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Element<'a> {
    tree: &'a Tree,
    local: &'a html5ever::LocalName,
    ns: &'a html5ever::Namespace,
    attrs: &'a [Attr],
}

impl<'a> Element<'a> {
    /// Local name (lower-case for HTML elements).
    pub(crate) fn name(&self) -> &'a str {
        self.local
    }

    /// Qualified name.
    #[cfg(test)]
    pub(crate) fn qual(&self) -> QualName {
        QualName::new(None, self.ns.clone(), self.local.clone())
    }

    /// In the HTML namespace (names lower case).
    pub(crate) fn is_html(&self) -> bool {
        *self.ns == ns!(html)
    }

    /// Local name as an atom.
    pub(crate) fn local(&self) -> &'a html5ever::LocalName {
        self.local
    }

    fn value_of(&self, a: &Attr) -> &'a str {
        self.tree.str(a.value)
    }

    /// Value of a no-namespace attribute named by an atom (`local_name!`):
    /// an id compare per attribute instead of a string compare.
    pub(crate) fn attr_local(&self, name: &html5ever::LocalName) -> Option<&'a str> {
        self.attrs
            .iter()
            .find(|a| a.local == *name && a.ns == 0)
            .map(|a| self.value_of(a))
    }

    /// Value of a no-namespace attribute.
    pub(crate) fn attr(&self, name: &str) -> Option<&'a str> {
        self.attrs
            .iter()
            .find(|a| a.ns == 0 && &*a.local == name)
            .map(|a| self.value_of(a))
    }

    /// No-namespace attributes as `(name, value)`.
    pub(crate) fn attrs(&self) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a> {
        let me = *self;
        self.attrs
            .iter()
            .filter(|a| a.ns == 0)
            .map(move |a| (&*a.local, me.value_of(a)))
    }

    /// Every attribute with its qualified name (tests, dumps).
    #[cfg(test)]
    pub(crate) fn qual_attrs(&self) -> impl Iterator<Item = (QualName, &'a str)> + use<'a> {
        let me = *self;
        self.attrs.iter().map(move |a| {
            let (prefix, ns) = me.tree.attr_ns[usize::from(a.ns)].clone();
            (QualName::new(prefix, ns, a.local.clone()), me.value_of(a))
        })
    }

    /// Hidden by its own `hidden`, `aria-hidden` or inline `style`
    /// (`parser::hidden_by`), in one pass over the attributes with atom
    /// compares: it runs for every element of every page.
    pub(crate) fn hidden_by_attrs(&self) -> bool {
        let (mut hidden, mut aria, mut style) = (None, None, None);
        for a in self.attrs {
            if a.ns != 0 {
                continue;
            }
            let slot = match a.local {
                local_name!("hidden") => &mut hidden,
                local_name!("aria-hidden") => &mut aria,
                local_name!("style") => &mut style,
                _ => continue,
            };
            // First occurrence wins, as `attr`.
            slot.get_or_insert(self.value_of(a));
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
            *self.local,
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

/// What a node is (a view into its [`Tree`]).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Node<'a> {
    Document,
    /// Template contents.
    Fragment,
    Doctype,
    Comment,
    Text(&'a str),
    Element(Element<'a>),
    ProcessingInstruction,
}

impl<'a> Node<'a> {
    pub(crate) fn as_element(&self) -> Option<Element<'a>> {
        match self {
            Node::Element(e) => Some(*e),
            _ => None,
        }
    }

    pub(crate) fn is_element(&self) -> bool {
        matches!(self, Node::Element(_))
    }
}

/// Stored node kinds; elements keep their name in [`Slot::name`] and their
/// attributes as a range of [`Tree::attrs`].
#[derive(Debug, Clone)]
pub(super) enum Kind {
    Document,
    Fragment,
    Doctype,
    Comment,
    /// Text: a span of the source or of the value store.
    Text(Span),
    Element {
        attrs: (u32, u32),
    },
    ProcessingInstruction,
}

/// An element to create: name and attributes.
pub(super) struct NewElement {
    pub(super) name: QualName,
    pub(super) attrs: Vec<Attr>,
}

const NONE: u32 = u32::MAX;

#[derive(Debug, Clone)]
struct Slot {
    parent: u32,
    prev: u32,
    next: u32,
    first: u32,
    last: u32,
    kind: Kind,
    /// Element local name (an empty static name for other nodes).
    name: html5ever::LocalName,
    /// Element namespace: an index into [`Tree::namespaces`].
    ns: u8,
}

fn link(id: u32) -> Option<NodeId> {
    (id != NONE).then_some(NodeId(id))
}

/// The node arena. Node 0 is the document.
#[derive(Debug, Clone)]
pub(crate) struct Tree {
    nodes: Vec<Slot>,
    /// Attributes of every element, each element's in one run.
    attrs: Vec<Attr>,
    /// Text and attribute values. It starts with the page source when the
    /// streaming builder shares it (undecoded values are spans of it, not
    /// copies); decoded values and html5ever's text follow.
    text: String,
    /// Element namespaces: [`Tree::HTML`], [`Tree::SVG`], MathML, then any
    /// other html5ever creates.
    namespaces: Vec<html5ever::Namespace>,
    /// Attribute prefixes + namespaces: none first, then foreign ones
    /// (`xlink:href`, `xml:lang`, `xmlns`) as they appear.
    attr_ns: Vec<(Option<html5ever::Prefix>, html5ever::Namespace)>,
}

impl Tree {
    pub(super) const HTML: u8 = 0;
    pub(super) const SVG: u8 = 1;

    pub(super) fn with_capacity(cap: usize) -> Self {
        let mut nodes = Vec::with_capacity(cap.max(1));
        nodes.push(Slot::new(Kind::Document));
        Tree {
            nodes,
            attrs: Vec::with_capacity(cap / 2),
            text: String::new(),
            namespaces: vec![ns!(html), ns!(svg), ns!(mathml)],
            attr_ns: vec![(None, ns!())],
        }
    }

    /// A tree whose attribute values may be spans of `source`
    /// ([`Tree::source_span`]).
    pub(super) fn with_source(cap: usize, source: String) -> Self {
        let mut t = Tree::with_capacity(cap);
        t.text = source;
        t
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

    #[inline]
    fn slot(&self, id: NodeId) -> &Slot {
        &self.nodes[id.0 as usize]
    }

    fn slot_mut(&mut self, id: NodeId) -> &mut Slot {
        &mut self.nodes[id.0 as usize]
    }

    #[cfg_attr(debug_assertions, inline)]
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn str(&self, span: Span) -> &str {
        &self.text[span.start..span.start + span.len]
    }

    /// Copy `s` into the text store.
    pub(super) fn push_str(&mut self, s: &str) -> Span {
        let start = self.text.len();
        self.text.push_str(s);
        Span {
            start,
            len: s.len(),
        }
    }

    /// `s` at byte `start` of the source given to [`Tree::with_source`].
    pub(super) fn source_span(start: usize, s: &str) -> Span {
        Span {
            start,
            len: s.len(),
        }
    }

    #[cfg_attr(debug_assertions, inline)]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn view<'a>(&'a self, slot: &'a Slot) -> Node<'a> {
        match &slot.kind {
            Kind::Document => Node::Document,
            Kind::Fragment => Node::Fragment,
            Kind::Doctype => Node::Doctype,
            Kind::Comment => Node::Comment,
            Kind::ProcessingInstruction => Node::ProcessingInstruction,
            Kind::Text(t) => Node::Text(self.str(*t)),
            Kind::Element { attrs: (a, b) } => Node::Element(Element {
                tree: self,
                local: &slot.name,
                ns: &self.namespaces[usize::from(slot.ns)],
                attrs: &self.attrs[*a as usize..*b as usize],
            }),
        }
    }

    pub(super) fn orphan(&mut self, kind: Kind) -> NodeId {
        let id = NodeId(u32::try_from(self.nodes.len()).expect("fewer than 2^32 nodes"));
        self.nodes.push(Slot::new(kind));
        id
    }

    pub(super) fn orphan_element(&mut self, mut el: NewElement) -> NodeId {
        let ns = self.ns_index(el.name.ns);
        self.orphan_element_from(el.name.local, ns, &mut el.attrs)
    }

    /// Index of an attribute's prefix + namespace in [`Tree::attr_ns`],
    /// added when new (a page uses a handful).
    pub(super) fn attr_ns_index(
        &mut self,
        prefix: Option<html5ever::Prefix>,
        ns: html5ever::Namespace,
    ) -> u8 {
        if prefix.is_none() && ns == ns!() {
            return 0;
        }
        if let Some(i) = self
            .attr_ns
            .iter()
            .position(|(p, n)| *p == prefix && *n == ns)
        {
            return i as u8;
        }
        self.attr_ns.push((prefix, ns));
        u8::try_from(self.attr_ns.len() - 1).expect("fewer than 256 attribute namespaces")
    }

    /// Index of `ns` in [`Tree::namespaces`], added when new.
    fn ns_index(&mut self, ns: html5ever::Namespace) -> u8 {
        if let Some(i) = self.namespaces.iter().position(|n| *n == ns) {
            return i as u8;
        }
        // The tree builders only create HTML, SVG and MathML elements.
        self.namespaces.push(ns);
        u8::try_from(self.namespaces.len() - 1).expect("fewer than 256 namespaces")
    }

    /// [`Tree::orphan_element`] with a namespace index ([`Tree::HTML`],
    /// [`Tree::SVG`]) that moves the attributes out of `attrs`, leaving its
    /// allocation for reuse.
    pub(super) fn orphan_element_from(
        &mut self,
        local: html5ever::LocalName,
        ns: u8,
        attrs: &mut Vec<Attr>,
    ) -> NodeId {
        let a = u32::try_from(self.attrs.len()).expect("fewer than 2^32 attributes");
        self.attrs.append(attrs);
        let b = self.attrs.len() as u32;
        let id = NodeId(u32::try_from(self.nodes.len()).expect("fewer than 2^32 nodes"));
        self.nodes.push(Slot {
            parent: NONE,
            prev: NONE,
            next: NONE,
            first: NONE,
            last: NONE,
            kind: Kind::Element { attrs: (a, b) },
            name: local,
            ns,
        });
        id
    }

    /// A new orphan element with `id`'s name and attributes. The copy
    /// shares the attribute run: runs are never changed in place
    /// ([`Tree::add_attrs_if_missing`] moves a run before growing it).
    pub(super) fn clone_element(&mut self, id: NodeId) -> NodeId {
        let s = self.slot(id);
        let kind = s.kind.clone();
        let (name, ns) = (s.name.clone(), s.ns);
        debug_assert!(matches!(kind, Kind::Element { .. }));
        let new = NodeId(u32::try_from(self.nodes.len()).expect("fewer than 2^32 nodes"));
        self.nodes.push(Slot {
            parent: NONE,
            prev: NONE,
            next: NONE,
            first: NONE,
            last: NONE,
            kind,
            name,
            ns,
        });
        new
    }

    /// Attributes of element `id` (empty for other nodes).
    pub(super) fn attrs_of(&self, id: NodeId) -> &[Attr] {
        match self.slot(id).kind {
            Kind::Element { attrs: (a, b) } => &self.attrs[a as usize..b as usize],
            _ => &[],
        }
    }

    /// Ids of `base`, `meta`, `link`, `script` and `title` elements (any
    /// namespace) under the document, in document order: one walk over the
    /// link arrays, atom compares only.
    fn head_tags(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut id = self.nodes[0].first;
        while id != NONE {
            let s = &self.nodes[id as usize];
            if matches!(s.kind, Kind::Element { .. })
                && matches!(
                    s.name,
                    local_name!("base")
                        | local_name!("meta")
                        | local_name!("link")
                        | local_name!("script")
                        | local_name!("title")
                )
            {
                out.push(NodeId(id));
            }
            // Pre-order: first child, else the next sibling of the nearest
            // ancestor (or self) that has one, stopping at the document.
            if s.first != NONE {
                id = s.first;
                continue;
            }
            let mut at = id;
            loop {
                let n = &self.nodes[at as usize];
                if n.next != NONE {
                    id = n.next;
                    break;
                }
                at = n.parent;
                if at == 0 || at == NONE {
                    id = NONE;
                    break;
                }
            }
        }
        out
    }

    /// Element name, for the html5ever sink.
    fn expanded_name(&self, id: NodeId) -> html5ever::ExpandedName<'_> {
        let s = self.slot(id);
        html5ever::ExpandedName {
            ns: &self.namespaces[usize::from(s.ns)],
            local: &s.name,
        }
    }

    fn detach(&mut self, id: NodeId) {
        let (parent, prev, next) = {
            let s = self.slot(id);
            (s.parent, s.prev, s.next)
        };
        if parent == NONE {
            return;
        }
        match link(prev) {
            Some(p) => self.slot_mut(p).next = next,
            None => self.nodes[parent as usize].first = next,
        }
        match link(next) {
            Some(n) => self.slot_mut(n).prev = prev,
            None => self.nodes[parent as usize].last = prev,
        }
        let s = self.slot_mut(id);
        s.parent = NONE;
        s.prev = NONE;
        s.next = NONE;
    }

    pub(super) fn append(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        let last = self.slot(parent).last;
        {
            let c = self.slot_mut(child);
            c.parent = parent.0;
            c.prev = last;
        }
        match link(last) {
            Some(l) => self.slot_mut(l).next = child.0,
            None => self.slot_mut(parent).first = child.0,
        }
        self.slot_mut(parent).last = child.0;
    }

    /// Move every child of `node` to the end of `new_parent`.
    pub(super) fn reparent_children(&mut self, node: NodeId, new_parent: NodeId) {
        while let Some(child) = link(self.slot(node).first) {
            self.append(new_parent, child);
        }
    }

    fn insert_before(&mut self, sibling: NodeId, new: NodeId) {
        self.detach(new);
        let (parent, prev) = {
            let s = self.slot(sibling);
            (s.parent, s.prev)
        };
        if parent == NONE {
            return;
        }
        {
            let n = self.slot_mut(new);
            n.parent = parent;
            n.prev = prev;
            n.next = sibling.0;
        }
        self.slot_mut(sibling).prev = new.0;
        match link(prev) {
            Some(p) => self.slot_mut(p).next = new.0,
            None => self.nodes[parent as usize].first = new.0,
        }
    }

    /// Add attributes an element lacks (a repeated `<html>` / `<body>` tag).
    /// The element's run moves to the end of the array when it grows.
    pub(super) fn add_attrs_if_missing(&mut self, target: NodeId, attrs: Vec<Attr>) {
        let Kind::Element { attrs: (a, b) } = self.slot(target).kind else {
            return;
        };
        let (a, b) = (a as usize, b as usize);
        let missing: Vec<Attr> = attrs
            .into_iter()
            .filter(|n| {
                !self.attrs[a..b]
                    .iter()
                    .any(|o| o.local == n.local && o.ns == n.ns)
            })
            .collect();
        if missing.is_empty() {
            return;
        }
        let start = self.attrs.len();
        self.attrs.extend_from_within(a..b);
        self.attrs.extend(missing);
        let end = self.attrs.len() as u32;
        self.slot_mut(target).kind = Kind::Element {
            attrs: (start as u32, end),
        };
    }

    /// Append the text at `span` to `parent`, merged into its last child
    /// when that is text (as the tree builder does). Adjacent spans merge
    /// without copying.
    pub(super) fn append_text(&mut self, parent: NodeId, span: Span) {
        let last = link(self.slot(parent).last);
        if let Some(l) = last
            && let Kind::Text(t) = self.slot(l).kind
        {
            let joined = self.join(t, span);
            self.slot_mut(l).kind = Kind::Text(joined);
            return;
        }
        let id = self.orphan(Kind::Text(span));
        self.append(parent, id);
    }

    /// One span holding `a` then `b`: `a` extended when `b` follows it,
    /// else both copied to the end of the text store (`a` only once: the
    /// copy is then the store's tail, which later text extends in place).
    fn join(&mut self, a: Span, b: Span) -> Span {
        if a.start + a.len == b.start {
            return Span {
                start: a.start,
                len: a.len + b.len,
            };
        }
        let a = self.move_to_tail(a);
        self.text.extend_from_within(b.start..b.start + b.len);
        Span {
            start: a.start,
            len: a.len + b.len,
        }
    }

    /// `s` as the text store's tail, copied there unless it already is.
    fn move_to_tail(&mut self, s: Span) -> Span {
        if s.start + s.len == self.text.len() {
            return s;
        }
        let start = self.text.len();
        self.text.extend_from_within(s.start..s.start + s.len);
        Span { start, len: s.len }
    }

    /// Append `text` to `id` if it is a text node.
    fn push_text(&mut self, id: Option<NodeId>, text: &str) -> bool {
        let Some(id) = id else { return false };
        let Kind::Text(t) = self.slot(id).kind else {
            return false;
        };
        let t = self.move_to_tail(t);
        self.text.push_str(text);
        self.slot_mut(id).kind = Kind::Text(Span {
            start: t.start,
            len: t.len + text.len(),
        });
        true
    }
}

impl Slot {
    fn new(kind: Kind) -> Self {
        Slot {
            parent: NONE,
            prev: NONE,
            next: NONE,
            first: NONE,
            last: NONE,
            kind,
            name: local_name!(""),
            ns: 0,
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

    #[cfg_attr(debug_assertions, inline)]
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(crate) fn value(&self) -> Node<'a> {
        self.tree.view(self.tree.slot(self.id))
    }

    fn at(&self, id: u32) -> Option<NodeRef<'a>> {
        link(id).map(|id| NodeRef {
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
    #[cfg_attr(debug_assertions, inline)]
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(crate) fn wrap(node: NodeRef<'a>) -> Option<Self> {
        node.value().is_element().then_some(ElementRef(node))
    }

    #[cfg_attr(debug_assertions, inline)]
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(crate) fn value(&self) -> Element<'a> {
        match self.0.value() {
            Node::Element(e) => e,
            _ => unreachable!("ElementRef wraps elements only"),
        }
    }

    /// Text of every descendant text node, in order.
    pub(crate) fn text(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        self.0.descendants().filter_map(|n| match n.value() {
            Node::Text(t) => Some(t),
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
        let indexed = selector
            .subject_tag()
            .is_some_and(is_head_tag)
            .then(|| self.head_tags.get_or_init(|| self.tree.head_tags()));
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

/// An element's name as html5ever's tree builder reads it.
#[derive(Debug)]
struct SinkName<'a>(Ref<'a, Tree>, NodeId);

impl html5ever::interface::ElemName for SinkName<'_> {
    fn ns(&self) -> &html5ever::Namespace {
        self.0.expanded_name(self.1).ns
    }

    fn local_name(&self) -> &html5ever::LocalName {
        self.0.expanded_name(self.1).local
    }
}

/// html5ever `TreeSink` over a [`Tree`].
struct Sink(RefCell<Tree>);

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Html;
    type ElemName<'a> = SinkName<'a>;

    fn finish(self) -> Html {
        Html::from_tree(self.0.into_inner())
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> NodeId {
        NodeId(0)
    }

    fn elem_name<'a>(&'a self, target: &NodeId) -> SinkName<'a> {
        SinkName(self.0.borrow(), *target)
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, _: ElementFlags) -> NodeId {
        let template = name.ns == ns!(html) && name.local == local_name!("template");
        let mut tree = self.0.borrow_mut();
        let attrs = attrs
            .into_iter()
            .map(|a| Attr {
                ns: tree.attr_ns_index(a.name.prefix, a.name.ns),
                local: a.name.local,
                value: tree.push_str(&a.value),
            })
            .collect();
        let id = tree.orphan_element(NewElement { name, attrs });
        if template {
            let contents = tree.orphan(Kind::Fragment);
            tree.append(id, contents);
        }
        id
    }

    fn create_comment(&self, _text: StrTendril) -> NodeId {
        self.0.borrow_mut().orphan(Kind::Comment)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> NodeId {
        self.0.borrow_mut().orphan(Kind::ProcessingInstruction)
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut tree = self.0.borrow_mut();
        match child {
            NodeOrText::AppendNode(id) => tree.append(*parent, id),
            NodeOrText::AppendText(text) => {
                let last = link(tree.slot(*parent).last);
                if !tree.push_text(last, &text) {
                    let span = tree.push_str(&text);
                    let id = tree.orphan(Kind::Text(span));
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
        let has_parent = self.0.borrow().slot(*element).parent != NONE;
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {
        let mut tree = self.0.borrow_mut();
        let id = tree.orphan(Kind::Doctype);
        tree.append(NodeId(0), id);
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        link(self.0.borrow().slot(*target).first)
            .expect("templates get a contents fragment at creation")
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut tree = self.0.borrow_mut();
        if tree.slot(*sibling).parent == NONE {
            return;
        }
        match new_node {
            NodeOrText::AppendNode(id) => tree.insert_before(*sibling, id),
            NodeOrText::AppendText(text) => {
                let prev = link(tree.slot(*sibling).prev);
                if !tree.push_text(prev, &text) {
                    let span = tree.push_str(&text);
                    let id = tree.orphan(Kind::Text(span));
                    tree.insert_before(*sibling, id);
                }
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut tree = self.0.borrow_mut();
        let attrs = attrs
            .into_iter()
            .map(|a| Attr {
                ns: tree.attr_ns_index(a.name.prefix, a.name.ns),
                local: a.name.local,
                value: tree.push_str(&a.value),
            })
            .collect();
        tree.add_attrs_if_missing(*target, attrs);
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
