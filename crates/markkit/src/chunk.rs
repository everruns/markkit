//! Retrieval chunks: split a document into word-budgeted pieces for search
//! and RAG indexing.
//!
//! Decisions (see `knowledge/formats/chunking.md`):
//! - Deterministic structural splitter over the IR, no tokenizer or model.
//!   Boundaries: headings (a heading always opens a chunk; consecutive headings
//!   stay together), thematic breaks, page changes (paged formats) and the word
//!   budget. Blocks are packed greedily until the next one would exceed it.
//! - Words count content, not markup: whitespace tokens of the plain text
//!   (text, code, math, image alt; not URLs) with a letter or digit; each CJK
//!   ideograph or kana counts as one word, so unspaced scripts still split.
//! - A block over budget is split in the IR, never in rendered Markdown: tables
//!   by rows with the header row repeated, lists by items (ordered lists keep
//!   their numbering), code blocks by lines (re-fenced), containers by child
//!   blocks, paragraphs at word boundaries with emphasis/links re-wrapped.
//!   Every piece goes through the renderer, so chunk text keeps the output
//!   safety escaping (S17). Pieces after the first set `continued`. Only a
//!   single atom over budget (heading, table row, code line, display math,
//!   inline code/math/image) is kept whole and flagged `oversize`.
//! - IDs are content addressed: FNV-1a 64 of the chunk text as 16 hex digits,
//!   plus `-N` for the N-th repeat of identical text (N ≥ 2). Editing one part
//!   of a document leaves the other IDs unchanged. FNV is not collision
//!   resistant: pair the ID with your own document identity, and do not use it
//!   as a security boundary.
//! - Limits: chunk text counts toward `max_output_size` together with the
//!   Markdown (the extraction errors instead of growing past it), and the
//!   deadline is checked per top-level block (threat model T2, invariant S22).
//! - `headings` is the heading path in force when the chunk starts, as plain
//!   text, outermost first.

use std::collections::HashMap;

use serde::Serialize;

use crate::ir::{Document, ListItem, Node, TableCell};
use crate::limits::Budget;
use crate::render::MarkdownRenderer;

/// Default chunk word budget.
pub const DEFAULT_CHUNK_WORDS: usize = 256;
/// Largest accepted word budget; larger values are clamped.
pub const MAX_CHUNK_WORDS: usize = 8192;

/// One retrieval chunk. Serialized with `snake_case` keys; `page`,
/// `headings`, `oversize` and `continued` are omitted when unset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Chunk {
    /// Content-addressed ID (see the module docs).
    pub id: String,
    /// 0-based position in the document.
    pub index: usize,
    /// 1-based page (PDF page, slide) where the chunk starts, for paged formats.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// Heading path in force at the chunk start, outermost first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub headings: Vec<String>,
    /// Chunk content as Markdown, without a trailing newline.
    pub text: String,
    /// Word count of `text`.
    pub words: usize,
    /// A single unsplittable atom exceeds the budget.
    #[serde(skip_serializing_if = "is_false")]
    pub oversize: bool,
    /// Starts with a piece of a block split across chunks.
    #[serde(skip_serializing_if = "is_false")]
    pub continued: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Split a document into retrieval chunks of at most `max_words` words
/// (clamped to `1..=MAX_CHUNK_WORDS`). No limits: the IR is trusted. Page
/// numbers come from block provenance, so parse paged formats with
/// [`track_sources`](crate::MarkkitBuilder::track_sources) or use
/// [`chunk_words`](crate::MarkkitBuilder::chunk_words) on extraction.
pub fn chunk_document(doc: &Document, max_words: usize) -> Vec<Chunk> {
    // Unbounded: cannot trip a limit.
    chunk_nodes(&doc.nodes, max_words, usize::MAX, None).unwrap_or_default()
}

/// [`chunk_document`] with an output byte budget and the deadline enforced.
pub(crate) fn chunk_bounded(
    doc: &Document,
    max_words: usize,
    max_output: usize,
    budget: &Budget,
) -> crate::Result<Vec<Chunk>> {
    chunk_nodes(&doc.nodes, max_words, max_output, Some(budget))
}

