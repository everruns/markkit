//! IR → Markdown renderer.
//!
//! Decisions:
//! - GFM is the target. Definition lists use term paragraphs and ordinary list
//!   items so their block bodies stay safe without a definition-list extension.
//!   Footnotes use `[^label]` / `[^label]: body`; task bodies start below `- [x]`.
//!   Figures render their content plus an italic caption paragraph.
//! - Table spans are laid out on a grid (GFM has no spans): a spanned cell's
//!   content goes in its top-left slot, covered slots stay empty. Layout is
//!   bounded by `MAX_TABLE_GRID_CELLS`; a table whose spans would exceed it is
//!   laid out ignoring spans (threat model T2, invariant S13).
//! - All text, code and URL escaping lives in [`super::escape`]; see its header
//!   for the output-safety decisions (threat model T1). Structure cannot break out
//!   of its container: blocks in inline context are flattened to one line, list
//!   item bodies are indented by the marker width, every block starts on its own
//!   line, and hard breaks never produce a blank line. Loose inline runs trim like
//!   paragraphs: a leading space would widen a list item's content column past
//!   its indentation and drop the item's later blocks out of it.
//! - Code is emitted with LF line endings only. CommonMark also ends a line at a
//!   lone CR, and text after one would miss its container's prefix.
//! - Output size and the deadline are checked per block, list item and table
//!   row (not per byte). Tables pad every row to the widest row, so output can
//!   be quadratic in input; checking per row keeps any buffer within
//!   `max_output_size` plus one row. Nested renderers inherit the limits and
//!   report a trip back to their parent.

use std::time::Instant;

use super::escape::{self, Position, UrlKind};
use crate::ir::{Alignment, DefinitionItem, Document, Node, TableCell};

/// Grid budget for span layout (rows × columns).
const MAX_TABLE_GRID_CELLS: usize = 1_000_000;
/// Span clamps applied at layout time (HTML limits; IR may come from anywhere).
const MAX_COLSPAN: usize = 1000;
const MAX_ROWSPAN: usize = 65534;
const WRAP_BOLD: u8 = 1;
const WRAP_ITALIC: u8 = 2;
const WRAP_STRIKETHROUGH: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trip {
    Output,
    Time,
}

/// Renders a [`Document`] IR into Markdown text.
pub struct MarkdownRenderer {
    /// Output buffer.
    buf: String,
    max_output: usize,
    deadline: Option<Instant>,
    tripped: Option<Trip>,
    /// Next inline text starts a Markdown line (block markers must be escaped).
    line_start: bool,
    /// Rendering a table cell (pipes escaped, hard breaks flattened).
    in_table: bool,
    /// Rendering link text: nested links render as text (CommonMark drops the
    /// outer link otherwise).
    in_link: bool,
    /// Rendering inline content that must stay on one Markdown line.
    single_line: bool,
    /// Active emphasis delimiters. Repeating the same delimiter would close the
    /// outer span, so redundant nested wrappers are omitted.
    active_wrappers: u8,
    /// Cleared buffers for nested renders (list items, quotes, footnotes),
    /// reused instead of allocating two strings per item.
    pool: Vec<String>,
}

impl MarkdownRenderer {
    pub fn new() -> Self {
        Self {
            buf: String::with_capacity(4096),
            max_output: usize::MAX,
            deadline: None,
            tripped: None,
            line_start: false,
            in_table: false,
            in_link: false,
            single_line: false,
            active_wrappers: 0,
            pool: Vec::new(),
        }
    }

    /// Render a document to a Markdown string (no limits; the IR is trusted).
    pub fn render(&mut self, doc: &Document) -> String {
        self.render_top(&doc.nodes)
    }

    fn render_top(&mut self, nodes: &[Node]) -> String {
        self.buf.clear();
        self.line_start = false;
        self.in_table = false;
        self.in_link = false;
        self.single_line = false;
        self.active_wrappers = 0;
        self.render_nodes(nodes, 0);
        normalize_output(&self.buf)
    }

