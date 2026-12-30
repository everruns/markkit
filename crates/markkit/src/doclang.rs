//! DocLang (`.dclg`) → IR.
//!
//! DocLang is the open XML document markup of the LF AI & Data DocLang working
//! group (spec: github.com/doclang-project/doclang). Producers are mostly
//! vision-language models (Granite Docling), so input is untrusted twice over.
//!
//! Decisions:
//! - Behind the `doclang` feature (quick-xml only). Reuses the bounded XML tree
//!   (`xml`): depth (`max_nesting_depth`), node count and deadline are enforced
//!   while building; DTDs are ignored and entities other than the predefined
//!   ones and character references are dropped, never expanded (spec Annex E).
//! - DocLang maps onto existing IR nodes; no DocLang-specific IR. Unmapped
//!   detail (geometry, labels, custom metadata) is dropped, as for other formats.
//! - Lenient reading: the root must be `<doclang>`, but unknown elements are read
//!   through (their children are kept), and a `version` outside 0.x only warns.
//!   Element names are matched by local name, like every XML format here.
//! - Element head (`label`, `thread`, `xref`, `href`, `layer`, `location`,
//!   `caption`, `description`, `summary`, `custom`) is never body text. Captions
//!   become the caption of a [`Node::Figure`] around pictures, tables, code and
//!   formulas; `description` is a picture's alt text; `head`/`meta`/`custom` are
//!   skipped whole (custom vocabularies never reach the output).
//! - Furniture is skipped: `page_header`, `page_footer` and any element whose
//!   `layer` is `furniture` or `background` (Docling's Markdown export does the same).
//! - Whitespace follows spec "Content encoding and whitespace handling": runs
//!   collapse to one space across inline tags, text blocks are trimmed, and
//!   `<content>` is literal.
//! - `text`, `code`, `formula` are blocks in a flow (document, group, list item,
//!   cell) and inline inside a text block. `<text><href/>…</text>` is a link,
//!   kept only with `preserve_links`; `picture/src` becomes an image only with
//!   `preserve_images`. URLs are not resolved or fetched; the renderer drops
//!   unsafe schemes.
//! - Lists: `ldiv` starts an item; ordered when `class="ordered"`, start from
//!   the first numeric marker, `checkbox` in a marker makes a task item.
//! - Tables (`table`, `index`, `picture/tabular`): OTSL tokens; `lcel`/`ucel`
//!   grow the owner cell's colspan/rowspan, `xcel` is covered. The first row is
//!   the header when it has a `ched`/`corn` cell. Rows and columns are capped by
//!   `max_sheet_rows` / `max_sheet_cols` (`truncated_table` warning). Cells are
//!   inline: block content inside a cell is joined with line breaks.
//! - Fragments split across pages (`thread` with the same `thread_id`) are
//!   merged when they are adjacent once furniture and page breaks are skipped:
//!   paragraphs join with a space, lists append items, tables append rows.
//! - `footnote` is plain paragraphs (DocLang has no footnote references);
//!   an empty `redaction` reads `(redacted)`.
//! - Tracks become one paragraph per cue: `[start–end]`, **voice**: transcript.
//! - Provenance (`track_sources`): top-level blocks get `Source::index` (the
//!   0-based body element) and, when the document has `page_break`s, `page`.

use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::{Warning, WarningCode};
use crate::ir::{Document, ListItem, Node, Source, TableCell};
use crate::limits::{Budget, LimitExceeded};
use crate::xml::{self, Element, XNode, XmlError};

pub(crate) struct DoclangOutput {
    pub doc: Document,
    pub title: Option<String>,
    pub warnings: Vec<Warning>,
    pub pages: Option<usize>,
    pub paragraphs: usize,
    pub tables: usize,
}

/// Element-head roles: properties of their parent, never body content.
fn is_head(role: &str) -> bool {
    matches!(
        role,
        "label"
            | "thread"
            | "xref"
            | "href"
            | "layer"
            | "location"
            | "caption"
            | "description"
            | "summary"
            | "custom"
            | "head"
            | "meta"
            | "default_resolution"
            | "src"
    )
}

fn is_time(role: &str) -> Option<u8> {
    match role {
        "hours" => Some(3),
        "minutes" => Some(2),
        "seconds" => Some(1),
        "msecs" => Some(0),
        _ => None,
    }
}

fn is_furniture(e: &Element) -> bool {
    matches!(&*e.name, "page_header" | "page_footer")
        || e.child("layer")
            .and_then(|l| l.attr("value"))
            .is_some_and(|v| matches!(v, "furniture" | "background"))
}

