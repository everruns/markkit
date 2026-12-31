//! Legacy Word 97-2003 (`.doc`, [MS-DOC]) → IR, text first.
//!
//! Decisions:
//! - Own reader on `cfb` (no third-party DOC crate), bounds-checked like the
//!   PPT and XLS readers: every FIB field, offset and length is untrusted.
//! - Text comes from the piece table (CLX), which covers fast-saved
//!   (`fComplex`) files too; only the main document (`ccpText`) is read, so
//!   footnotes, headers, comments and text boxes are skipped.
//! - Files whose FIB has no CLX entry at all (a bare `FibBase`, as some
//!   generators write) fall back to the single byte range
//!   `fcMin..fcMac` of `WordDocument`, decoded in the code page of
//!   `FibBase.lid` (Shift_JIS when only `fFarEast` is set). Such files carry no
//!   readable formatting, so they come out as plain paragraphs.
//! - Structure comes from special characters (`\r` paragraph, `\x07` cell /
//!   row end, `\x13..\x14..\x15` fields) plus paragraph properties from the
//!   PAPX FKPs (style, outline level, list, in-table, row end) and character
//!   properties from the CHPX FKPs (bold, italic, strike, hidden).
//! - Headings: built-in style ids 1-9 (`heading 1-9`, language independent),
//!   a style named `Title`/`heading N`, or an explicit outline level 0-5.
//! - Lists render as bullets nested by `ilvl`; numbering formats (`LST`/`LFO`)
//!   are not read in v1.
//! - Tables: cells end at `\x07`; a row ends at the row mark (`fTtp`, or an
//!   empty cell right after a cell mark). First row is the header; nested
//!   tables are flattened into their cell.
//! - Hidden text (`sprmCFVanish`) is skipped with `hidden_content_skipped`
//!   unless `include_hidden_content`. Encrypted and pre-Word 97 files are
//!   rejected. Pictures, drawings, OLE objects and macros are never read.

use std::rc::Rc;

use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::{Warning, WarningCode};
use crate::ir::{Document, Node};
use crate::limits::{Budget, LimitExceeded, LimitKind};
use crate::ole::{CfbError, CompoundFile, read_u16, read_u32};
use crate::richtext::{
    Fmt, ListEntry, Seg, build_inline, build_list, heading_from_name, hyperlink, table,
};

/// Result of parsing a DOC file.
pub(crate) struct DocOutput {
    pub doc: Document,
    pub title: Option<String>,
    pub warnings: Vec<Warning>,
    pub paragraphs: usize,
    pub tables: usize,
}

/// `FibBase.wIdent` of a Word binary file.
const WORD_IDENT: u16 = 0xA5EC;
/// Oldest `nFib` read (Word 97).
const MIN_NFIB: u16 = 0x00C1;
/// `FibRgFcLcb97` indexes.
const FC_STSHF: usize = 1;
const FC_PLCF_BTE_CHPX: usize = 12;
const FC_PLCF_BTE_PAPX: usize = 13;
const FC_CLX: usize = 33;
/// Most pieces in the piece table.
const MAX_PIECES: usize = 65_536;
/// Most FKP pages read per kind.
const MAX_FKPS: usize = 65_536;
/// Most styles read from the stylesheet.
const MAX_STYLES: usize = 4096;
/// Deepest field nesting tracked; deeper fields are flattened.
const MAX_FIELD_DEPTH: usize = 16;
/// Longest field instruction kept.
const MAX_FIELD_INSTR: usize = 4096;
/// FKP page size.
const PAGE: usize = 512;

fn err(m: impl Into<String>) -> Error {
    Error::DocExtract(m.into())
}

// ─── Property runs ──────────────────────────────────────────────────

#[derive(Clone, Copy, Default)]
struct Pap {
    istd: u16,
    outline: Option<u8>,
    ilfo: u16,
    ilvl: u8,
    in_table: bool,
    ttp: bool,
}

#[derive(Clone, Copy, Default)]
struct Chp {
    fmt: Fmt,
    hidden: bool,
}