    /// Render top-level blocks without wrapping them in a [`Document`]
    /// (retrieval chunks render one block at a time). `budget` adds its deadline.
    pub(crate) fn render_slice(
        &mut self,
        nodes: &[Node],
        max_output: usize,
        budget: Option<&crate::limits::Budget>,
    ) -> crate::Result<String> {
        self.max_output = max_output;
        self.deadline = budget.and_then(|b| b.deadline());
        self.tripped = None;
        let out = self.render_top(nodes);
        match (self.tripped, budget) {
            (Some(Trip::Time), Some(b)) => Err(b.timeout_error()),
            (Some(_), _) => Err(output_error(max_output)),
            (None, _) if out.len() > max_output => Err(output_error(max_output)),
            (None, _) => Ok(out),
        }
    }

    /// Render with `max_output` bytes and the budget's deadline enforced.
    pub(crate) fn render_bounded(
        &mut self,
        doc: &Document,
        max_output: usize,
        budget: &crate::limits::Budget,
    ) -> crate::Result<String> {
        self.max_output = max_output;
        self.deadline = budget.deadline();
        self.tripped = None;
        let out = self.render(doc);
        match self.tripped {
            Some(Trip::Time) => Err(budget.timeout_error()),
            Some(Trip::Output) => Err(output_error(max_output)),
            None if out.len() > max_output => Err(output_error(max_output)),
            None => Ok(out),
        }
    }

    /// Nested renderer sharing this renderer's limits.
    /// Takes this renderer's buffer pool; [`Self::finish`] returns it.
    fn sub(&mut self) -> Self {
        Self {
            // Nested blocks are usually short: no up-front 4 KiB per list item.
            buf: self.pool.pop().unwrap_or_default(),
            max_output: self.max_output,
            deadline: self.deadline,
            tripped: None,
            line_start: false,
            in_table: false,
            in_link: false,
            single_line: false,
            active_wrappers: 0,
            pool: std::mem::take(&mut self.pool),
        }
    }

    /// Fold a nested renderer back: its trip, its pool, and its output
    /// normalized into a pooled string (hand it back with [`Self::recycle`]).
    fn finish(&mut self, mut sub: Self) -> String {
        self.absorb(&sub);
        self.pool = std::mem::take(&mut sub.pool);
        let mut out = self.pool.pop().unwrap_or_default();
        normalize_into(&mut out, &sub.buf);
        self.recycle(sub.buf);
        out
    }

    fn recycle(&mut self, mut s: String) {
        s.clear();
        self.pool.push(s);
    }

    /// Render block children to normalized Markdown in a nested renderer.
    fn render_blocks(&mut self, nodes: &[Node], depth: usize) -> String {
        let mut sub = self.sub();
        sub.render_nodes(nodes, depth);
        self.finish(sub)
    }

    /// Fold a nested renderer's trip into this one.
    fn absorb(&mut self, sub: &Self) {
        if self.tripped.is_none() {
            self.tripped = sub.tripped;
        }
    }

