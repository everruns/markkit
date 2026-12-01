//! Structured IR v3. Native DocLang elements coexist with Markkit's authored
//! document nodes. Mixed content and extension data remain in the IR; Markdown
//! is a presentation projection, never the authoritative document.
use crate::ir::{Alignment, Document, ListItem, Node, TableCell};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Element {
    /// Qualified vocabulary name. Namespace declarations remain in attributes.
    pub name: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
    /// Representation-local, deterministic ID. It is not a source fact.
    pub id: String,
}
impl Element {
    pub fn role(&self) -> &str {
        self.name.rsplit(':').next().unwrap_or(&self.name)
    }
    pub fn is_block(&self) -> bool {
        matches!(
            self.role(),
            "doclang"
                | "caption"
                | "text"
                | "heading"
                | "list"
                | "table"
                | "index"
                | "group"
                | "footnote"
                | "page_header"
                | "page_footer"
                | "field_region"
                | "field_item"
                | "track"
                | "picture"
        )
    }
    pub fn property(&self, role: &str) -> Option<&Element> {
        self.children.iter().find_map(|n| match n {
            Node::Element(e) if e.role() == role => Some(e),
            _ => None,
        })
    }
    pub fn text(&self) -> String {
        fn push(nodes: &[Node], out: &mut String) {
            for n in nodes {
                match n {
                    Node::Text(t) => out.push_str(t),
                    Node::Element(e) if !is_property(e.role()) => push(&e.children, out),
                    _ => {}
                }
            }
        }
        let mut out = String::new();
        push(&self.children, &mut out);
        out
    }
    pub fn bbox(&self) -> Option<[f64; 4]> {
        self.bbox_with_resolution([512., 512.])
    }
    pub fn bbox_with_resolution(&self, defaults: [f64; 2]) -> Option<[f64; 4]> {
        let loc: Vec<_> = self
            .children
            .iter()
            .filter_map(|n| match n {
                Node::Element(e) if e.role() == "location" => Some(e),
                _ => None,
            })
            .collect();
        if loc.len() != 4 {
            return None;
        }
        let mut out = [0.; 4];
        for (i, e) in loc.iter().enumerate() {
            let resolution = e
                .attributes
                .get("resolution")
                .map(|v| v.parse::<f64>())
                .transpose()
                .ok()?
                .unwrap_or(defaults[i % 2]);
            let value = e.attributes.get("value")?.parse::<f64>().ok()?;
            if !resolution.is_finite() || resolution <= 0. || value < 0. || value >= resolution {
                return None;
            }
            out[i] = value / resolution;
        }
        (out[0] <= out[2] && out[1] <= out[3]).then_some(out)
    }
}
pub(crate) fn is_property(role: &str) -> bool {
    matches!(
        role,
        "head"
            | "custom"
            | "label"
            | "thread"
            | "xref"
            | "href"
            | "layer"
            | "location"
            | "caption"
            | "description"
            | "summary"
            | "src"
            | "default_resolution"
    )
}
fn children(e: &Element) -> Vec<Node> {
    e.children
        .iter()
        .filter(|n| !matches!(n,Node::Element(c) if is_property(c.role())))
        .flat_map(|n| match n {
            Node::Element(c) => project(c),
            _ => vec![n.clone()],
        })
        .collect()
}
fn list(e: &Element) -> Node {
    let mut items = Vec::new();
    let mut current: Option<ListItem> = None;
    let mut start = None;
    for n in &e.children {
        if let Node::Element(c) = n {
            if c.role() == "ldiv" {
                if let Some(item) = current.take() {
                    items.push(item);
                }
                let mut item = ListItem::new(Vec::new());
                if let Some(marker) = c.property("marker") {
                    if start.is_none() {
                        start = marker.text().trim_end_matches(['.', ')']).parse().ok();
                    }
                    if let Some(cb) = marker.property("checkbox") {
                        item.checked =
                            Some(cb.attributes.get("class").is_some_and(|v| v == "selected"));
                    }
                }
                current = Some(item);
                continue;
            }
            if is_property(c.role()) {
                continue;
            }
        }
        if let Some(item) = current.as_mut() {
            match n {
                Node::Element(c) => item.children.extend(project(c)),
                _ => item.children.push(n.clone()),
            }
        }
    }
    if let Some(item) = current {
        items.push(item);
    }
    Node::List {
        ordered: e.attributes.get("class").is_some_and(|v| v == "ordered"),
        start,
        items,
        source: None,
    }
}
fn table(e: &Element) -> Node {
    // OTSL continuation tokens resolve to their originating cell. The grid is
    // bounded by the source node budget; spans never allocate a dense grid.
    let mut cells: Vec<TableCell> = Vec::new();
    let mut grid: Vec<Vec<usize>> = vec![vec![]];
    let mut active = None;
    let mut headers = std::collections::BTreeSet::new();
    for n in &e.children {
        if let Node::Element(c) = n {
            let row = grid.len() - 1;
            let col = grid[row].len();
            match c.role() {
                "nl" => {
                    grid.push(vec![]);
                    active = None;
                    continue;
                }
                "lcel" | "ucel" | "xcel" => {
                    let owner = if c.role() == "lcel" {
                        grid[row].last().copied()
                    } else {
                        row.checked_sub(1).and_then(|r| grid[r].get(col).copied())
                    };
                    if let Some(owner) = owner {
                        grid[row].push(owner);
                        if c.role() == "lcel" {
                            cells[owner].colspan = cells[owner].colspan.saturating_add(1);
                        }
                        if c.role() == "ucel" {
                            cells[owner].rowspan = cells[owner].rowspan.saturating_add(1);
                        }
                    }
                    active = None;
                    continue;
                }
                "fcel" | "ecel" | "ched" | "rhed" | "corn" | "srow" => {
                    let id = cells.len();
                    cells.push(TableCell::new(vec![]));
                    grid[row].push(id);
                    active = Some(id);
                    if matches!(c.role(), "ched" | "corn") {
                        headers.insert(id);
                    }
                    continue;
                }
                _ => {}
            }
            if is_property(c.role()) {
                continue;
            }
        }
        if let Some(id) = active {
            match n {
                Node::Element(c) => cells[id].children.extend(project(c)),
                _ => cells[id].children.push(n.clone()),
            }
        }
    }
    let mut emitted = std::collections::BTreeSet::new();
    let mut rows: Vec<Vec<TableCell>> = grid
        .iter()
        .filter(|r| !r.is_empty())
        .map(|r| {
            r.iter()
                .filter(|id| emitted.insert(**id))
                .map(|id| cells[*id].clone())
                .collect()
        })
        .collect();
    let first_header = grid
        .first()
        .is_some_and(|r| r.iter().any(|id| headers.contains(id)));
    let head = if first_header && !rows.is_empty() {
        rows.remove(0)
    } else {
        vec![]
    };
    Node::Table {
        alignments: Vec::<Alignment>::new(),
        headers: head,
        rows,
        source: None,
    }
}
/// Safe Markdown projection. Unknown vocabulary and metadata stay in the
/// structured IR, but never become executable HTML or automatically fetched URLs.
/// Cross-reference labels remain source text (thread targets are not always
/// footnotes). Printed captions are content, unlike custom/head metadata.
pub fn project(e: &Element) -> Vec<Node> {
    let body = || children(e);
    let captions = || {
        e.children
            .iter()
            .filter_map(|n| match n {
                Node::Element(c) if c.role() == "caption" => Some(c),
                _ => None,
            })
            .flat_map(project)
            .collect::<Vec<_>>()
    };
    let node = match e.role() {
        "doclang" | "group" | "field_region" | "field_item" => {
            let mut nodes = captions();
            nodes.extend(body());
            return nodes;
        }
        "text" | "caption" | "key" | "value" | "hint" | "marker" | "chapter" | "voice"
        | "page_header" | "page_footer" => {
            let content = body();
            if let Some(link) = e.property("href") {
                Node::Link {
                    url: link.attributes.get("uri").cloned().unwrap_or_default(),
                    title: None,
                    children: content,
                }
            } else {
                Node::paragraph(content)
            }
        }
        "heading" | "field_heading" => Node::heading(
            e.attributes
                .get("level")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1),
            body(),
        ),
        "bold" => Node::Bold { children: body() },
        "italic" => Node::Italic { children: body() },
        "strikethrough" => Node::Strikethrough { children: body() },
        "underline" | "superscript" | "subscript" | "handwriting" | "rtl" => return body(),
        "content" => Node::Text(e.text()),
        "code" => Node::CodeBlock {
            language: e
                .property("label")
                .and_then(|c| c.attributes.get("value"))
                .cloned(),
            code: e.text(),
            source: None,
        },
        "formula" => Node::MathBlock {
            tex: e.text(),
            source: None,
        },
        "list" => list(e),
        "table" | "index" | "tabular" => table(e),
        "footnote" => Node::FootnoteDefinition {
            label: e
                .property("thread")
                .and_then(|c| c.attributes.get("thread_id"))
                .cloned()
                .unwrap_or_else(|| e.id.clone()),
            children: body(),
            source: None,
        },
        "picture" => Node::Figure {
            children: {
                let mut n = body();
                if let Some(src) = e.property("src") {
                    n.insert(
                        0,
                        Node::Image {
                            src: src.attributes.get("uri").cloned().unwrap_or_default(),
                            alt: e
                                .property("description")
                                .map(Element::text)
                                .unwrap_or_default(),
                        },
                    );
                }
                n
            },
            caption: {
                let nodes = captions();
                (!nodes.is_empty()).then_some(nodes)
            },
            source: None,
        },
        "checkbox" => Node::Text(
            if e.attributes.get("class").is_some_and(|v| v == "selected") {
                "[x]"
            } else {
                "[ ]"
            }
            .into(),
        ),
        _ if is_property(e.role()) => return vec![],
        _ => {
            let mut nodes = captions();
            nodes.extend(body());
            return nodes;
        }
    };
    let mut nodes = if e.role() == "picture" {
        vec![]
    } else {
        captions()
    };
    nodes.push(node);
    nodes
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fragment {
    pub element_id: String,
    pub page: Option<u32>,
    /// Normalized bounds, absent when the producer supplied no geometry.
    pub bbox: Option<[f64; 4]>,
    pub markdown: String,
}
/// Structural fragments for indexing; IDs are stable for the same IR traversal.
/// Large elements still need the caller's token/byte window budget.
pub fn fragments(doc: &Document) -> Vec<Fragment> {
    fn collect(
        nodes: &[Node],
        path: &str,
        page: &mut Option<u32>,
        defaults: [f64; 2],
        out: &mut Vec<Fragment>,
    ) {
        for (i, n) in nodes.iter().enumerate() {
            let id = format!("{path}.{i}");
            match n {
                Node::Element(e) if e.role() == "page_break" => *page = Some(page.unwrap_or(1) + 1),
                Node::Element(e) if matches!(e.role(), "doclang" | "group") => {
                    let resolution = e
                        .property("head")
                        .and_then(|h| h.property("default_resolution"));
                    let mut defaults = defaults;
                    if let Some(r) = resolution {
                        for (axis, key) in ["width", "height"].iter().enumerate() {
                            if let Some(value) =
                                r.attributes.get(*key).and_then(|v| v.parse::<f64>().ok())
                            {
                                defaults[axis] = value;
                            }
                        }
                    }
                    collect(&e.children, &id, page, defaults, out)
                }
                Node::Element(e) if is_property(e.role()) && e.role() != "caption" => {}
                Node::Element(e) => {
                    let markdown =
                        crate::MarkdownRenderer::new().render(&Document::new(vec![n.clone()]));
                    if !markdown.trim().is_empty() {
                        out.push(Fragment {
                            element_id: e.id.clone(),
                            page: *page,
                            bbox: e.bbox_with_resolution(defaults),
                            markdown,
                        });
                    }
                }
                _ => {
                    let markdown =
                        crate::MarkdownRenderer::new().render(&Document::new(vec![n.clone()]));
                    if !markdown.trim().is_empty() {
                        out.push(Fragment {
                            element_id: id,
                            page: n.source().and_then(|s| s.page),
                            bbox: None,
                            markdown,
                        });
                    }
                }
            }
        }
    }
    let paged = doc.nodes.iter().any(|n| match n {
        Node::Element(e) => contains_page_geometry(e),
        _ => false,
    });
    let mut out = vec![];
    collect(
        &doc.nodes,
        "e",
        &mut paged.then_some(1),
        [512., 512.],
        &mut out,
    );
    out
}
fn contains_page_geometry(e: &Element) -> bool {
    e.property("location").is_some()
        || e.role() == "page_break"
        || e.children
            .iter()
            .any(|n| matches!(n,Node::Element(c) if contains_page_geometry(c)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocatedFragment {
    #[serde(flatten)]
    pub fragment: Fragment,
    pub byte_start: usize,
    pub byte_length: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Projection {
    pub markdown: String,
    pub fragments: Vec<LocatedFragment>,
}
/// One canonical text projection and its byte-to-element mapping. Search offsets
/// always name this immutable projection, not re-rendered or normalized text.
pub fn projection(doc: &Document) -> Projection {
    let mut markdown = String::new();
    let mut located = vec![];
    for fragment in fragments(doc) {
        if !markdown.is_empty() {
            markdown.push_str("\n\n");
        }
        let byte_start = markdown.len();
        markdown.push_str(fragment.markdown.trim_end_matches('\n'));
        located.push(LocatedFragment {
            fragment,
            byte_start,
            byte_length: markdown.len() - byte_start,
        });
    }
    Projection {
        markdown,
        fragments: located,
    }
}

/// Attach only geometry supplied by a native PDF producer. Source references
/// remain authoritative; an absent page/block never receives invented bounds.
pub fn projection_with_layout(
    doc: &Document,
    layout: Option<&crate::layout::PdfLayout>,
) -> Projection {
    let mut projection = projection(doc);
    if let Some(layout) = layout {
        for (index, node) in doc.nodes.iter().enumerate() {
            let Some(source) = node.source() else {
                continue;
            };
            let Some(page) = layout.pages.iter().find(|p| Some(p.page) == source.page) else {
                continue;
            };
            let Some(block) = page
                .blocks
                .iter()
                .find(|b| Some(b.id) == source.layout_block)
            else {
                continue;
            };
            if page.width <= 0. || page.height <= 0. {
                continue;
            }
            if let Some(fragment) = projection
                .fragments
                .iter_mut()
                .find(|f| f.fragment.element_id == format!("e.{index}"))
            {
                fragment.fragment.bbox = Some([
                    block.bbox[0] / page.width,
                    block.bbox[1] / page.height,
                    block.bbox[2] / page.width,
                    block.bbox[3] / page.height,
                ]);
            }
        }
    }
    projection
}