/// Property runs sorted by FC: `(start, end, props)`.
struct Runs<T>(Vec<(u32, u32, T)>);

impl<T: Copy + Default> Runs<T> {
    fn at(&self, fc: u32) -> T {
        let i = self.0.partition_point(|r| r.0 <= fc);
        match i.checked_sub(1).and_then(|i| self.0.get(i)) {
            Some(&(s, e, p)) if s <= fc && fc < e => p,
            _ => T::default(),
        }
    }
}

/// `(sprm, operand)` pairs of a grpprl; a truncated tail ends the walk.
fn sprms(g: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let sprm = read_u16(g, pos)?;
        let at = pos + 2;
        let (start, len) = match sprm >> 13 {
            0 | 1 => (at, 1),
            2 | 4 | 5 => (at, 2),
            3 => (at, 4),
            7 => (at, 3),
            _ => {
                // Variable: sprmTDefTable has a 2-byte size (minus one).
                if sprm == 0xD608 || sprm == 0xD605 {
                    (at + 2, (read_u16(g, at)? as usize).saturating_sub(1))
                } else {
                    (at + 1, *g.get(at)? as usize)
                }
            }
        };
        let op = g.get(start..start.checked_add(len)?)?;
        pos = start + len;
        Some((sprm, op))
    })
}

fn toggle(op: &[u8]) -> bool {
    matches!(op.first(), Some(1 | 0x81))
}

fn chp_from(grpprl: &[u8]) -> Chp {
    let mut c = Chp::default();
    for (sprm, op) in sprms(grpprl) {
        match sprm {
            0x0835 => c.fmt.bold = toggle(op),
            0x0836 => c.fmt.italic = toggle(op),
            0x0837 | 0x2A53 => c.fmt.strike = c.fmt.strike || toggle(op),
            0x083C => c.hidden = toggle(op),
            _ => {}
        }
    }
    c
}

fn pap_from(istd: u16, grpprl: &[u8]) -> Pap {
    let mut p = Pap {
        istd,
        ..Pap::default()
    };
    for (sprm, op) in sprms(grpprl) {
        let b = op.first().copied().unwrap_or(0);
        match sprm {
            0x2640 => p.outline = (b < 9).then_some(b),
            0x460B => p.ilfo = read_u16(op, 0).unwrap_or(0),
            0x260A => p.ilvl = b.min(8),
            0x2416 => p.in_table = b != 0,
            0x2417 => p.ttp = b != 0,
            0x6649 => p.in_table = p.in_table || read_u32(op, 0).unwrap_or(0) > 0,
            0x244B => p.ttp = p.ttp || b != 0,
            _ => {}
        }
    }
    p
}

/// FKP page numbers of a `PlcBtePapx`/`PlcBteChpx`.
fn bte_pages(plc: &[u8]) -> Vec<usize> {
    let n = plc.len().saturating_sub(4) / 8;
    (0..n.min(MAX_FKPS))
        .filter_map(|i| read_u32(plc, 4 * (n + 1) + 4 * i))
        .map(|pn| (pn & 0x3F_FFFF) as usize)
        .collect()
}

fn papx_runs(word: &[u8], plc: &[u8]) -> Runs<Pap> {
    let mut runs = Vec::new();
    for pn in bte_pages(plc) {
        let Some(page) = pn.checked_mul(PAGE).and_then(|o| word.get(o..o + PAGE)) else {
            continue;
        };
        let crun = page[PAGE - 1] as usize;
        for i in 0..crun {
            let (Some(s), Some(e)) = (read_u32(page, 4 * i), read_u32(page, 4 * (i + 1))) else {
                break;
            };
            let Some(&b) = page.get(4 * (crun + 1) + 13 * i) else {
                break;
            };
            let pap = (|| {
                if b == 0 {
                    return None;
                }
                let at = b as usize * 2;
                let cb = *page.get(at)? as usize;
                let (start, len) = if cb == 0 {
                    (at + 2, 2 * *page.get(at + 1)? as usize)
                } else {
                    (at + 1, 2 * cb - 1)
                };
                let data = page.get(start..(start + len).min(PAGE - 1))?;
                Some(pap_from(read_u16(data, 0)?, data.get(2..)?))
            })()
            .unwrap_or_default();
            runs.push((s, e, pap));
        }
    }
    runs.sort_by_key(|r| r.0);
    Runs(runs)
}

