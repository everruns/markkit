//! Legacy PowerPoint 97-2003 (`.ppt`, [MS-PPT]) → IR, text first.
//!
//! Decisions:
//! - Own reader on `cfb` (no third-party PPT crate), same bounded-reader
//!   discipline as the XLS pre-scan: every offset/length is untrusted and
//!   checked; no `unsafe`, no unchecked indexing.
//! - Slides are found the way PowerPoint does: `Current User` → newest
//!   `UserEditAtom` → chain of `PersistDirectoryAtom`s (newest wins) →
//!   `DocumentContainer` → `SlideListWithTextContainer` (presentation order).
//!   The edit chain is cycle-checked and capped. If that path is broken, the
//!   reader falls back to the first top-level `DocumentContainer`, using only
//!   the slide-list text.
//! - Text comes from the slide list (placeholder text) plus text atoms inside
//!   each slide's drawing (free text boxes, newer saves). Placeholders inside a
//!   drawing only hold an `OutlineTextRefAtom`, so the two never duplicate.
//! - Same Markdown shape as PPTX: `## Slide N: <title>`, body placeholders →
//!   bullets, other text → paragraphs, speaker notes under `### Notes`.
//!   Indent levels and numbering (`StyleTextPropAtom`) are not read in v1: all
//!   bullets are level 0.
//! - Hidden slides (`SlideShowSlideInfoAtom.fHidden`) are skipped with
//!   `hidden_slide_skipped` unless `include_hidden_content`, as in PPTX.
//! - Encrypted files are rejected; macros, pictures, charts, OLE objects and
//!   tables (grouped shapes) are not read.

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read, Seek};

use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::{Warning, WarningCode};
use crate::ir::{Document, ListItem, Node, Source};
use crate::limits::{Budget, LimitExceeded, LimitKind};
use crate::ole::{read_u16, read_u32};

/// Result of parsing a PPT file.
pub(crate) struct PptOutput {
    pub doc: Document,
    pub title: Option<String>,
    pub warnings: Vec<Warning>,
    pub slides: usize,
}

const RT_DOCUMENT: u16 = 0x03E8;
const RT_SLIDE: u16 = 0x03EE;
const RT_SLIDE_ATOM: u16 = 0x03EF;
const RT_NOTES: u16 = 0x03F0;
const RT_SLIDE_PERSIST_ATOM: u16 = 0x03F3;
const RT_SLIDE_SHOW_INFO: u16 = 0x03F9;
const RT_SLIDE_LIST_WITH_TEXT: u16 = 0x0FF0;
const RT_USER_EDIT_ATOM: u16 = 0x0FF5;
const RT_CURRENT_USER_ATOM: u16 = 0x0FF6;
const RT_TEXT_HEADER: u16 = 0x0F9F;
const RT_TEXT_CHARS: u16 = 0x0FA0;
const RT_TEXT_BYTES: u16 = 0x0FA8;
const RT_PERSIST_DIRECTORY: u16 = 0x1772;

/// `TextHeaderAtom.textType` values.
const TT_TITLE: u32 = 0;
const TT_BODY: u32 = 1;
const TT_NOTES: u32 = 2;
const TT_CENTER_BODY: u32 = 5;
const TT_CENTER_TITLE: u32 = 6;
const TT_HALF_BODY: u32 = 7;
const TT_QUARTER_BODY: u32 = 8;

/// `CurrentUserAtom.headerToken` of an encrypted document.
const ENCRYPTED_TOKEN: u32 = 0xF3D1_C4DF;
/// Most `UserEditAtom`s followed (incremental saves).
const MAX_EDITS: usize = 4096;
/// Most records visited in one file (all walks together).
const MAX_RECORDS: usize = 1 << 20;
/// Largest `Current User` stream read.
const MAX_CURRENT_USER: u64 = 64 * 1024;

fn err(m: impl Into<String>) -> Error {
    Error::PptExtract(m.into())
}

/// One record: header fields plus its body.
#[derive(Clone, Copy)]
struct Rec<'a> {
    ver: u16,
    inst: u16,
    typ: u16,
    data: &'a [u8],
}