    /// True once a limit is hit; rendering then stops at the next check.
    fn over_limit(&mut self) -> bool {
        if self.tripped.is_some() {
            return true;
        }
        if self.buf.len() > self.max_output {
            self.tripped = Some(Trip::Output);
        } else if self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.tripped = Some(Trip::Time);
        }
        self.tripped.is_some()
    }

    /// Render a slice of nodes.
    fn render_nodes(&mut self, nodes: &[Node], depth: usize) {
        let mut run_start = 0;
        for (i, node) in nodes.iter().enumerate() {
            if self.over_limit() {
                return;
            }
            let block = node.is_block();
            if i > 0 && (block || nodes[i - 1].is_block()) {
                // Every block starts on its own line after a blank line; loose
                // inline text after a block starts a new paragraph.
                if !self.buf.ends_with('\n') {
                    self.buf.push('\n');
                }
                self.buf.push('\n');
            }
            if !block && (self.buf.is_empty() || self.buf.ends_with('\n')) {
                self.line_start = true;
            }
            if starts_inline_run(nodes, i) {
                run_start = self.buf.len();
            }
            self.render_node(node, depth);
            if ends_inline_run(nodes, i) {
                trim_trailing_inline(&mut self.buf, run_start);
            }
        }
    }

    fn render_node(&mut self, node: &Node, depth: usize) {
        match node {
            Node::Heading {
                level, children, ..
            } => {
                let prefix = "#".repeat(*level as usize);
                self.buf.push_str(&prefix);
                self.buf.push(' ');
                let start = self.buf.len();
                self.line_start = true;
                self.render_inline_single_line(children);
                trim_trailing_inline(&mut self.buf, start);
                self.buf.push('\n');
            }

            Node::Paragraph { children, .. } => {
                let start = self.buf.len();
                self.line_start = true;
                self.render_inline(children);
                trim_trailing_inline(&mut self.buf, start);
                self.buf.push('\n');
            }

            Node::List {
                ordered,
                start,
                items,
                ..
            } => {
                self.render_list(
                    *ordered,
                    *start,
                    items
                        .iter()
                        .map(|item| (item.checked, item.children.as_slice())),
                );
            }

            Node::BlockQuote { children, .. } => {
                let mut inner = self.render_blocks(children, depth);
                close_container_body(&mut inner);
                for line in inner.lines() {
                    if line.is_empty() {
                        self.buf.push_str(">\n");
                    } else {
                        self.buf.push_str("> ");
                        self.buf.push_str(line);
                        self.buf.push('\n');
                    }
                }
                self.recycle(inner);
            }

            Node::CodeBlock { language, code, .. } => {
                let code = &*escape::lf_line_endings(code);
                let fence = escape::code_fence(code);
                self.buf.push_str(&fence);
                if let Some(lang) = language {
                    self.buf.push_str(&escape::info_string(lang));
                }
                self.buf.push('\n');
                self.buf.push_str(code);
                if !code.ends_with('\n') {
                    self.buf.push('\n');
                }
                self.buf.push_str(&fence);
                self.buf.push('\n');
            }

            Node::Table {
                alignments,
                headers,
                rows,
                ..
            } => {
                self.render_table(alignments, headers, rows);
            }

            Node::ThematicBreak => {
                self.buf.push_str("---\n");
            }

            Node::DefinitionList { items, .. } => self.render_definition_list(items),

            Node::Figure {
                children, caption, ..
            } => {
                self.render_nodes(children, depth);
                if let Some(caption) = caption {
                    self.buf.push('\n');
                    let start = self.buf.len();
                    self.render_inline_node(&Node::Italic {
                        children: caption.clone(),
                    });
                    trim_trailing_inline(&mut self.buf, start);
                    self.buf.push('\n');
                }
            }

            // TeX is untrusted page content and plain GFM has no math syntax,
            // so math renders as code: a ```math fence (GitHub renders it as
            // math), inert everywhere else.
            Node::MathBlock { tex, .. } => {
                let tex = tex.trim();
                if !tex.is_empty() {
                    self.render_node(
                        &Node::CodeBlock {
                            language: Some("math".into()),
                            code: tex.into(),
                            source: None,
                        },
                        depth,
                    );
                }
            }

            Node::FootnoteDefinition {
                label, children, ..
            } => {
                let mut inner = self.render_blocks(children, depth);
                close_container_body(&mut inner);
                self.buf.push_str("[^");
                self.buf.push_str(&footnote_label(label));
                self.buf.push_str("]:");
                // A blank line prevents readers without footnote support from
                // treating the body as a reference-link destination (S17).
                self.buf.push_str("\n\n");
                push_hanging(&mut self.buf, &inner, "    ", "    ");
                self.recycle(inner);
            }

            // Inline nodes rendered at block level get wrapped in a line
            Node::Text(_)
            | Node::Bold { .. }
            | Node::Italic { .. }
            | Node::Strikethrough { .. }
            | Node::InlineCode(_)
            | Node::Link { .. }
            | Node::Image { .. }
            | Node::LineBreak
            | Node::FootnoteReference { .. }
            | Node::Math { .. } => {
                self.render_inline_node(node);
            }
        }
    }

    /// Use GFM lists for definitions so nested blocks stay structured in readers
    /// without the definition-list extension (S17).
    fn render_definition_list(&mut self, items: &[DefinitionItem]) {
        for (i, item) in items.iter().enumerate() {
            if self.over_limit() {
                return;
            }
            if i > 0 {
                self.buf.push('\n');
            }
            let start = self.buf.len();
            self.line_start = true;
            self.render_inline(&item.term);
            trim_trailing_inline(&mut self.buf, start);
            self.buf.push_str("\n\n");
            self.render_list(
                false,
                None,
                item.definitions.iter().map(|def| (None, def.as_slice())),
            );
        }
    }

    /// Render a list. Each item body is rendered on its own and indented by
    /// the marker width, so nested blocks stay inside the item for any marker.
    fn render_list<'a>(
        &mut self,
        ordered: bool,
        start: Option<u64>,
        items: impl IntoIterator<Item = (Option<bool>, &'a [Node])>,
    ) {
        let start_num = start.unwrap_or(1);
        for (i, (checked, children)) in items.into_iter().enumerate() {
            if self.over_limit() {
                return;
            }
            let body = {
                let mut sub = self.sub();
                sub.render_item_children(children);
                self.finish(sub)
            };
            let mut lines = body.lines();
            let marker_start = self.buf.len();
            if ordered {
                use std::fmt::Write as _;
                let _ = write!(self.buf, "{}. ", start_num.saturating_add(i as u64));
            } else {
                self.buf.push_str("- ");
            }
            // Marker width: at most 22 bytes (`u64::MAX. `).
            let pad = &PAD[..self.buf.len() - marker_start];
            match checked {
                Some(true) => self.buf.push_str("[x] "),
                Some(false) => self.buf.push_str("[ ] "),
                None => {}
            }
            if checked.is_some() {
                // The checkbox is a paragraph; a following block needs its own line.
                self.buf.push('\n');
                self.buf.push_str(pad);
            }
            self.buf.push_str(lines.next().unwrap_or(""));
            self.buf.push('\n');
            for line in lines {
                if !line.is_empty() {
                    self.buf.push_str(pad);
                }
                self.buf.push_str(line);
                self.buf.push('\n');
            }
            self.recycle(body);
        }
    }

    /// Keep nested lists tight only when their rendered first item can interrupt
    /// the preceding paragraph; empty items require a blank line (S17).
    fn render_item_children(&mut self, nodes: &[Node]) {
        let mut run_start = 0;
        for (i, node) in nodes.iter().enumerate() {
            if self.over_limit() {
                return;
            }
            let block = node.is_block();
            let tight = i > 0
                && (matches!(nodes[i - 1], Node::Paragraph { .. } | Node::Heading { .. })
                    || nodes[i - 1].is_inline());
            let candidate = matches!(
                node,
                Node::List { ordered: false, .. }
                    | Node::List {
                        ordered: true,
                        start: None | Some(1),
                        ..
                    }
            );
            let list_body = if tight && candidate {
                // Inspect actual output: empty paragraphs/inline nodes can leave
                // the first marker empty. Render once to avoid recursive rework.
                let mut sub = self.sub();
                sub.max_output = self.max_output.saturating_sub(self.buf.len());
                sub.render_node(node, 0);
                sub.over_limit();
                let body = self.finish(sub);
                if self.tripped.is_some() {
                    return;
                }
                Some(body)
            } else {
                None
            };
            let interrupts = list_body.as_ref().is_some_and(|body| {
                body.lines()
                    .next()
                    .and_then(|line| line.split_once(' '))
                    .is_some_and(|(_, content)| !content.is_empty())
            });
            if i > 0 && (block || nodes[i - 1].is_block()) {
                if !self.buf.ends_with('\n') {
                    self.buf.push('\n');
                }
                if !interrupts {
                    self.buf.push('\n');
                }
            }
            if !block && (self.buf.is_empty() || self.buf.ends_with('\n')) {
                self.line_start = true;
            }
            if starts_inline_run(nodes, i) {
                run_start = self.buf.len();
            }
            if let Some(body) = list_body {
                self.buf.push_str(&body);
                self.recycle(body);
            } else {
                self.render_node(node, 0);
            }
            if ends_inline_run(nodes, i) {
                trim_trailing_inline(&mut self.buf, run_start);
            }
        }
    }

    /// Render inline content.
    fn render_inline(&mut self, nodes: &[Node]) {
        for node in nodes {
            self.render_inline_node(node);
        }
    }

    /// Render inline content without allowing it to close its enclosing syntax.
    fn render_inline_single_line(&mut self, nodes: &[Node]) {
        let previous = self.single_line;
        self.single_line = true;
        self.render_inline(nodes);
        self.single_line = previous;
    }

    /// Render a single inline node.
    fn render_inline_node(&mut self, node: &Node) {
        match node {
            Node::Text(t) => {
                let pos = if self.line_start {
                    Position::LineStart
                } else {
                    Position::Inline
                };
                // A footnote reference followed by a new text node beginning
                // with `(` or `:` could create an inline link or a reference
                // definition in readers without footnote support.
                if self.buf.ends_with(']') && t.starts_with(['(', ':']) {
                    self.buf.push('\\');
                }
                self.line_start = escape::push_text(&mut self.buf, t, pos);
            }
            Node::Bold { children } => self.render_wrapped("**", WRAP_BOLD, children),
            Node::Italic { children } => self.render_wrapped("*", WRAP_ITALIC, children),
            Node::Strikethrough { children } => {
                self.render_wrapped("~~", WRAP_STRIKETHROUGH, children);
            }
            Node::InlineCode(code) => self.push_code_span(code),
            Node::Link {
                url,
                title,
                children,
            } => match escape::safe_destination(url, UrlKind::Link).filter(|_| !self.in_link) {
                Some(mut dest) => {
                    if self.in_table {
                        dest = dest.replace('|', "%7C");
                    }
                    self.buf.push('[');
                    self.line_start = false;
                    self.in_link = true;
                    self.render_inline_single_line(children);
                    self.in_link = false;
                    self.buf.push_str("](");
                    self.buf.push_str(&dest);
                    if let Some(t) = title {
                        self.buf.push_str(" \"");
                        self.buf.push_str(&escape::link_title(t));
                        self.buf.push('"');
                    }
                    self.buf.push(')');
                }
                // Disallowed scheme or nested link: keep the text, drop the link.
                None => self.render_inline_single_line(children),
            },
            Node::Image { src, alt } => match escape::safe_destination(src, UrlKind::Image) {
                Some(mut dest) => {
                    if self.in_table {
                        dest = dest.replace('|', "%7C");
                    }
                    self.buf.push_str("![");
                    escape::push_text(&mut self.buf, alt, Position::Inline);
                    self.buf.push_str("](");
                    self.buf.push_str(&dest);
                    self.buf.push(')');
                    self.line_start = false;
                }
                None => {
                    let pos = if self.line_start {
                        Position::LineStart
                    } else {
                        Position::Inline
                    };
                    self.line_start = escape::push_text(&mut self.buf, alt, pos);
                }
            },
            // A break on an empty line would make a blank line and end the
            // paragraph (and any open link) early.
            Node::LineBreak if self.line_start => {}
            Node::LineBreak => {
                if self.in_table || self.single_line {
                    self.buf.push(' ');
                    self.line_start = false;
                } else {
                    self.buf.push_str("  \n");
                    self.line_start = true;
                }
            }
            // GitHub's $`tex`$ form: math there, a code span elsewhere.
            Node::Math { tex } => {
                let tex = tex.trim();
                if !tex.is_empty() {
                    self.buf.push('$');
                    self.push_code_span(tex);
                    self.buf.push('$');
                    self.line_start = false;
                }
            }
            Node::FootnoteReference { label } => {
                self.buf.push_str("[^");
                self.buf.push_str(&footnote_label(label));
                self.buf.push(']');
                self.line_start = false;
            }
            // Block nodes inside inline content (table cells, headings, link
            // text): flatten to one line so they cannot break the enclosing block.
            other => self.render_block_inline(other),
        }
    }

    /// Inline code (also math and flattened code blocks). Block parsing and
    /// reference-label scans read link text raw, so a `]` inside a code span
    /// there can close a label: `[`a]:`](u)` at a paragraph start becomes a
    /// definition, and a later `[x][`a]...` re-pairs backticks and exposes HTML
    /// (S17). Inside link text, code with a bracket is written as escaped text.
    fn push_code_span(&mut self, code: &str) {
        if self.in_link && code.contains(['[', ']']) {
            let flat: String = code
                .chars()
                .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                .collect();
            self.render_inline_node(&Node::Text(flat));
        } else {
            escape::push_code_span(&mut self.buf, code, self.in_table);
            self.line_start = false;
        }
    }

    fn render_wrapped(&mut self, delim: &str, wrapper: u8, children: &[Node]) {
        if self.active_wrappers & wrapper != 0 {
            self.render_inline(children);
            return;
        }
        self.active_wrappers |= wrapper;
        self.buf.push_str(delim);
        self.line_start = false;
        self.render_inline(children);
        self.buf.push_str(delim);
        self.active_wrappers &= !wrapper;
    }

    /// Render a block node as single-line inline content.
    fn render_block_inline(&mut self, node: &Node) {
        let previous_single_line = self.single_line;
        self.single_line = true;
        let sep = |r: &mut Self| {
            // No space right after an opening delimiter (`**`, `~~`, `[`).
            if !r.buf.is_empty() && !r.buf.ends_with([' ', '\n', '*', '~', '[']) {
                r.buf.push(' ');
            }
        };
        match node {
            Node::Heading { children, .. }
            | Node::Paragraph { children, .. }
            | Node::BlockQuote { children, .. }
            | Node::FootnoteDefinition { children, .. } => {
                sep(self);
                self.render_inline(children);
            }
            Node::Figure {
                children, caption, ..
            } => {
                sep(self);
                self.render_inline(children);
                if let Some(caption) = caption {
                    sep(self);
                    self.render_inline(caption);
                }
            }
            Node::List { items, .. } => {
                for item in items {
                    sep(self);
                    self.render_inline(&item.children);
                }
            }
            Node::DefinitionList { items, .. } => {
                for item in items {
                    sep(self);
                    self.render_inline(&item.term);
                    for def in &item.definitions {
                        sep(self);
                        self.render_inline(def);
                    }
                }
            }
            Node::CodeBlock { code, .. } => {
                sep(self);
                self.push_code_span(code);
            }
            Node::MathBlock { tex, .. } => {
                sep(self);
                self.render_inline_node(&Node::Math { tex: tex.clone() });
            }
            Node::Table { headers, rows, .. } => {
                for cell in headers.iter().chain(rows.iter().flatten()) {
                    sep(self);
                    self.render_inline(&cell.children);
                }
            }
            Node::ThematicBreak => sep(self),
            inline => self.render_inline_node(inline),
        }
        self.single_line = previous_single_line;
    }

    /// Render a GFM table, laying spans out on a grid.
    fn render_table(
        &mut self,
        alignments: &[Alignment],
        headers: &[TableCell],
        rows: &[Vec<TableCell>],
    ) {
        let all_rows: Vec<&[TableCell]> = std::iter::once(headers)
            .chain(rows.iter().map(Vec::as_slice))
            .collect();
        let grid = layout_table(&all_rows, true).unwrap_or_else(|| {
            layout_table(&all_rows, false).expect("span-free layout is within budget")
        });
        let col_count = grid.iter().map(Vec::len).max().unwrap_or(0);
        if col_count == 0 {
            return;
        }
        self.in_table = true;
        self.line_start = false;

        for (r, row) in grid.iter().enumerate() {
            if self.over_limit() {
                return;
            }
            self.buf.push('|');
            for i in 0..col_count {
                self.buf.push(' ');
                if let Some(Some(cells)) = row.get(i) {
                    self.render_inline(cells);
                }
                self.buf.push_str(" |");
            }
            self.buf.push('\n');

            if r == 0 {
                self.buf.push('|');
                for i in 0..col_count {
                    self.buf
                        .push_str(match alignments.get(i).copied().unwrap_or_default() {
                            Alignment::Left => " :--- |",
                            Alignment::Center => " :---: |",
                            Alignment::Right => " ---: |",
                            _ => " --- |",
                        });
                }
                self.buf.push('\n');
            }
        }
        self.in_table = false;
    }
}