fn chpx_runs(word: &[u8], plc: &[u8]) -> Runs<Chp> {
    let mut runs = Vec::new();
    for pn in bte_pages(plc) {
        let Some(page) = pn.checked_mul(PAGE).and_then(|o| word.get(o..o + PAGE)) else {
            continue;
        };
        let crun = page[PAGE - 1] as usize;
        for i in 0..crun {
            let (Some(s), Some(e)) = (read_u32(page, 4 * i), read_u32(page, 4 * (i + 1))) else {
                break;
            };
            let Some(&b) = page.get(4 * (crun + 1) + i) else {
                break;
            };
            let chp = (|| {
                if b == 0 {
                    return None;
                }
                let at = b as usize * 2;
                let cb = *page.get(at)? as usize;
                Some(chp_from(page.get(at + 1..(at + 1 + cb).min(PAGE - 1))?))
            })()
            .unwrap_or_default();
            runs.push((s, e, chp));
        }
    }
    runs.sort_by_key(|r| r.0);
    Runs(runs)
}

/// Heading level per `istd`, from the stylesheet (STSH).
fn style_headings(stsh: &[u8]) -> Vec<Option<u8>> {
    let mut out = Vec::new();
    let (Some(cb_stshi), Some(cstd), Some(cb_base)) =
        (read_u16(stsh, 0), read_u16(stsh, 2), read_u16(stsh, 4))
    else {
        return out;
    };
    let mut pos = 2 + cb_stshi as usize;
    for _ in 0..(cstd as usize).min(MAX_STYLES) {
        let Some(cb) = read_u16(stsh, pos) else {
            break;
        };
        let std = stsh.get(pos + 2..pos + 2 + cb as usize).unwrap_or(&[]);
        pos += 2 + cb as usize;
        let level = (|| {
            let sti = read_u16(std, 0)? & 0x0FFF;
            if (1..=9).contains(&sti) {
                return Some((sti as u8).min(6));
            }
            let at = cb_base as usize;
            let cch = read_u16(std, at)? as usize;
            let name = crate::ole::utf16le(std.get(at + 2..at + 2 + cch.min(256) * 2)?);
            heading_from_name(&name)
        })();
        out.push(level);
    }
    out
}

// ─── Text walk ──────────────────────────────────────────────────────

struct Field {
    instr: String,
    result: bool,
    link: Option<Rc<str>>,
}

struct Builder<'c> {
    config: &'c MarkkitBuilder,
    budget: &'c Budget,
    paps: Runs<Pap>,
    chps: Runs<Chp>,
    headings: Vec<Option<u8>>,
    segs: Vec<Seg>,
    text: String,
    fmt: Fmt,
    link: Option<Rc<str>>,
    fields: Vec<Field>,
    deep_fields: usize,
    prev: char,
    cell: Vec<Node>,
    row: Vec<Vec<Node>>,
    rows: Vec<Vec<Vec<Node>>>,
    list: Vec<ListEntry>,
    blocks: Vec<Node>,
    paragraphs: usize,
    tables: usize,
    hidden_skipped: usize,
    chars: usize,
}