fn chunk_nodes(
    nodes: &[Node],
    max_words: usize,
    max_output: usize,
    budget: Option<&Budget>,
) -> crate::Result<Vec<Chunk>> {
    let mut c = Chunker {
        max: max_words.clamp(1, MAX_CHUNK_WORDS),
        max_output,
        used: 0,
        budget,
        stack: Vec::new(),
        cur: Pending::default(),
        out: Vec::new(),
        seen: HashMap::new(),
    };
    for node in nodes {
        if let Some(b) = budget {
            b.check_time()?;
        }
        c.block(node)?;
    }
    c.flush()?;
    Ok(c.out)
}

#[derive(Default)]
struct Pending {
    parts: Vec<String>,
    words: usize,
    page: Option<u32>,
    headings: Vec<String>,
    /// Only headings so far: the next block joins them even if that overflows
    /// nothing else.
    only_headings: bool,
    oversize: bool,
    continued: bool,
}

struct Chunker<'a> {
    max: usize,
    max_output: usize,
    /// Bytes of rendered chunk text so far.
    used: usize,
    budget: Option<&'a Budget>,
    /// Heading stack: (level, plain text).
    stack: Vec<(u8, String)>,
    cur: Pending,
    out: Vec<Chunk>,
    /// Occurrences per content hash.
    seen: HashMap<u64, usize>,
}

/// A rendered piece ready to place in a chunk.
struct Piece {
    md: String,
    words: usize,
    oversize: bool,
}