/// Grid slot: `Some(content)` at a cell's top-left, `None` where covered or empty.
type GridRow<'a> = Vec<Option<&'a [Node]>>;

/// Place cells on a grid honouring `colspan`/`rowspan` when `spans` is set.
///
/// Returns `None` when the grid would exceed `MAX_TABLE_GRID_CELLS`; the
/// caller then retries with `spans = false`, whose size is bounded by the
/// input (one slot per cell, rows padded at render time).
fn layout_table<'a>(rows: &[&'a [TableCell]], spans: bool) -> Option<Vec<GridRow<'a>>> {
    let mut grid: Vec<GridRow<'a>> = Vec::with_capacity(rows.len());
    // Remaining rows each column stays covered by a rowspan from above.
    let mut pending: Vec<usize> = Vec::new();
    let mut width = 0usize;
    for row in rows {
        let busy: Vec<bool> = pending.iter().map(|&p| p > 0).collect();
        for p in pending.iter_mut() {
            *p = p.saturating_sub(1);
        }
        let mut out: GridRow<'a> = Vec::with_capacity(row.len());
        let mut col = 0usize;
        for cell in row.iter() {
            while busy.get(col).copied().unwrap_or(false) {
                col += 1;
            }
            let (cs, rs) = if spans {
                (
                    (cell.colspan as usize).clamp(1, MAX_COLSPAN),
                    (cell.rowspan as usize).clamp(1, MAX_ROWSPAN),
                )
            } else {
                (1, 1)
            };
            let end = col + cs;
            if spans && end.saturating_mul(grid.len() + 1) > MAX_TABLE_GRID_CELLS {
                return None;
            }
            if out.len() < end {
                out.resize(end, None);
            }
            out[col] = Some(cell.children.as_slice());
            if rs > 1 {
                if pending.len() < end {
                    pending.resize(end, 0);
                }
                for p in &mut pending[col..end] {
                    *p = rs - 1;
                }
            }
            col = end;
        }
        width = width.max(out.len()).max(pending.len());
        if spans && width.saturating_mul(grid.len() + 1) > MAX_TABLE_GRID_CELLS {
            return None;
        }
        grid.push(out);
    }
    Some(grid)
}