impl Builder<'_> {
    fn flush_text(&mut self) {
        if !self.text.is_empty() {
            self.segs.push(Seg {
                text: std::mem::take(&mut self.text),
                fmt: self.fmt,
                link: self.link.clone(),
                brk: false,
            });
        }
    }

    fn set_style(&mut self, fmt: Fmt, link: Option<Rc<str>>) {
        if fmt != self.fmt || link != self.link {
            self.flush_text();
            self.fmt = fmt;
            self.link = link;
        }
    }

    fn current_link(&self) -> Option<Rc<str>> {
        self.fields
            .iter()
            .rev()
            .find(|f| f.result && f.link.is_some())
            .and_then(|f| f.link.clone())
    }

    fn take_inline(&mut self) -> Vec<Node> {
        self.flush_text();
        build_inline(std::mem::take(&mut self.segs))
    }

    fn ch(&mut self, c: char, fc: u32) -> Result<(), Error> {
        self.chars += 1;
        if self.chars.is_multiple_of(4096) {
            self.budget.check_time()?;
        }
        match c {
            '\u{13}' => {
                if self.fields.len() < MAX_FIELD_DEPTH {
                    self.fields.push(Field {
                        instr: String::new(),
                        result: false,
                        link: None,
                    });
                } else {
                    self.deep_fields += 1;
                }
                return Ok(());
            }
            '\u{14}' => {
                if self.deep_fields == 0
                    && let Some(f) = self.fields.last_mut()
                {
                    f.result = true;
                    f.link = hyperlink(&f.instr).map(Rc::from);
                }
                return Ok(());
            }
            '\u{15}' => {
                if self.deep_fields > 0 {
                    self.deep_fields -= 1;
                } else {
                    self.fields.pop();
                }
                return Ok(());
            }
            _ => {}
        }
        if self.deep_fields > 0 {
            return Ok(());
        }
        if let Some(f) = self.fields.last_mut()
            && !f.result
        {
            if f.instr.len() < MAX_FIELD_INSTR && !c.is_control() {
                f.instr.push(c);
            }
            return Ok(());
        }
        let prev = std::mem::replace(&mut self.prev, c);
        match c {
            '\r' | '\u{c}' => return self.end_paragraph(fc),
            '\u{7}' => return self.end_cell(fc, prev == '\u{7}'),
            _ => {}
        }
        let chp = self.chps.at(fc);
        if chp.hidden && !self.config.include_hidden_content {
            self.hidden_skipped += 1;
            return Ok(());
        }
        let link = self.current_link();
        self.set_style(chp.fmt, link);
        match c {
            '\u{b}' => {
                self.flush_text();
                self.segs.push(Seg {
                    text: String::new(),
                    fmt: self.fmt,
                    link: self.link.clone(),
                    brk: true,
                });
            }
            '\t' => self.text.push(' '),
            '\u{1e}' => self.text.push('-'),
            c if c.is_control() => {}
            c => self.text.push(c),
        }
        Ok(())
    }

    fn end_cell(&mut self, fc: u32, after_cell: bool) -> Result<(), Error> {
        let pap = self.paps.at(fc);
        let inline = self.take_inline();
        if pap.ttp || (after_cell && inline.is_empty() && self.cell.is_empty()) {
            // Row mark: close the row.
            if !self.row.is_empty() {
                let row = std::mem::take(&mut self.row);
                self.rows.push(row);
                self.budget.add_nodes(1)?;
            }
            return Ok(());
        }
        self.append_cell(inline);
        let cell = std::mem::take(&mut self.cell);
        self.budget.add_nodes(1)?;
        self.row.push(cell);
        Ok(())
    }

    fn append_cell(&mut self, inline: Vec<Node>) {
        if inline.is_empty() {
            return;
        }
        if !self.cell.is_empty() {
            self.cell.push(Node::LineBreak);
        }
        self.cell.extend(inline);
    }

    fn end_paragraph(&mut self, fc: u32) -> Result<(), Error> {
        let pap = self.paps.at(fc);
        let inline = self.take_inline();
        if pap.in_table {
            self.append_cell(inline);
            return Ok(());
        }
        self.flush_table();
        if inline.is_empty() {
            return Ok(());
        }
        self.budget.add_nodes(inline.len() + 1)?;
        self.paragraphs += 1;
        let heading = self
            .headings
            .get(pap.istd as usize)
            .copied()
            .flatten()
            .or(pap.outline.filter(|&l| l < 6).map(|l| l + 1));
        if let Some(level) = heading {
            self.flush_list();
            self.blocks.push(Node::heading(level, inline));
        } else if pap.ilfo > 0 {
            self.list.push(ListEntry {
                level: u32::from(pap.ilvl),
                ordered: false,
                content: inline,
            });
        } else {
            self.flush_list();
            self.blocks.push(Node::paragraph(inline));
        }
        Ok(())
    }

    fn flush_list(&mut self) {
        if self.list.is_empty() {
            return;
        }
        let entries = std::mem::take(&mut self.list);
        let base = entries.iter().map(|e| e.level).min().unwrap_or(0);
        let mut pos = 0;
        while pos < entries.len() {
            self.blocks.push(build_list(&entries, &mut pos, base));
        }
    }

    fn flush_table(&mut self) {
        if !self.cell.is_empty() {
            let cell = std::mem::take(&mut self.cell);
            self.row.push(cell);
        }
        if !self.row.is_empty() {
            let row = std::mem::take(&mut self.row);
            self.rows.push(row);
        }
        if self.rows.is_empty() {
            return;
        }
        self.flush_list();
        if let Some(t) = table(std::mem::take(&mut self.rows)) {
            self.tables += 1;
            self.blocks.push(t);
        }
    }
}