impl Chunker<'_> {
    fn block(&mut self, node: &Node) -> crate::Result<()> {
        let page = node.source().and_then(|s| s.page);
        if page.is_some() && self.cur.page.is_some() && page != self.cur.page {
            self.flush()?;
        }
        match node {
            Node::ThematicBreak => self.flush(),
            Node::Heading {
                level, children, ..
            } => {
                if !self.cur.parts.is_empty() && !self.cur.only_headings {
                    self.flush()?;
                }
                let mut text = String::new();
                plain_text(children, &mut text);
                while self.stack.last().is_some_and(|(l, _)| *l >= *level) {
                    self.stack.pop();
                }
                self.stack.push((*level, collapse_ws(&text)));
                let keep = self.cur.parts.is_empty() || self.cur.only_headings;
                if self.cur.only_headings {
                    // Deepest heading wins: the path ends at the last one.
                    self.cur.headings = self.stack.iter().map(|(_, t)| t.clone()).collect();
                }
                let p = self.piece(std::slice::from_ref(node))?;
                if self.cur.words + p.words > self.max && !self.cur.parts.is_empty() {
                    self.flush()?;
                }
                self.place(p, page, false);
                self.cur.only_headings = keep;
                Ok(())
            }
            _ => {
                let words = nodes_words(std::slice::from_ref(node));
                if words <= self.max {
                    let p = self.piece(std::slice::from_ref(node))?;
                    if p.md.trim().is_empty() {
                        return Ok(());
                    }
                    if self.cur.words + p.words > self.max && !self.cur.parts.is_empty() {
                        self.flush()?;
                    }
                    self.place(p, page, false);
                    return Ok(());
                }
                for (i, part) in self.split(node).iter().enumerate() {
                    if let Some(b) = self.budget {
                        b.check_time()?;
                    }
                    let p = self.piece(std::slice::from_ref(part))?;
                    if p.md.trim().is_empty() {
                        continue;
                    }
                    if self.cur.words + p.words > self.max && !self.cur.parts.is_empty() {
                        self.flush()?;
                    }
                    self.place(p, page, i > 0);
                }
                Ok(())
            }
        }
    }

    /// Append a piece to the pending chunk.
    fn place(&mut self, p: Piece, page: Option<u32>, continued: bool) {
        let cur = &mut self.cur;
        if cur.parts.is_empty() {
            cur.page = page;
            cur.headings = self.stack.iter().map(|(_, t)| t.clone()).collect();
            cur.continued = continued;
        } else if cur.page.is_none() {
            cur.page = page;
        }
        cur.only_headings = false;
        cur.words += p.words;
        cur.oversize |= p.oversize;
        cur.parts.push(p.md.trim_end().to_string());
    }

    fn flush(&mut self) -> crate::Result<()> {
        let cur = std::mem::take(&mut self.cur);
        if cur.parts.is_empty() {
            return Ok(());
        }
        let text = cur.parts.join("\n\n");
        self.used = self.used.saturating_add(text.len());
        if self.used > self.max_output {
            return Err(output_error(self.max_output));
        }
        let hash = fnv1a64(text.as_bytes());
        let n = self.seen.entry(hash).or_insert(0);
        *n += 1;
        let id = if *n == 1 {
            format!("{hash:016x}")
        } else {
            format!("{hash:016x}-{n}")
        };
        self.out.push(Chunk {
            id,
            index: self.out.len(),
            page: cur.page,
            headings: cur.headings,
            words: cur.words,
            text,
            oversize: cur.oversize,
            continued: cur.continued,
        });
        Ok(())
    }

    /// Render nodes; every piece goes through the renderer, so chunk text has
    /// the same output-safety escaping as the Markdown (S17).
    fn piece(&self, nodes: &[Node]) -> crate::Result<Piece> {
        let md = MarkdownRenderer::new().render_slice(
            nodes,
            self.max_output.saturating_sub(self.used),
            self.budget,
        )?;
        let words = nodes_words(nodes);
        Ok(Piece {
            oversize: words > self.max,
            md,
            words,
        })
    }

    /// Split an over-budget block into IR pieces of at most `max` words each,
    /// except single atoms (heading, table row, code line, display math,
    /// inline code, one word), which stay whole.
    fn split(&self, node: &Node) -> Vec<Node> {
        let max = self.max;
        match node {
            Node::Paragraph { children, .. } => split_inlines(children, max)
                .into_iter()
                .map(Node::paragraph)
                .collect(),
            Node::Table {
                alignments,
                headers,
                rows,
                ..
            } => {
                let head = cells_words(headers);
                let groups = group_by(rows, max.saturating_sub(head).max(1), |r| cells_words(r));
                groups
                    .into_iter()
                    .map(|rows| Node::Table {
                        alignments: alignments.clone(),
                        headers: headers.clone(),
                        rows: rows.into_iter().cloned().collect(),
                        source: None,
                    })
                    .collect()
            }
            Node::List {
                ordered,
                start,
                items,
                ..
            } => {
                let list = |items: Vec<ListItem>, offset: usize| Node::List {
                    ordered: *ordered,
                    start: if *ordered {
                        Some(start.unwrap_or(1).saturating_add(offset as u64))
                    } else {
                        *start
                    },
                    items,
                    source: None,
                };
                let mut out = Vec::new();
                let mut offset = 0;
                for group in group_by(items, max, |i| nodes_words(&i.children)) {
                    let n = group.len();
                    match group.as_slice() {
                        [item] if nodes_words(&item.children) > max => {
                            for children in self.split_blocks(&item.children) {
                                let mut part = ListItem::new(children);
                                part.checked = item.checked;
                                out.push(list(vec![part], offset));
                            }
                        }
                        _ => out.push(list(group.into_iter().cloned().collect(), offset)),
                    }
                    offset += n;
                }
                out
            }
            Node::CodeBlock { language, code, .. } => {
                let lines: Vec<&str> = code.split_inclusive('\n').collect();
                group_by(&lines, max, |l| count_words(l))
                    .into_iter()
                    .map(|g| Node::CodeBlock {
                        language: language.clone(),
                        code: g.into_iter().copied().collect(),
                        source: None,
                    })
                    .collect()
            }
            Node::BlockQuote { children, .. } => self
                .split_blocks(children)
                .into_iter()
                .map(|children| Node::BlockQuote {
                    children,
                    source: None,
                })
                .collect(),
            Node::FootnoteDefinition {
                label, children, ..
            } => self
                .split_blocks(children)
                .into_iter()
                .map(|children| Node::FootnoteDefinition {
                    label: label.clone(),
                    children,
                    source: None,
                })
                .collect(),
            Node::Figure {
                children, caption, ..
            } => {
                let mut out: Vec<Node> = self
                    .split_blocks(children)
                    .into_iter()
                    .map(|children| Node::Figure {
                        children,
                        caption: None,
                        source: None,
                    })
                    .collect();
                if let Some(Node::Figure { caption: c, .. }) = out.last_mut() {
                    c.clone_from(caption);
                }
                out
            }
            Node::DefinitionList { items, .. } => group_by(items, max, |i| {
                i.term
                    .iter()
                    .chain(i.definitions.iter().flatten())
                    .map(|n| nodes_words(std::slice::from_ref(n)))
                    .sum()
            })
            .into_iter()
            .map(|items| Node::DefinitionList {
                items: items.into_iter().cloned().collect(),
                source: None,
            })
            .collect(),
            other => vec![other.clone()],
        }
    }

    /// Group block children into runs of at most `max` words, splitting
    /// over-budget children recursively.
    fn split_blocks(&self, children: &[Node]) -> Vec<Vec<Node>> {
        let mut out = Vec::new();
        let mut group = Vec::new();
        let mut words = 0;
        for child in children {
            let w = nodes_words(std::slice::from_ref(child));
            if w > self.max {
                if !group.is_empty() {
                    out.push(std::mem::take(&mut group));
                    words = 0;
                }
                out.extend(self.split(child).into_iter().map(|n| vec![n]));
                continue;
            }
            if !group.is_empty() && words + w > self.max {
                out.push(std::mem::take(&mut group));
                words = 0;
            }
            group.push(child.clone());
            words += w;
        }
        if !group.is_empty() {
            out.push(group);
        }
        out
    }
}