impl<'a> Rec<'a> {
    fn at(s: &'a [u8], at: usize) -> Option<Self> {
        let vi = read_u16(s, at)?;
        let typ = read_u16(s, at.checked_add(2)?)?;
        let len = read_u32(s, at.checked_add(4)?)? as usize;
        let start = at.checked_add(8)?;
        let data = s.get(start..start.checked_add(len)?)?;
        Some(Rec {
            ver: vi & 0xF,
            inst: vi >> 4,
            typ,
            data,
        })
    }

    fn container(&self) -> bool {
        self.ver == 0xF
    }

    /// Child records; a truncated tail ends the iteration.
    fn children(&self) -> impl Iterator<Item = Rec<'a>> {
        let data = self.data;
        let mut pos = 0usize;
        std::iter::from_fn(move || {
            let r = Rec::at(data, pos)?;
            pos = pos + 8 + r.data.len();
            Some(r)
        })
    }
}

/// Text run with its `TextHeaderAtom` type.
struct Text {
    kind: u32,
    text: String,
}

/// Walk state shared by every record walk: record count and nesting caps.
struct Walker<'b> {
    seen: usize,
    max_depth: usize,
    budget: &'b Budget,
}

impl Walker<'_> {
    fn tick(&mut self) -> Result<(), Error> {
        self.seen += 1;
        if self.seen > MAX_RECORDS {
            return Err(Error::ResourceLimit(LimitExceeded::new(
                LimitKind::MaxNodes,
                format!("PPT has more than {MAX_RECORDS} records"),
            )));
        }
        if self.seen.is_multiple_of(4096) {
            self.budget.check_time()?;
        }
        Ok(())
    }

    /// Text atoms in document order, descending into containers.
    fn texts(&mut self, rec: Rec<'_>, depth: usize, out: &mut Vec<Text>) -> Result<(), Error> {
        if depth > self.max_depth {
            return Err(Error::ResourceLimit(LimitExceeded::new(
                LimitKind::MaxNestingDepth,
                format!("PPT records nest deeper than {}", self.max_depth),
            )));
        }
        let mut kind = None;
        for child in rec.children() {
            self.tick()?;
            match child.typ {
                RT_TEXT_HEADER => kind = read_u32(child.data, 0),
                RT_TEXT_CHARS | RT_TEXT_BYTES => {
                    if let Some(k) = kind.take() {
                        out.push(Text {
                            kind: k,
                            text: decode(child.typ, child.data),
                        });
                    }
                }
                _ if child.container() => self.texts(child, depth + 1, out)?,
                _ => {}
            }
        }
        Ok(())
    }
}

/// `TextCharsAtom` is UTF-16LE; `TextBytesAtom` bytes are the low byte of a
/// UTF-16 unit (Latin-1).
fn decode(typ: u16, data: &[u8]) -> String {
    if typ == RT_TEXT_CHARS {
        crate::ole::utf16le(data)
    } else {
        data.iter().map(|&b| char::from(b)).collect()
    }
}

/// A slide or notes entry of a `SlideListWithTextContainer`.
struct ListEntry {
    persist: u32,
    slide_id: u32,
    texts: Vec<Text>,
}