// ─── Entry point ────────────────────────────────────────────────────

fn read_stream(comp: &CompoundFile<'_>, path: &str, cap: u64) -> Result<Option<Vec<u8>>, Error> {
    comp.read_stream(path, cap).map_err(|e| match e {
        CfbError::TooLarge { .. } => Error::ResourceLimit(LimitExceeded::new(
            LimitKind::MaxArchiveEntrySize,
            format!("DOC stream {path} is larger than {cap} bytes"),
        )),
        CfbError::Invalid(what) => err(format!("cannot read {path}: {what}")),
    })
}

/// One text piece: CP range and byte offset in `WordDocument`.
struct Piece {
    chars: usize,
    fc: usize,
    compressed: bool,
}

fn pieces(clx: &[u8]) -> Result<Vec<Piece>, Error> {
    let mut pos = 0usize;
    let plc = loop {
        match clx.get(pos) {
            Some(1) => {
                let cb = read_u16(clx, pos + 1).ok_or_else(|| err("truncated CLX"))?;
                pos += 3 + cb as usize;
            }
            Some(2) => {
                let lcb = read_u32(clx, pos + 1).ok_or_else(|| err("truncated CLX"))? as usize;
                break clx
                    .get(pos + 5..(pos + 5).saturating_add(lcb))
                    .ok_or_else(|| err("truncated piece table"))?;
            }
            _ => return Err(err("invalid CLX (no piece table)")),
        }
    };
    let n = plc.len().saturating_sub(4) / 12;
    if n > MAX_PIECES {
        return Err(Error::ResourceLimit(LimitExceeded::new(
            LimitKind::MaxNodes,
            format!("DOC piece table has more than {MAX_PIECES} pieces"),
        )));
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (Some(a), Some(b)) = (read_u32(plc, 4 * i), read_u32(plc, 4 * (i + 1))) else {
            break;
        };
        let Some(raw) = read_u32(plc, 4 * (n + 1) + 8 * i + 2) else {
            break;
        };
        let compressed = raw & 0x4000_0000 != 0;
        let fc = (raw & 0x3FFF_FFFF) as usize;
        out.push(Piece {
            chars: b.saturating_sub(a) as usize,
            fc: if compressed { fc / 2 } else { fc },
            compressed,
        });
    }
    Ok(out)
}

pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<DocOutput, Error> {
    let comp = CompoundFile::open(bytes).map_err(|e| err(format!("invalid DOC container: {e}")))?;
    let cap = config.limits.max_archive_entry_size;
    let word = read_stream(&comp, "/WordDocument", cap)?
        .ok_or_else(|| err("missing WordDocument stream"))?;

    // FIB.
    if read_u16(&word, 0) != Some(WORD_IDENT) {
        return Err(err("not a Word binary document (bad FIB)"));
    }
    let nfib = read_u16(&word, 2).unwrap_or(0);
    if nfib < MIN_NFIB {
        return Err(err("Word 6/95 and older documents are not supported"));
    }
    let flags = read_u16(&word, 10).unwrap_or(0);
    if flags & 0x0100 != 0 {
        return Err(err("encrypted documents are not supported"));
    }
    let table_name = if flags & 0x0200 != 0 {
        "/1Table"
    } else {
        "/0Table"
    };
    let bad_fib = || err("truncated FIB");
    let csw = read_u16(&word, 32).ok_or_else(bad_fib)? as usize;
    let lw = 34 + csw * 2;
    let cslw = read_u16(&word, lw).ok_or_else(bad_fib)? as usize;
    let rg_lw = lw + 2;
    let ccp_text = read_u32(&word, rg_lw + 12).ok_or_else(bad_fib)? as usize;
    let fl = rg_lw + cslw * 4;
    let cb_fclcb = read_u16(&word, fl).ok_or_else(bad_fib)? as usize;
    let blob = fl + 2;
    let fc_lcb = |i: usize| -> Option<(usize, usize)> {
        if i >= cb_fclcb {
            return None;
        }
        Some((
            read_u32(&word, blob + 8 * i)? as usize,
            read_u32(&word, blob + 8 * i + 4)? as usize,
        ))
    };

    // No CLX entry in the FIB: a FibBase-only file whose text is fcMin..fcMac.
    let plain = if cb_fclcb <= FC_CLX {
        Some(fib_base_text(&word, flags)?)
    } else {
        None
    };
    let tbl = match read_stream(&comp, table_name, cap)? {
        Some(t) => t,
        None if plain.is_some() => Vec::new(),
        None => return Err(err(format!("missing {} stream", &table_name[1..]))),
    };
    let slice = |i: usize| -> &[u8] {
        fc_lcb(i)
            .and_then(|(fc, lcb)| tbl.get(fc..fc.checked_add(lcb)?))
            .unwrap_or(&[])
    };
    let pieces = if plain.is_some() {
        Vec::new()
    } else {
        pieces(slice(FC_CLX))?
    };
    let title = crate::ole::title(&comp);
    budget.check_time()?;

    let mut b = Builder {
        config,
        budget,
        paps: papx_runs(&word, slice(FC_PLCF_BTE_PAPX)),
        chps: chpx_runs(&word, slice(FC_PLCF_BTE_CHPX)),
        headings: style_headings(slice(FC_STSHF)),
        segs: Vec::new(),
        text: String::new(),
        fmt: Fmt::default(),
        link: None,
        fields: Vec::new(),
        deep_fields: 0,
        prev: '\0',
        cell: Vec::new(),
        row: Vec::new(),
        rows: Vec::new(),
        list: Vec::new(),
        blocks: Vec::new(),
        paragraphs: 0,
        tables: 0,
        hidden_skipped: 0,
        chars: 0,
    };

    if let Some(text) = &plain {
        for c in text.chars() {
            b.ch(c, 0)?;
        }
    }
    let mut left = ccp_text;
    'pieces: for p in &pieces {
        let n = p.chars.min(left);
        left -= n;
        if p.compressed {
            let raw = word
                .get(p.fc..p.fc.saturating_add(n))
                .ok_or_else(|| err("text piece outside WordDocument"))?;
            for (k, &byte) in raw.iter().enumerate() {
                let c = cp1252(byte);
                b.ch(c, (p.fc + k) as u32)?;
            }
        } else {
            let raw = word
                .get(p.fc..p.fc.saturating_add(n.saturating_mul(2)))
                .ok_or_else(|| err("text piece outside WordDocument"))?;
            let units = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|u| u16::from_le_bytes(*u));
            for (k, c) in char::decode_utf16(units).enumerate() {
                // Surrogate pairs shift later FCs by one unit; FKP lookups
                // stay within the same run in practice.
                let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
                b.ch(c, (p.fc + 2 * k) as u32)?;
            }
        }
        if left == 0 {
            break 'pieces;
        }
    }
    // A final paragraph without its mark.
    if !b.text.is_empty() || !b.segs.is_empty() {
        b.end_paragraph(u32::MAX)?;
    }
    b.flush_table();
    b.flush_list();

    let mut warnings = Vec::new();
    if b.hidden_skipped > 0 {
        warnings.push(Warning::new(
            WarningCode::HiddenContentSkipped,
            format!("{} hidden DOC characters skipped", b.hidden_skipped),
        ));
    }
    Ok(DocOutput {
        doc: Document::new(b.blocks),
        title,
        warnings,
        paragraphs: b.paragraphs,
        tables: b.tables,
    })
}