/// Append `inner` with `first` before its first line and `rest` before the
/// other non-blank lines (hanging indent for footnotes / definitions).
fn push_hanging(buf: &mut String, inner: &str, first: &str, rest: &str) {
    let mut lines = inner.lines();
    if let Some(line) = lines.next() {
        buf.push_str(first);
        buf.push_str(line);
    }
    buf.push('\n');
    for line in lines {
        if !line.is_empty() {
            buf.push_str(rest);
            buf.push_str(line);
        }
        buf.push('\n');
    }
}

/// Footnote labels are emitted inside `[^...]`: keep `[A-Za-z0-9_.-]`, map
/// everything else to `-` so a label cannot close the bracket or break the line.
fn footnote_label(label: &str) -> String {
    let out: String = label
        .trim()
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if out.is_empty() { "note".into() } else { out }
}

impl Default for MarkdownRenderer {
    fn default() -> Self {
        Self::new()
    }
}

fn output_error(max: usize) -> crate::Error {
    crate::limits::LimitExceeded::new(
        crate::limits::LimitKind::MaxOutputSize,
        format!("output exceeds max_output_size {max}"),
    )
    .into()
}

/// Make a blockquote or footnote body safe to close: drop empty list items at
/// its end and escape a checkbox there that has no text.
///
/// pulldown-cmark (0.13) misreads such an item in a loose list: when the
/// container closes it also closes the list item around it, so later blocks and
/// their fences leave that item (S17). Empty items hold no content, and the
/// checkbox still reads `[x]`. The check on rendered lines is exact because text
/// that looks like a marker is escaped and code always ends with its fence.
fn close_container_body(body: &mut String) {
    loop {
        body.truncate(body.trim_end_matches('\n').len());
        let start = body.rfind('\n').map_or(0, |i| i + 1);
        let line = &body[start..];
        if line.is_empty() {
            break;
        }
        if is_marker_run(line) {
            body.truncate(start);
            continue;
        }
        let markers = line.strip_suffix("[x]").or(line.strip_suffix("[ ]"));
        if let Some(markers) = markers.filter(|m| is_marker_run(m)) {
            body.insert(start + markers.len(), '\\');
        }
        break;
    }
}