fn thread_id(e: &Element) -> Option<&str> {
    e.child("thread").and_then(|t| t.attr("thread_id"))
}

/// Inline formatting wrappers that keep their children.
fn is_inline_wrapper(role: &str) -> bool {
    matches!(
        role,
        "bold"
            | "italic"
            | "strikethrough"
            | "underline"
            | "superscript"
            | "subscript"
            | "handwriting"
            | "rtl"
            | "redaction"
            | "checkbox"
            | "content"
            | "marker"
            | "voice"
            | "key"
            | "value"
            | "hint"
    )
}

struct Ctx<'a> {
    config: &'a MarkkitBuilder,
    budget: &'a Budget,
    /// The last emitted character in the current text block was whitespace
    /// (or the block just started): collapse the next whitespace run.
    space: bool,
    paragraphs: usize,
    tables: usize,
    truncated_tables: usize,
}

impl Ctx<'_> {
    // ---- inline ----------------------------------------------------------

    fn push_text(&mut self, s: &str, out: &mut Vec<Node>) {
        let mut buf = String::new();
        for c in s.chars() {
            if matches!(c, ' ' | '\t' | '\r' | '\n') {
                if !self.space {
                    buf.push(' ');
                    self.space = true;
                }
            } else if c.is_control() {
                // THREAT[T7]: terminal escapes and other controls never reach output.
            } else {
                buf.push(c);
                self.space = false;
            }
        }
        push_str(out, buf);
    }

    /// Inline content of `children` (head elements skipped).
    fn inline(&mut self, children: &[XNode], out: &mut Vec<Node>) {
        for c in children {
            match c {
                XNode::Text(t) => self.push_text(t, out),
                XNode::Element(e) => self.inline_element(e, out),
            }
        }
    }

    fn inline_element(&mut self, e: &Element, out: &mut Vec<Node>) {
        let role = &*e.name;
        if is_head(role) || is_time(role).is_some() || matches!(role, "ldiv" | "bdiv" | "nl") {
            return;
        }
        if is_furniture(e) {
            return;
        }
        let mut kids = Vec::new();
        match role {
            "content" => {
                push_str(out, literal(&e.text()));
                self.space = false;
            }
            "checkbox" => {
                let checked = e.attr("class") == Some("selected");
                self.push_text(if checked { "[x]" } else { "[ ]" }, out);
            }
            "redaction" => {
                self.inline(&e.children, &mut kids);
                if plain(&kids).trim().is_empty() {
                    self.push_text("(redacted)", out);
                } else {
                    out.extend(kids);
                }
            }
            "code" => {
                let code = self.code_text(e);
                if !code.is_empty() {
                    out.push(Node::InlineCode(code));
                    self.space = false;
                }
            }
            "formula" => {
                let tex = self.code_text(e);
                if !tex.is_empty() {
                    out.push(Node::Math { tex });
                    self.space = false;
                }
            }
            "picture" => {
                if let Some(img) = self.image(e) {
                    out.push(img);
                    self.space = false;
                }
            }
            "bold" | "italic" | "strikethrough" => {
                self.inline(&e.children, &mut kids);
                out.extend(wrap(role, kids));
            }
            _ => {
                // `text` (maybe a link), other wrappers, unknown and block
                // elements met inside a text block: keep their inline content.
                self.inline(&e.children, &mut kids);
                match e.child("href").and_then(|h| h.attr("uri")) {
                    Some(uri) if self.config.preserve_links && !kids.is_empty() => {
                        let (lead, mid, trail) = split_edges(kids);
                        out.extend(lead);
                        if !mid.is_empty() {
                            out.push(Node::Link {
                                url: uri.trim().to_string(),
                                title: None,
                                children: mid,
                            });
                        }
                        out.extend(trail);
                    }
                    _ => out.extend(kids),
                }
            }
        }
    }

    /// Code or TeX: literal `<content>` and CDATA, otherwise collapsed text.
    fn code_text(&mut self, e: &Element) -> String {
        let body: Vec<&XNode> = e
            .children
            .iter()
            .filter(|c| !matches!(c, XNode::Element(x) if is_head(&x.name)))
            .collect();
        if body
            .iter()
            .any(|c| matches!(c, XNode::Element(x) if x.name == "content"))
        {
            let mut out = String::new();
            for c in body {
                match c {
                    XNode::Element(x) if x.name == "content" => out.push_str(&literal(&x.text())),
                    XNode::Element(x) => out.push_str(collapse(&x.text()).trim()),
                    XNode::Text(t) => out.push_str(collapse(t).trim()),
                }
            }
            return out.trim_matches('\n').to_string();
        }
        let mut text = String::new();
        for c in body {
            match c {
                XNode::Element(x) => text.push_str(&x.text()),
                XNode::Text(t) => text.push_str(t),
            }
        }
        collapse(&text).trim().to_string()
    }

    fn image(&mut self, e: &Element) -> Option<Node> {
        if !self.config.preserve_images {
            return None;
        }
        let src = e.child("src")?.attr("uri")?.trim();
        if src.is_empty() {
            return None;
        }
        let alt = e
            .child("description")
            .map(|d| collapse(&d.text()).trim().to_string())
            .unwrap_or_default();
        Some(Node::Image {
            src: src.to_string(),
            alt,
        })
    }

    /// A text block: inline content, trimmed and tidied.
    fn text_block(&mut self, children: &[XNode]) -> Vec<Node> {
        let saved = self.space;
        self.space = true;
        let mut out = Vec::new();
        self.inline(children, &mut out);
        self.space = saved;
        tidy(out)
    }

    fn captions(&mut self, e: &Element) -> Option<Vec<Node>> {
        let mut out: Vec<Node> = Vec::new();
        for c in e.elements().filter(|c| c.name == "caption") {
            let kids = self.text_block(&c.children);
            if kids.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(Node::Text(" ".into()));
            }
            out.extend(kids);
        }
        (!out.is_empty()).then_some(out)
    }

    // ---- blocks ----------------------------------------------------------

    /// Mixed flow: raw text and inline elements gather into paragraphs, block
    /// elements are emitted in order. `in_text`: the flow is a text block's body,
    /// so `text`/`code`/`formula` are inline there.
    fn flow(&mut self, children: &[&XNode], in_text: bool) -> Result<Vec<Node>, Error> {
        let mut out: Vec<Node> = Vec::new();
        let mut run: Vec<Node> = Vec::new();
        let mut prev_thread: Option<(String, usize)> = None;
        self.space = true;
        for &c in children {
            let e = match c {
                XNode::Text(t) => {
                    self.push_text(t, &mut run);
                    continue;
                }
                XNode::Element(e) => e,
            };
            let role = &*e.name;
            let inline =
                is_inline_wrapper(role) || (in_text && matches!(role, "text" | "code" | "formula"));
            if inline || is_head(role) {
                self.inline_element(e, &mut run);
                continue;
            }
            if is_furniture(e) || role == "page_break" {
                continue;
            }
            self.flush(&mut run, &mut out);
            self.budget.check_time()?;
            let blocks = self.block(e)?;
            let thread = thread_id(e).map(str::to_string);
            for b in blocks {
                if let (Some(t), Some((pt, idx))) = (&thread, &prev_thread)
                    && t == pt
                    && *idx + 1 == out.len()
                    && merge(&mut out[*idx], &b)
                {
                    continue;
                }
                out.push(b);
            }
            prev_thread = thread.map(|t| (t, out.len().saturating_sub(1)));
            self.space = true;
        }
        self.flush(&mut run, &mut out);
        Ok(out)
    }

    fn flush(&mut self, run: &mut Vec<Node>, out: &mut Vec<Node>) {
        let kids = tidy(std::mem::take(run));
        if !kids.is_empty() {
            self.paragraphs += 1;
            out.push(Node::paragraph(kids));
        }
        self.space = true;
    }

    fn block(&mut self, e: &Element) -> Result<Vec<Node>, Error> {
        let role = &*e.name;
        let mut nodes = match role {
            "text" if self.config.preserve_links && e.child("href").is_some() => {
                let saved = self.space;
                self.space = true;
                let mut run = Vec::new();
                self.inline_element(e, &mut run);
                self.space = saved;
                let kids = tidy(run);
                if kids.is_empty() {
                    vec![]
                } else {
                    self.paragraphs += 1;
                    vec![Node::paragraph(kids)]
                }
            }
            "text" | "chapter" => self.flow(&refs(&e.children), true)?,
            "heading" | "field_heading" => {
                let kids = self.text_block(&e.children);
                if kids.is_empty() {
                    vec![]
                } else {
                    self.paragraphs += 1;
                    let level = e
                        .attr("level")
                        .and_then(|l| l.trim().parse::<u8>().ok())
                        .unwrap_or(1);
                    vec![Node::heading(level, kids)]
                }
            }
            "code" => {
                let code = self.code_text(e);
                if code.is_empty() {
                    vec![]
                } else {
                    let language = e
                        .child("label")
                        .and_then(|l| l.attr("value"))
                        .map(|v| v.trim().to_ascii_lowercase())
                        .filter(|v| !v.is_empty() && v != "undefined");
                    vec![Node::CodeBlock {
                        language,
                        code,
                        source: None,
                    }]
                }
            }
            "formula" => {
                let tex = self.code_text(e);
                if tex.is_empty() {
                    vec![]
                } else {
                    vec![Node::MathBlock { tex, source: None }]
                }
            }
            "list" => self.list(e)?.into_iter().collect(),
            "table" | "index" | "tabular" => self.table(e)?.into_iter().collect(),
            "picture" => return self.picture(e),
            // A printed footnote has no linkable reference: plain blocks.
            "footnote" => self.flow(&refs(&e.children), false)?,
            "field_item" => self.field_item(e)?,
            "track" => self.track(e)?,
            // doclang, group, surface, field_region, cover, frame and unknown
            // elements: read through.
            _ => self.flow(&refs(&e.children), false)?,
        };
        if let Some(caption) = self.captions(e) {
            if matches!(role, "table" | "index" | "code" | "formula" | "list") && !nodes.is_empty()
            {
                nodes = vec![Node::Figure {
                    children: nodes,
                    caption: Some(caption),
                    source: None,
                }];
            } else {
                self.paragraphs += 1;
                nodes.insert(0, Node::paragraph(caption));
            }
        }
        Ok(nodes)
    }

    fn picture(&mut self, e: &Element) -> Result<Vec<Node>, Error> {
        let mut children = Vec::new();
        if let Some(img) = self.image(e) {
            children.push(img);
        }
        children.extend(self.flow(&refs(&e.children), false)?);
        let caption = self.captions(e);
        if children.is_empty() && caption.is_none() {
            return Ok(vec![]);
        }
        Ok(vec![Node::Figure {
            children,
            caption,
            source: None,
        }])
    }

    fn list(&mut self, e: &Element) -> Result<Option<Node>, Error> {
        let mut items: Vec<ListItem> = Vec::new();
        let mut body: Vec<&XNode> = Vec::new();
        let mut current: Option<Option<bool>> = None;
        let mut start: Option<u64> = None;
        let ordered = e.attr("class") == Some("ordered");
        let finish = |ctx: &mut Self,
                      checked: Option<bool>,
                      body: &mut Vec<&XNode>,
                      items: &mut Vec<ListItem>|
         -> Result<(), Error> {
            let children = ctx.flow(body, false)?;
            body.clear();
            let mut item = ListItem::new(children);
            item.checked = checked;
            items.push(item);
            Ok(())
        };
        for c in e.children.iter() {
            if let XNode::Element(x) = c {
                if is_head(&x.name) {
                    continue;
                }
                if x.name == "ldiv" {
                    if let Some(checked) = current.take() {
                        finish(self, checked, &mut body, &mut items)?;
                    }
                    let marker = x.child("marker");
                    let checked = marker
                        .and_then(|m| m.find("checkbox"))
                        .map(|c| c.attr("class") == Some("selected"));
                    if ordered && start.is_none() && items.is_empty() {
                        start = marker.and_then(|m| {
                            collapse(&m.text())
                                .trim()
                                .trim_end_matches(['.', ')'])
                                .parse()
                                .ok()
                        });
                    }
                    current = Some(checked);
                    continue;
                }
            }
            if current.is_some() {
                body.push(c);
            }
        }
        if let Some(checked) = current.take() {
            finish(self, checked, &mut body, &mut items)?;
        }
        items.retain(|i| !i.children.is_empty() || i.checked.is_some());
        if items.is_empty() {
            return Ok(None);
        }
        self.paragraphs += items.len();
        Ok(Some(Node::List {
            ordered,
            start: if ordered { start } else { None },
            items,
            source: None,
        }))
    }

    fn table(&mut self, e: &Element) -> Result<Option<Node>, Error> {
        let max_rows = self.config.limits.max_sheet_rows.saturating_add(1).max(1);
        let max_cols = self.config.limits.max_sheet_cols.max(1);
        // cells: (row, col, header, content); grid: owner index per position.
        let mut cells: Vec<(usize, usize, bool, Vec<&XNode>, TableCell)> = Vec::new();
        let mut grid: Vec<Vec<Option<usize>>> = vec![vec![]];
        let mut active: Option<usize> = None;
        let mut truncated = false;
        for c in e.children.iter() {
            if let XNode::Element(x) = c {
                let role = &*x.name;
                if is_head(role) {
                    continue;
                }
                let row = grid.len() - 1;
                let col = grid[row].len();
                let over = row >= max_rows || col >= max_cols;
                match role {
                    "nl" => {
                        if row + 1 >= max_rows {
                            truncated |= true;
                        }
                        grid.push(vec![]);
                        active = None;
                        continue;
                    }
                    "lcel" | "ucel" | "xcel" => {
                        active = None;
                        if over {
                            truncated = true;
                            continue;
                        }
                        let left = col.checked_sub(1).and_then(|c| grid[row][c]);
                        let up = row
                            .checked_sub(1)
                            .and_then(|r| grid[r].get(col).copied().flatten());
                        let owner = match role {
                            "lcel" => left,
                            "ucel" => up,
                            _ => left.or(up),
                        };
                        if let Some(o) = owner {
                            let (orow, ocol, ..) = cells[o];
                            if role == "lcel" && orow == row {
                                cells[o].4.colspan = cells[o].4.colspan.saturating_add(1);
                            }
                            if role == "ucel" && ocol == col {
                                cells[o].4.rowspan = cells[o].4.rowspan.saturating_add(1);
                            }
                        }
                        grid[row].push(owner);
                        continue;
                    }
                    "fcel" | "ecel" | "ched" | "rhed" | "corn" | "srow" => {
                        if over {
                            truncated = true;
                            active = None;
                            continue;
                        }
                        self.budget.add_nodes(1)?;
                        let id = cells.len();
                        cells.push((
                            row,
                            col,
                            matches!(role, "ched" | "corn"),
                            Vec::new(),
                            TableCell::new(vec![]),
                        ));
                        grid[row].push(Some(id));
                        active = Some(id);
                        continue;
                    }
                    _ => {}
                }
            }
            if let Some(id) = active {
                cells[id].3.push(c);
            }
        }
        if truncated {
            self.truncated_tables += 1;
        }
        let rows_used = grid.iter().filter(|r| !r.is_empty()).count();
        if cells.is_empty() || rows_used == 0 {
            return Ok(None);
        }
        let mut rows: Vec<Vec<TableCell>> = vec![Vec::new(); grid.len()];
        let mut first_header = false;
        for (r, _c, header, body, mut cell) in cells {
            self.budget.check_time()?;
            let blocks = self.flow(&body, false)?;
            cell.children = to_inline(blocks);
            if r == 0 && header {
                first_header = true;
            }
            rows[r].push(cell);
        }
        rows.retain(|r| !r.is_empty());
        let headers = if first_header {
            rows.remove(0)
        } else {
            Vec::new()
        };
        self.tables += 1;
        Ok(Some(Node::Table {
            alignments: Vec::new(),
            headers,
            rows,
            source: None,
        }))
    }

    fn field_item(&mut self, e: &Element) -> Result<Vec<Node>, Error> {
        let simple = e.children.iter().all(|c| match c {
            XNode::Text(t) => t.trim().is_empty(),
            XNode::Element(x) => is_head(&x.name) || matches!(&*x.name, "key" | "value" | "hint"),
        });
        if !simple {
            return self.flow(&refs(&e.children), false);
        }
        let mut line: Vec<Node> = Vec::new();
        let mut values = 0;
        for x in e.elements() {
            let kids = self.text_block(&x.children);
            if kids.is_empty() {
                continue;
            }
            match &*x.name {
                "key" => {
                    if !line.is_empty() {
                        line.push(Node::Text(" ".into()));
                    }
                    line.push(Node::Bold { children: kids });
                }
                "value" => {
                    line.push(Node::Text(if values == 0 { " " } else { "; " }.into()));
                    line.extend(kids);
                    values += 1;
                }
                "hint" => {
                    line.push(Node::Text(" (".into()));
                    line.extend(kids);
                    line.push(Node::Text(")".into()));
                }
                _ => {}
            }
        }
        let line = tidy(line);
        if line.is_empty() {
            return Ok(vec![]);
        }
        self.paragraphs += 1;
        Ok(vec![Node::paragraph(line)])
    }

    fn track(&mut self, e: &Element) -> Result<Vec<Node>, Error> {
        // Split the body into cues at `bdiv`; content before the first (a cover
        // image) is skipped.
        let mut cues: Vec<Vec<&XNode>> = Vec::new();
        for c in e.children.iter() {
            match c {
                XNode::Element(x) if x.name == "bdiv" => cues.push(Vec::new()),
                XNode::Element(x) if is_head(&x.name) => {}
                _ => {
                    if let Some(cue) = cues.last_mut() {
                        cue.push(c);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for cue in cues {
            self.budget.check_time()?;
            // Times: a run of strictly decreasing units; the first run is the
            // start, the second the end.
            let mut times: Vec<[Option<u64>; 4]> = Vec::new();
            let mut last_unit: Option<u8> = None;
            // Turns: (voice, content).
            let mut turns: Vec<(Option<&Element>, Vec<&XNode>)> = vec![(None, Vec::new())];
            for &c in &cue {
                if let XNode::Element(x) = c {
                    if let Some(unit) = is_time(&x.name) {
                        if last_unit.is_none_or(|l| unit >= l) {
                            times.push([None; 4]);
                        }
                        last_unit = Some(unit);
                        if let Some(t) = times.last_mut() {
                            t[unit as usize] = x.attr("value").and_then(|v| v.trim().parse().ok());
                        }
                        continue;
                    }
                    last_unit = None;
                    match &*x.name {
                        "frame" | "audio" | "cover" => continue,
                        "chapter" => {
                            let kids = self.text_block(&x.children);
                            if !kids.is_empty() {
                                self.paragraphs += 1;
                                out.push(Node::paragraph(vec![Node::Bold { children: kids }]));
                            }
                            continue;
                        }
                        "voice" => {
                            turns.push((Some(x), Vec::new()));
                            continue;
                        }
                        _ => {}
                    }
                } else if !is_blank(c) {
                    last_unit = None;
                }
                if let Some(turn) = turns.last_mut() {
                    turn.1.push(c);
                }
            }
            let mut stamp = String::new();
            for (i, t) in times.iter().take(2).enumerate() {
                if i == 1 {
                    stamp.push('–');
                }
                stamp.push_str(&format_time(t));
            }
            let mut first = true;
            for (voice, body) in turns {
                let mut blocks = self.flow(&body, true)?;
                let mut lead = Vec::new();
                if first && !stamp.is_empty() {
                    lead.push(Node::Text(format!("[{stamp}] ")));
                }
                if let Some(v) = voice {
                    let kids = self.text_block(&v.children);
                    if !kids.is_empty() {
                        lead.push(Node::Bold { children: kids });
                        lead.push(Node::Text(": ".into()));
                    }
                }
                if blocks.is_empty() && voice.is_none() {
                    continue;
                }
                first = false;
                if lead.is_empty() {
                    out.extend(blocks);
                    continue;
                }
                match blocks.first_mut() {
                    Some(Node::Paragraph { children, .. }) => {
                        lead.append(children);
                        *children = lead;
                    }
                    _ => {
                        let lead = tidy(lead);
                        if !lead.is_empty() {
                            self.paragraphs += 1;
                            blocks.insert(0, Node::paragraph(lead));
                        }
                    }
                }
                out.extend(blocks);
            }
        }
        Ok(out)
    }
}

fn is_blank(n: &XNode) -> bool {
    matches!(n, XNode::Text(t) if t.trim().is_empty())
}

fn format_time(t: &[Option<u64>; 4]) -> String {
    let [ms, s, m, h] = *t;
    let mut out = String::new();
    if let Some(h) = h {
        out.push_str(&format!("{h}:"));
    }
    out.push_str(&format!("{:02}:{:02}", m.unwrap_or(0), s.unwrap_or(0)));
    if let Some(ms) = ms {
        out.push_str(&format!(".{ms:03}"));
    }
    out
}

fn refs(children: &[XNode]) -> Vec<&XNode> {
    children.iter().collect()
}

fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if matches!(c, ' ' | '\t' | '\r' | '\n') {
            if !space {
                out.push(' ');
            }
            space = true;
        } else if c.is_control() {
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

/// `<content>` text: whitespace kept, other controls dropped.
fn literal(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n'))
        .collect()
}

fn push_str(out: &mut Vec<Node>, s: String) {
    if s.is_empty() {
        return;
    }
    if let Some(Node::Text(prev)) = out.last_mut() {
        prev.push_str(&s);
    } else {
        out.push(Node::Text(s));
    }
}

fn wrap(role: &str, kids: Vec<Node>) -> Vec<Node> {
    let (lead, mid, trail) = split_edges(kids);
    let mut out = lead;
    if !mid.is_empty() {
        out.push(match role {
            "bold" => Node::Bold { children: mid },
            "italic" => Node::Italic { children: mid },
            _ => Node::Strikethrough { children: mid },
        });
    }
    out.extend(trail);
    out
}

/// Move edge whitespace out of `kids`, so `**clear **` becomes `**clear** `.
fn split_edges(mut kids: Vec<Node>) -> (Vec<Node>, Vec<Node>, Vec<Node>) {
    let mut lead = Vec::new();
    let mut trail = Vec::new();
    if let Some(Node::Text(t)) = kids.first_mut() {
        let trimmed = t.trim_start_matches(' ');
        if trimmed.len() != t.len() {
            lead.push(Node::Text(" ".into()));
            *t = trimmed.to_string();
        }
    }
    if let Some(Node::Text(t)) = kids.last_mut() {
        let trimmed = t.trim_end_matches(' ');
        if trimmed.len() != t.len() {
            trail.push(Node::Text(" ".into()));
            *t = trimmed.to_string();
        }
    }
    kids.retain(|n| !matches!(n, Node::Text(t) if t.is_empty()));
    if kids.is_empty() && !lead.is_empty() {
        trail.clear();
    }
    (lead, kids, trail)
}

/// Merge adjacent text, drop empties and trim the block's edges.
fn tidy(nodes: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(nodes.len());
    for n in nodes {
        match n {
            Node::Text(t) => {
                let t = match out.last() {
                    Some(Node::Text(p)) if p.ends_with(' ') => {
                        t.trim_start_matches(' ').to_string()
                    }
                    _ => t,
                };
                push_str(&mut out, t);
            }
            other => out.push(other),
        }
    }
    if let Some(Node::Text(t)) = out.first_mut() {
        *t = t.trim_start().to_string();
    }
    if let Some(Node::Text(t)) = out.last_mut() {
        *t = t.trim_end().to_string();
    }
    out.retain(|n| !matches!(n, Node::Text(t) if t.is_empty()));
    out
}

/// Plain text of inline nodes.
fn plain(nodes: &[Node]) -> String {
    let mut out = String::new();
    for n in nodes {
        match n {
            Node::Text(t) | Node::InlineCode(t) => out.push_str(t),
            Node::Math { tex } => out.push_str(tex),
            Node::Bold { children }
            | Node::Italic { children }
            | Node::Strikethrough { children }
            | Node::Link { children, .. } => out.push_str(&plain(children)),
            _ => {}
        }
    }
    out
}

/// Block content of a table cell as inline nodes.
fn to_inline(blocks: Vec<Node>) -> Vec<Node> {
    let mut out = Vec::new();
    for b in blocks {
        if !out.is_empty() {
            out.push(Node::LineBreak);
        }
        match b {
            Node::Paragraph { children, .. } | Node::Heading { children, .. } => {
                out.extend(children)
            }
            Node::CodeBlock { code, .. } => out.push(Node::InlineCode(code)),
            Node::MathBlock { tex, .. } => out.push(Node::Math { tex }),
            Node::Figure {
                children, caption, ..
            } => {
                let inner = to_inline(children);
                let had = !inner.is_empty();
                out.extend(inner);
                if let Some(c) = caption {
                    if had {
                        out.push(Node::Text(" ".into()));
                    }
                    out.extend(c);
                }
            }
            Node::List { items, .. } => {
                for (i, item) in items.into_iter().enumerate() {
                    if i > 0 {
                        out.push(Node::LineBreak);
                    }
                    out.push(Node::Text("- ".into()));
                    out.extend(to_inline(item.children));
                }
            }
            Node::Table { headers, rows, .. } => {
                let all = std::iter::once(headers).chain(rows);
                let text: Vec<String> = all
                    .filter(|r| !r.is_empty())
                    .map(|r| {
                        r.iter()
                            .map(|c| plain(&c.children))
                            .collect::<Vec<_>>()
                            .join(" | ")
                    })
                    .collect();
                out.push(Node::Text(text.join("; ")));
            }
            Node::FootnoteDefinition { children, .. } => out.extend(to_inline(children)),
            _ => {}
        }
    }
    if matches!(out.last(), Some(Node::LineBreak)) {
        out.pop();
    }
    out
}

/// Append a continuation fragment (same `thread_id`) to the previous block.
fn merge(prev: &mut Node, next: &Node) -> bool {
    match (prev, next) {
        (Node::Paragraph { children, .. }, Node::Paragraph { children: more, .. }) => {
            children.push(Node::Text(" ".into()));
            children.extend(more.iter().cloned());
            true
        }
        (Node::List { items, .. }, Node::List { items: more, .. }) => {
            items.extend(more.iter().cloned());
            true
        }
        (
            Node::Table { headers, rows, .. },
            Node::Table {
                headers: h2,
                rows: more,
                ..
            },
        ) => {
            // A repeated header on the continuation page is dropped.
            if !h2.is_empty() && *h2 != *headers {
                rows.push(h2.clone());
            }
            rows.extend(more.iter().cloned());
            true
        }
        _ => false,
    }
}

fn first_heading(nodes: &[Node]) -> Option<String> {
    nodes.iter().find_map(|n| match n {
        Node::Heading {
            level: 1, children, ..
        } => Some(plain(children).trim().to_string()).filter(|t| !t.is_empty()),
        _ => None,
    })
}

fn xml_err(e: XmlError) -> Error {
    match e {
        XmlError::Limit(m) => Error::ResourceLimit(LimitExceeded::new(m.kind, m.detail)),
        XmlError::Invalid(m) => Error::DoclangExtract(m),
    }
}

pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<DoclangOutput, Error> {
    let tree = xml::parse(bytes, config.limits.nesting_depth(), budget).map_err(xml_err)?;
    let root = tree
        .elements()
        .next()
        .filter(|r| r.name == "doclang")
        .ok_or_else(|| Error::DoclangExtract("root element is not <doclang>".into()))?;
    let mut warnings = Vec::new();
    if let Some(v) = root.attr("version")
        && !v.trim().starts_with("0.")
    {
        warnings.push(Warning::new(
            WarningCode::Other,
            format!("DocLang version {v} is newer than supported (0.x); read as 0.x"),
        ));
    }
    let mut ctx = Ctx {
        config,
        budget,
        space: true,
        paragraphs: 0,
        tables: 0,
        truncated_tables: 0,
    };
    let paged = root.find("page_break").is_some();
    let mut page = 1u32;
    let mut nodes: Vec<Node> = Vec::new();
    // Top-level elements one by one, so provenance can name each.
    let mut pending: Vec<&XNode> = Vec::new();
    let mut index = 0usize;
    let mut prev: Option<(String, usize)> = None;
    for c in root.children.iter() {
        budget.check_time()?;
        let (blocks, thread, src_index) = match c {
            XNode::Text(t) if t.trim().is_empty() => continue,
            XNode::Element(e) if e.name == "page_break" => {
                page = page.saturating_add(1);
                index += 1;
                continue;
            }
            XNode::Element(e) if is_head(&e.name) || is_furniture(e) => {
                index += 1;
                continue;
            }
            XNode::Element(e) => {
                index += 1;
                let blocks = if is_inline_wrapper(&e.name) {
                    pending.push(c);
                    continue;
                } else {
                    if !pending.is_empty() {
                        let loose = ctx.flow(&std::mem::take(&mut pending), false)?;
                        nodes.extend(loose);
                    }
                    ctx.block(e)?
                };
                (blocks, thread_id(e).map(str::to_string), index - 1)
            }
            XNode::Text(_) => {
                pending.push(c);
                continue;
            }
        };
        for mut b in blocks {
            if let (Some(t), Some((pt, idx))) = (&thread, &prev)
                && t == pt
                && *idx + 1 == nodes.len()
                && merge(&mut nodes[*idx], &b)
            {
                continue;
            }
            if config.track_sources {
                b.set_source(Source {
                    index: Some(src_index),
                    page: paged.then_some(page),
                    ..Source::default()
                });
            }
            nodes.push(b);
        }
        prev = thread.map(|t| (t, nodes.len().saturating_sub(1)));
    }
    if !pending.is_empty() {
        let loose = ctx.flow(&pending, false)?;
        nodes.extend(loose);
    }
    if ctx.truncated_tables > 0 {
        warnings.push(Warning::new(
            WarningCode::TruncatedTable,
            format!(
                "{} table(s) truncated to max_sheet_rows / max_sheet_cols",
                ctx.truncated_tables
            ),
        ));
    }
    Ok(DoclangOutput {
        title: first_heading(&nodes),
        doc: Document::new(nodes),
        warnings,
        pages: paged.then_some(page as usize),
        paragraphs: ctx.paragraphs,
        tables: ctx.tables,
    })
}