/// Text of a file without a piece table: `WordDocument[fcMin..fcMac]`.
fn fib_base_text(word: &[u8], flags: u16) -> Result<String, Error> {
    let range = read_u32(word, 24)
        .zip(read_u32(word, 28))
        .map(|(a, b)| a as usize..b as usize)
        .filter(|r| r.start <= r.end)
        .ok_or_else(|| err("no piece table and no text range"))?;
    let raw = word
        .get(range)
        .ok_or_else(|| err("no piece table and text range outside WordDocument"))?;
    let enc = lid_encoding(read_u16(word, 6).unwrap_or(0), flags & 0x4000 != 0);
    Ok(enc.decode_without_bom_handling(raw).0.into_owned())
}

/// ANSI code page of a Windows language id (`FibBase.lid`).
fn lid_encoding(lid: u16, far_east: bool) -> &'static encoding_rs::Encoding {
    use encoding_rs::*;
    match lid & 0x03FF {
        0x11 => SHIFT_JIS,
        0x04 if matches!(lid, 0x0404 | 0x0C04 | 0x1404) => BIG5,
        0x04 => GBK,
        0x12 => EUC_KR,
        0x19 | 0x22 | 0x23 | 0x02 | 0x2F | 0x3F | 0x40 | 0x44 | 0x50 => WINDOWS_1251,
        0x1A if lid == 0x0C1A || lid == 0x1C1A => WINDOWS_1251,
        0x05 | 0x0E | 0x15 | 0x18 | 0x1A | 0x1B | 0x1C | 0x24 => WINDOWS_1250,
        0x08 => WINDOWS_1253,
        0x1F | 0x2C | 0x43 => WINDOWS_1254,
        0x0D => WINDOWS_1255,
        0x01 | 0x20 | 0x29 => WINDOWS_1256,
        0x25..=0x27 => WINDOWS_1257,
        0x2A => WINDOWS_1258,
        0x1E => WINDOWS_874,
        _ if far_east => SHIFT_JIS,
        _ => WINDOWS_1252,
    }
}

/// Windows-1252 byte → char (compressed pieces).
fn cp1252(b: u8) -> char {
    let buf = [b];
    let (s, _, _) = encoding_rs::WINDOWS_1252.decode(&buf);
    s.chars().next().unwrap_or(char::REPLACEMENT_CHARACTER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sprm_walk_stops_on_truncation() {
        let g = [0x35, 0x08, 1, 0x0B, 0x46, 1];
        let v: Vec<_> = sprms(&g).collect();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, 0x0835);
    }

    #[test]
    fn runs_lookup() {
        let r = Runs(vec![(0, 10, 1u8), (10, 20, 2), (30, 40, 3)]);
        assert_eq!(
            (r.at(0), r.at(15), r.at(25), r.at(39), r.at(40)),
            (1, 2, 0, 3, 0)
        );
    }

    #[test]
    fn lid_code_pages() {
        let name = |lid, fe| lid_encoding(lid, fe).name();
        assert_eq!(name(0x0419, false), "windows-1251");
        assert_eq!(name(0x0422, false), "windows-1251");
        assert_eq!(name(0x0411, false), "Shift_JIS");
        assert_eq!(name(0x0804, false), "GBK");
        assert_eq!(name(0x0404, false), "Big5");
        assert_eq!(name(0x0415, false), "windows-1250");
        assert_eq!(name(0x081A, false), "windows-1250");
        assert_eq!(name(0x0C1A, false), "windows-1251");
        assert_eq!(name(0x0409, false), "windows-1252");
        assert_eq!(name(0, true), "Shift_JIS");
    }

    #[test]
    fn cp1252_maps_smart_quotes() {
        assert_eq!(cp1252(0x93), '\u{201C}');
        assert_eq!(cp1252(0xE9), 'é');
    }
}