/// Greedy runs of at most `max` words (a single item over it is its own run).
fn group_by<T>(items: &[T], max: usize, words: impl Fn(&T) -> usize) -> Vec<Vec<&T>> {
    let mut out = Vec::new();
    let mut group = Vec::new();
    let mut n = 0;
    for item in items {
        let w = words(item);
        if !group.is_empty() && n + w > max {
            out.push(std::mem::take(&mut group));
            n = 0;
        }
        group.push(item);
        n += w;
    }
    if !group.is_empty() || out.is_empty() {
        out.push(group);
    }
    out
}

/// Inline wrapper kinds that are cloned around each piece of a split run.
#[derive(Clone)]
enum Wrap {
    Bold,
    Italic,
    Strike,
    Link(String, Option<String>),
}

/// Split inline content into runs of at most `max` words at word boundaries,
/// keeping emphasis and links around each piece. Atoms (inline code, math,
/// images, footnote references) are never split.
fn split_inlines(nodes: &[Node], max: usize) -> Vec<Vec<Node>> {
    // Flatten to leaves tagged with the wrapper path (ids into `wraps`).
    let mut wraps: Vec<Wrap> = Vec::new();
    let mut leaves: Vec<(Vec<usize>, Node, usize)> = Vec::new();
    fn flatten(
        nodes: &[Node],
        path: &mut Vec<usize>,
        wraps: &mut Vec<Wrap>,
        out: &mut Vec<(Vec<usize>, Node, usize)>,
    ) {
        for n in nodes {
            let (wrap, children) = match n {
                Node::Bold { children } => (Wrap::Bold, children),
                Node::Italic { children } => (Wrap::Italic, children),
                Node::Strikethrough { children } => (Wrap::Strike, children),
                Node::Link {
                    url,
                    title,
                    children,
                } => (Wrap::Link(url.clone(), title.clone()), children),
                Node::Text(t) => {
                    for tok in word_tokens(t) {
                        out.push((path.clone(), Node::Text(tok.to_string()), count_words(tok)));
                    }
                    continue;
                }
                leaf => {
                    let w = nodes_words(std::slice::from_ref(leaf));
                    out.push((path.clone(), leaf.clone(), w));
                    continue;
                }
            };
            wraps.push(wrap);
            path.push(wraps.len() - 1);
            flatten(children, path, wraps, out);
            path.pop();
        }
    }
    flatten(nodes, &mut Vec::new(), &mut wraps, &mut leaves);

    fn build(leaves: &[(Vec<usize>, Node, usize)], depth: usize, wraps: &[Wrap]) -> Vec<Node> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < leaves.len() {
            let Some(&id) = leaves[i].0.get(depth) else {
                out.push(leaves[i].1.clone());
                i += 1;
                continue;
            };
            let mut j = i + 1;
            while j < leaves.len() && leaves[j].0.get(depth) == Some(&id) {
                j += 1;
            }
            let children = build(&leaves[i..j], depth + 1, wraps);
            out.push(match &wraps[id] {
                Wrap::Bold => Node::Bold { children },
                Wrap::Italic => Node::Italic { children },
                Wrap::Strike => Node::Strikethrough { children },
                Wrap::Link(url, title) => Node::Link {
                    url: url.clone(),
                    title: title.clone(),
                    children,
                },
            });
            i = j;
        }
        out
    }

    // A piece must not end in whitespace: `**a **` is no longer emphasis.
    let piece = |run: &[(Vec<usize>, Node, usize)]| {
        let mut run = run.to_vec();
        while let Some((_, Node::Text(t), _)) = run.last_mut() {
            let trimmed = t.trim_end();
            if trimmed.is_empty() {
                run.pop();
            } else {
                t.truncate(trimmed.len());
                break;
            }
        }
        build(&run, 0, &wraps)
    };
    let mut out = Vec::new();
    let mut start = 0;
    let mut n = 0;
    for (i, leaf) in leaves.iter().enumerate() {
        if leaf.2 > 0 && n > 0 && n + leaf.2 > max {
            out.push(piece(&leaves[start..i]));
            start = i;
            n = 0;
        }
        n += leaf.2;
    }
    if start < leaves.len() {
        out.push(piece(&leaves[start..]));
    }
    out
}