fn slide_list(list: Rec<'_>, walker: &mut Walker<'_>) -> Result<Vec<ListEntry>, Error> {
    let mut out: Vec<ListEntry> = Vec::new();
    let mut kind = None;
    for r in list.children() {
        walker.tick()?;
        match r.typ {
            RT_SLIDE_PERSIST_ATOM => {
                let (Some(persist), Some(slide_id)) = (read_u32(r.data, 0), read_u32(r.data, 12))
                else {
                    continue;
                };
                out.push(ListEntry {
                    persist,
                    slide_id,
                    texts: Vec::new(),
                });
                kind = None;
            }
            RT_TEXT_HEADER => kind = read_u32(r.data, 0),
            RT_TEXT_CHARS | RT_TEXT_BYTES => {
                if let (Some(k), Some(e)) = (kind.take(), out.last_mut()) {
                    e.texts.push(Text {
                        kind: k,
                        text: decode(r.typ, r.data),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Persist id → stream offset, from the newest edit back to the first.
/// Returns the map and the newest `docPersistIdRef`.
fn persist_map(stream: &[u8], mut edit: usize) -> Option<(HashMap<u32, usize>, u32)> {
    let mut map = HashMap::new();
    let mut doc_ref = None;
    let mut visited = HashSet::new();
    for _ in 0..MAX_EDITS {
        if !visited.insert(edit) {
            break;
        }
        let ue = Rec::at(stream, edit).filter(|r| r.typ == RT_USER_EDIT_ATOM)?;
        let last = read_u32(ue.data, 8)? as usize;
        let dir_off = read_u32(ue.data, 12)? as usize;
        doc_ref.get_or_insert(read_u32(ue.data, 16)?);
        if let Some(dir) = Rec::at(stream, dir_off).filter(|r| r.typ == RT_PERSIST_DIRECTORY) {
            let d = dir.data;
            let mut pos = 0;
            while let Some(e) = read_u32(d, pos) {
                let (first, count) = (e & 0xF_FFFF, (e >> 20) as usize);
                pos += 4;
                for k in 0..count {
                    let Some(off) = read_u32(d, pos + 4 * k) else {
                        break;
                    };
                    map.entry(first.saturating_add(k as u32))
                        .or_insert(off as usize);
                }
                pos += 4 * count;
            }
        }
        if last == 0 {
            break;
        }
        edit = last;
    }
    Some((map, doc_ref?))
}

fn read_stream<F: Read + Seek>(
    comp: &mut cfb::CompoundFile<F>,
    path: &str,
    cap: u64,
) -> Result<Option<Vec<u8>>, Error> {
    let Ok(stream) = comp.open_stream(path) else {
        return Ok(None);
    };
    let mut data = Vec::new();
    stream
        .take(cap.saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|e| err(format!("cannot read {path}: {e}")))?;
    if data.len() as u64 > cap {
        return Err(Error::ResourceLimit(LimitExceeded::new(
            LimitKind::MaxArchiveEntrySize,
            format!("PPT stream {path} is larger than {cap} bytes"),
        )));
    }
    Ok(Some(data))
}

/// Clean one paragraph: controls dropped, vertical tab → line break.
fn inline(par: &str) -> Vec<Node> {
    let mut out = Vec::new();
    for (i, line) in par.split('\u{b}').enumerate() {
        if i > 0 {
            out.push(Node::LineBreak);
        }
        let clean: String = line
            .chars()
            .map(|c| if c == '\t' { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        let clean = clean.trim();
        if !clean.is_empty() {
            out.push(Node::Text(clean.to_string()));
        }
    }
    while matches!(out.last(), Some(Node::LineBreak)) {
        out.pop();
    }
    while matches!(out.first(), Some(Node::LineBreak)) {
        out.remove(0);
    }
    out
}

fn paragraphs(text: &str) -> impl Iterator<Item = Vec<Node>> + '_ {
    text.split(['\r', '\n'])
        .map(inline)
        .filter(|p| !p.is_empty())
}

fn is_title(kind: u32) -> bool {
    matches!(kind, TT_TITLE | TT_CENTER_TITLE)
}

fn is_body(kind: u32) -> bool {
    matches!(
        kind,
        TT_BODY | TT_CENTER_BODY | TT_HALF_BODY | TT_QUARTER_BODY
    )
}

/// Slide blocks: heading, then text in order (body → bullets).
fn slide_blocks(
    n: usize,
    texts: &[Text],
    notes: &[Text],
    budget: &Budget,
) -> Result<(Vec<Node>, Option<String>), Error> {
    let mut title: Option<Vec<Node>> = None;
    let mut blocks = Vec::new();
    for t in texts.iter().filter(|t| t.kind != TT_NOTES) {
        if is_title(t.kind) && title.is_none() {
            let parts: Vec<Vec<Node>> = paragraphs(&t.text).collect();
            if !parts.is_empty() {
                let mut joined = Vec::new();
                for (i, p) in parts.into_iter().enumerate() {
                    if i > 0 {
                        joined.push(Node::Text(" ".into()));
                    }
                    joined.extend(p);
                }
                title = Some(joined);
                continue;
            }
        }
        if is_body(t.kind) {
            let items: Vec<ListItem> = paragraphs(&t.text)
                .map(|p| ListItem::new(vec![Node::paragraph(p)]))
                .collect();
            if !items.is_empty() {
                budget.add_nodes(items.len() * 2 + 1)?;
                blocks.push(Node::List {
                    ordered: false,
                    start: None,
                    items,
                    source: None,
                });
            }
        } else {
            for p in paragraphs(&t.text) {
                budget.add_nodes(2)?;
                blocks.push(Node::paragraph(p));
            }
        }
    }
    let plain_title = title.as_ref().map(|t| {
        let mut s = String::new();
        for n in t {
            if let Node::Text(x) = n {
                s.push_str(x);
            } else {
                s.push(' ');
            }
        }
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    });
    let mut heading = vec![Node::Text(format!("Slide {n}"))];
    if let Some(t) = title {
        heading.push(Node::Text(": ".into()));
        heading.extend(t);
    }
    let mut out = vec![Node::heading(2, heading)];
    out.extend(blocks);
    let notes: Vec<Vec<Node>> = notes
        .iter()
        .filter(|t| t.kind == TT_NOTES)
        .flat_map(|t| paragraphs(&t.text).collect::<Vec<_>>())
        .collect();
    if !notes.is_empty() {
        budget.add_nodes(notes.len() * 2 + 1)?;
        out.push(Node::heading(3, vec![Node::Text("Notes".into())]));
        out.extend(notes.into_iter().map(Node::paragraph));
    }
    budget.add_nodes(2)?;
    Ok((out, plain_title.filter(|s| !s.is_empty())))
}

pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<PptOutput, Error> {
    let mut comp = cfb::CompoundFile::open(Cursor::new(bytes))
        .map_err(|e| err(format!("invalid PPT container: {e}")))?;
    if comp.exists("/EncryptedSummary") {
        return Err(err("encrypted presentations are not supported"));
    }
    let cap = config.limits.max_archive_entry_size;
    let stream = read_stream(&mut comp, "/PowerPoint Document", cap)?
        .ok_or_else(|| err("missing PowerPoint Document stream"))?;
    let current = read_stream(&mut comp, "/Current User", MAX_CURRENT_USER)?;
    let title = crate::ole::title(&mut comp);
    budget.check_time()?;

    let mut walker = Walker {
        seen: 0,
        max_depth: config.limits.nesting_depth(),
        budget,
    };
    let mut warnings = Vec::new();

    // Newest edit from `Current User`; then the persist directory.
    let edit = current
        .as_deref()
        .and_then(|c| Rec::at(c, 0).filter(|r| r.typ == RT_CURRENT_USER_ATOM))
        .and_then(|r| Some((read_u32(r.data, 4)?, read_u32(r.data, 8)?)));
    if let Some((token, _)) = edit
        && token == ENCRYPTED_TOKEN
    {
        return Err(err("encrypted presentations are not supported"));
    }
    let persist = edit.and_then(|(_, off)| persist_map(&stream, off as usize));
    let document = persist
        .as_ref()
        .and_then(|(map, doc)| map.get(doc))
        .and_then(|&off| Rec::at(&stream, off))
        .filter(|r| r.typ == RT_DOCUMENT)
        .or_else(|| {
            // Fallback: first top-level DocumentContainer.
            let mut pos = 0;
            while let Some(r) = Rec::at(&stream, pos) {
                if r.typ == RT_DOCUMENT {
                    return Some(r);
                }
                pos += 8 + r.data.len();
            }
            None
        })
        .ok_or_else(|| err("no DocumentContainer found"))?;
    let map = persist.map(|(m, _)| m).unwrap_or_default();
    let record = |id: u32, typ: u16| {
        map.get(&id)
            .and_then(|&off| Rec::at(&stream, off))
            .filter(|r| r.typ == typ)
    };

    let (mut slides_list, mut notes_list) = (Vec::new(), Vec::new());
    for r in document.children() {
        walker.tick()?;
        if r.typ == RT_SLIDE_LIST_WITH_TEXT {
            match r.inst {
                0 => slides_list = slide_list(r, &mut walker)?,
                2 => notes_list = slide_list(r, &mut walker)?,
                _ => {}
            }
        }
    }
    let notes_by_id: HashMap<u32, &ListEntry> =
        notes_list.iter().map(|e| (e.slide_id, e)).collect();

    let mut nodes = Vec::new();
    let mut slides = 0usize;
    let mut first_title = None;
    for (i, entry) in slides_list.iter().enumerate() {
        let n = i + 1;
        budget.check_time()?;
        let mut texts: Vec<Text> = Vec::new();
        let mut notes: Vec<Text> = Vec::new();
        let mut hidden = false;
        if let Some(slide) = record(entry.persist, RT_SLIDE) {
            let mut notes_ref = None;
            for c in slide.children() {
                walker.tick()?;
                match c.typ {
                    RT_SLIDE_ATOM => notes_ref = read_u32(c.data, 16).filter(|&id| id != 0),
                    RT_SLIDE_SHOW_INFO => {
                        hidden = c.data.get(10).is_some_and(|f| f & 0b100 != 0);
                    }
                    _ => {}
                }
            }
            texts.extend(entry.texts.iter().map(|t| Text {
                kind: t.kind,
                text: t.text.clone(),
            }));
            walker.texts(slide, 0, &mut texts)?;
            if let Some(ne) = notes_ref.and_then(|id| notes_by_id.get(&id)) {
                notes.extend(ne.texts.iter().map(|t| Text {
                    kind: t.kind,
                    text: t.text.clone(),
                }));
                if let Some(nc) = record(ne.persist, RT_NOTES) {
                    walker.texts(nc, 0, &mut notes)?;
                }
            }
        } else {
            texts.extend(entry.texts.iter().map(|t| Text {
                kind: t.kind,
                text: t.text.clone(),
            }));
        }
        if hidden && !config.include_hidden_content {
            warnings.push(Warning::new(
                WarningCode::HiddenSlideSkipped,
                format!("slide {n} is hidden"),
            ));
            continue;
        }
        let (blocks, slide_title) = slide_blocks(n, &texts, &notes, budget)?;
        if first_title.is_none() {
            first_title = slide_title;
        }
        slides += 1;
        let start = nodes.len();
        nodes.extend(blocks);
        if config.track_sources {
            let page = u32::try_from(n).unwrap_or(u32::MAX);
            for node in &mut nodes[start..] {
                node.set_source(Source::default().with_page(page));
            }
        }
    }

    Ok(PptOutput {
        doc: Document::new(nodes),
        title: title.or(first_title),
        warnings,
        slides,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_record_is_none() {
        assert!(Rec::at(&[0, 0, 0xA0, 0x0F, 10, 0, 0, 0, 1], 0).is_none());
        assert!(Rec::at(&[0, 0, 0xA0, 0x0F, 0xFF, 0xFF, 0xFF, 0xFF], 0).is_none());
    }

    #[test]
    fn persist_chain_cycle_terminates() {
        // UserEditAtom at 0 whose offsetLastEdit points at itself.
        let mut s = vec![0u8, 0, 0xF5, 0x0F, 28, 0, 0, 0];
        let mut body = [0u8; 28];
        body[8..12].copy_from_slice(&0u32.to_le_bytes());
        s.extend_from_slice(&body);
        // offsetLastEdit = 0 means "no older edit", so loop on offset 36 instead.
        let mut s2 = s.clone();
        s2.extend_from_slice(&[0u8, 0, 0xF5, 0x0F, 28, 0, 0, 0]);
        let mut b2 = [0u8; 28];
        b2[8..12].copy_from_slice(&36u32.to_le_bytes());
        s2.extend_from_slice(&b2);
        assert!(persist_map(&s2, 36).is_some());
    }

    #[test]
    fn inline_drops_controls_and_keeps_breaks() {
        let p = inline("a\u{1b}[31m\u{b}b\u{7}");
        assert_eq!(
            p,
            vec![
                Node::Text("a[31m".into()),
                Node::LineBreak,
                Node::Text("b".into())
            ]
        );
    }
}