fn is_marker_run(line: &str) -> bool {
    line.split_whitespace().all(is_list_marker)
}

fn is_list_marker(word: &str) -> bool {
    word == "-"
        || word
            .strip_suffix('.')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// `nodes[i]` is the first node of a run of loose inline nodes between blocks.
fn starts_inline_run(nodes: &[Node], i: usize) -> bool {
    !nodes[i].is_block() && (i == 0 || nodes[i - 1].is_block())
}

/// `nodes[i]` is the last node of a run of loose inline nodes between blocks.
fn ends_inline_run(nodes: &[Node], i: usize) -> bool {
    !nodes[i].is_block() && nodes.get(i + 1).is_none_or(Node::is_block)
}

/// Trim leading and trailing whitespace from inline content rendered since `start`.
fn trim_trailing_inline(buf: &mut String, start: usize) {
    // Trim trailing spaces
    while buf.len() > start && buf.ends_with(' ') {
        buf.pop();
    }
    // Trim leading spaces after start
    let content = &buf[start..];
    let trimmed_start = content.len() - content.trim_start().len();
    if trimmed_start > 0 {
        buf.drain(start..start + trimmed_start);
    }
}

/// Normalize output: collapse multiple blank lines, preserve hard breaks (two trailing spaces).
/// Spaces for list continuation lines.
const PAD: &str = "                        ";

fn normalize_output(s: &str) -> String {
    let mut result = String::new();
    normalize_into(&mut result, s);
    result
}

/// [`normalize_output`] into `result` (cleared first).
fn normalize_into(result: &mut String, s: &str) {
    result.clear();
    result.reserve(s.len());
    let mut blank_count = 0;

    for line in s.lines() {
        // Preserve markdown hard break (line ending in two+ spaces with content)
        let core = line.trim_end();
        if core.is_empty() {
            blank_count += 1;
            if blank_count <= 1 {
                result.push('\n');
            }
        } else {
            blank_count = 0;
            result.push_str(core);
            if line.ends_with("  ") {
                result.push_str("  ");
            }
            result.push('\n');
        }
    }

    // Trim leading/trailing blank lines
    // Trim in place: drop leading newlines, keep exactly one trailing.
    let lead = result.len() - result.trim_start_matches('\n').len();
    result.drain(..lead);
    result.truncate(result.trim_end_matches('\n').len());
    if !result.is_empty() {
        result.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_output() {
        assert_eq!(normalize_output("a\n\n\n\nb\n"), "a\n\nb\n");
        assert_eq!(normalize_output("\n\na\n\n"), "a\n");
        assert_eq!(normalize_output(""), "");
        assert_eq!(normalize_output("  \n  \n"), "");
        // Hard break preserved
        assert_eq!(normalize_output("a  \nb\n"), "a  \nb\n");
    }

    #[test]
    fn math_rendering() {
        let doc = Document::new(vec![
            Node::paragraph(vec![
                Node::Text("Euler ".into()),
                Node::Math {
                    tex: "e^{i\\pi}".into(),
                },
            ]),
            Node::MathBlock {
                tex: "a\n\nb $$ c".into(),
                source: None,
            },
        ]);
        assert_eq!(
            MarkdownRenderer::new().render(&doc),
            "Euler $`e^{i\\pi}`$\n\n```math\na\n\nb $$ c\n```\n"
        );
    }

    #[test]
    fn test_footnote_label() {
        assert_eq!(footnote_label("1"), "1");
        assert_eq!(footnote_label("a]b\n[c"), "a-b--c");
        assert_eq!(footnote_label("  "), "note");
    }
}
