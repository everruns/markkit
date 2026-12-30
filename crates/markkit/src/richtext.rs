//! Inline runs, lists and tables shared by the rich-text readers (RTF, DOC).
//!
//! Decisions:
//! - Readers collect formatted text runs ([`Seg`]) per paragraph; this module
//!   turns them into IR (links grouped, edges trimmed, blank runs dropped).
//! - Tables are padded to the widest row, capped at [`MAX_COLUMNS`]; the first
//!   row is the header.

use std::rc::Rc;

use crate::ir::{ListItem, Node, TableCell};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Fmt {
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) strike: bool,
}

pub(crate) struct Seg {
    pub(crate) text: String,
    pub(crate) fmt: Fmt,
    pub(crate) link: Option<Rc<str>>,
    pub(crate) brk: bool,
}

/// Widest table kept; extra cells are dropped.
pub(crate) const MAX_COLUMNS: usize = 256;

pub(crate) struct ListEntry {
    pub(crate) level: u32,
    pub(crate) ordered: bool,
    pub(crate) content: Vec<Node>,
}

pub(crate) fn build_inline(segs: Vec<Seg>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    let mut i = 0;
    while i < segs.len() {
        let link = segs[i].link.clone();
        let mut group = Vec::new();
        while i < segs.len() && segs[i].link == link {
            let seg = &segs[i];
            if seg.brk {
                group.push(Node::LineBreak);
            } else {
                format_text(&seg.text, seg.fmt, &mut group);
            }
            i += 1;
        }
        match link {
            Some(url)
                if group
                    .iter()
                    .any(|n| !matches!(n, Node::Text(t) if t.trim().is_empty())) =>
            {
                out.push(Node::Link {
                    url: url.to_string(),
                    title: None,
                    children: group,
                })
            }
            _ => out.extend(group),
        }
    }
    // Trim edges and drop all-blank content.
    while matches!(out.first(), Some(Node::LineBreak)) {
        out.remove(0);
    }
    while matches!(out.last(), Some(Node::LineBreak)) {
        out.pop();
    }
    if let Some(Node::Text(t)) = out.first_mut() {
        *t = t.trim_start().to_string();
    }
    if let Some(Node::Text(t)) = out.last_mut() {
        *t = t.trim_end().to_string();
    }
    out.retain(|n| !matches!(n, Node::Text(t) if t.is_empty()));
    if out
        .iter()
        .all(|n| matches!(n, Node::Text(t) if t.trim().is_empty()) || matches!(n, Node::LineBreak))
    {
        return Vec::new();
    }
    out
}

pub(crate) fn format_text(text: &str, fmt: Fmt, out: &mut Vec<Node>) {
    let text = text.replace('\u{a0}', " ");
    let core = text.trim();
    if core.is_empty() || fmt == Fmt::default() {
        out.push(Node::Text(text));
        return;
    }
    let start = text.len() - text.trim_start().len();
    if start > 0 {
        out.push(Node::Text(text[..start].to_string()));
    }
    let mut node = Node::Text(core.to_string());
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
    out.push(node);
    let end = start + core.len();
    if end < text.len() {
        out.push(Node::Text(text[end..].to_string()));
    }
}

pub(crate) fn build_list(entries: &[ListEntry], pos: &mut usize, level: u32) -> Node {
    let ordered = entries[*pos].ordered;
    let mut items: Vec<ListItem> = Vec::new();
    while *pos < entries.len() {
        let e = &entries[*pos];
        if e.level < level || (e.level == level && e.ordered != ordered) {
            break;
        }
        if e.level > level {
            let sub = build_list(entries, pos, e.level);
            match items.last_mut() {
                Some(last) => last.children.push(sub),
                None => items.push(ListItem::new(vec![sub])),
            }
            continue;
        }
        items.push(ListItem::new(vec![Node::Paragraph {
            children: e.content.clone(),
            source: None,
        }]));
        *pos += 1;
    }
    Node::List {
        ordered,
        start: None,
        items,
        source: None,
    }
}

/// GFM table from rows of cell contents; `None` when there are no rows.
pub(crate) fn table(rows: Vec<Vec<Vec<Node>>>) -> Option<Node> {
    if rows.is_empty() {
        return None;
    }
    let width = rows
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .min(MAX_COLUMNS);
    let mut rows: Vec<Vec<TableCell>> = rows
        .into_iter()
        .map(|mut r| {
            r.truncate(width);
            r.resize_with(width, Vec::new);
            r.into_iter().map(TableCell::new).collect()
        })
        .collect();
    let headers = rows.remove(0);
    Some(Node::Table {
        alignments: Vec::new(),
        headers,
        rows,
        source: None,
    })
}

/// Heading level from a style name: `Title` → 1, `heading N` → N (max 6).
pub(crate) fn heading_from_name(name: &str) -> Option<u8> {
    let lower = name.trim().to_ascii_lowercase();
    if lower == "title" {
        return Some(1);
    }
    let rest = lower.strip_prefix("heading")?.trim();
    rest.parse::<u8>()
        .ok()
        .filter(|&n| (1..=9).contains(&n))
        .map(|n| n.min(6))
}

/// Link target from a `HYPERLINK "url" [\l "anchor"]` field instruction.
pub(crate) fn hyperlink(inst: &str) -> Option<String> {
    let rest = inst.trim_start().strip_prefix("HYPERLINK")?;
    let mut anchor = false;
    let mut target = None;
    let mut parts = rest.split('"');
    let head = parts.next().unwrap_or("");
    if head.contains("\\l") {
        anchor = true;
    }
    if let Some(quoted) = parts.next() {
        target = Some(quoted.trim().to_string());
        let after = parts.next().unwrap_or("");
        if after.contains("\\l")
            && let Some(a) = parts.next()
        {
            return Some(format!("{}#{}", quoted.trim(), a.trim()));
        }
    } else if let Some(word) = head.split_whitespace().find(|w| !w.starts_with('\\')) {
        target = Some(word.to_string());
    }
    let target = target.filter(|t| !t.is_empty())?;
    Some(if anchor {
        format!("#{target}")
    } else {
        target.replace(' ', "%20")
    })
}