/// Split text into tokens, each a word plus its trailing whitespace; every
/// CJK character is its own token. Concatenating the tokens gives `text`.
fn word_tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_ws = false;
    for (i, ch) in text.char_indices() {
        let ws = ch.is_whitespace();
        // A token ends where a new word starts after whitespace, and around CJK.
        let boundary = i > start && ((in_ws && !ws) || (!ws && is_cjk(ch)));
        if boundary {
            out.push(&text[start..i]);
            start = i;
        }
        in_ws = ws;
        if !ws && is_cjk(ch) {
            // Close the CJK token right after the character (plus following space).
            in_ws = true;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Words in `text`: whitespace tokens with a letter or digit, plus one per CJK
/// ideograph or kana.
pub(crate) fn count_words(text: &str) -> usize {
    text.split_whitespace()
        .map(|tok| {
            let mut cjk = 0;
            let mut other = false;
            for ch in tok.chars() {
                if is_cjk(ch) {
                    cjk += 1;
                } else if ch.is_alphanumeric() {
                    other = true;
                }
            }
            cjk + usize::from(other)
        })
        .sum()
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x3040..=0x30FF       // Hiragana, Katakana
        | 0x3400..=0x4DBF     // CJK Extension A
        | 0x4E00..=0x9FFF     // CJK Unified Ideographs
        | 0xF900..=0xFAFF     // Compatibility Ideographs
        | 0x20000..=0x2FA1F) // Extensions B+ and compatibility supplement
}

fn nodes_words(nodes: &[Node]) -> usize {
    let mut n = 0;
    walk_text(nodes, &mut |t| n += count_words(t));
    n
}

fn cells_words(cells: &[TableCell]) -> usize {
    cells.iter().map(|c| nodes_words(&c.children)).sum()
}

/// Plain text of inline (or block) nodes, appended to `out`.
pub(crate) fn plain_text(nodes: &[Node], out: &mut String) {
    walk_text(nodes, &mut |t| out.push_str(t));
}

fn walk_text(nodes: &[Node], f: &mut dyn FnMut(&str)) {
    for n in nodes {
        match n {
            Node::Text(t) | Node::InlineCode(t) => f(t),
            Node::CodeBlock { code, .. } => f(code),
            Node::MathBlock { tex, .. } | Node::Math { tex } => f(tex),
            Node::Image { alt, .. } => f(alt),
            Node::LineBreak => f(" "),
            other => other.for_each_child_list_ref(&mut |list| walk_text(list, f)),
        }
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// FNV-1a, 64 bit.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn output_error(max: usize) -> crate::Error {
    crate::limits::LimitExceeded::new(
        crate::limits::LimitKind::MaxOutputSize,
        format!("output exceeds max_output_size {max}"),
    )
    .into()
}
