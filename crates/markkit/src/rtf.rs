//! RTF (Rich Text Format) → IR.
//!
//! Decisions:
//! - Hand-written tokenizer over bytes (no dependency): RTF is a flat stream of
//!   groups, control words and text, and we need only a small subset. Group nesting
//!   is capped by `max_nesting_depth`; the deadline is checked in the main loop.
//! - Text: `\'hh` bytes decode with the current font's `\fcharset` code page, else the
//!   document's `\ansicpg` (windows-1252 by default) via `encoding_rs`; `\uN` is Unicode
//!   and skips the next `\ucN` fallback characters.
//! - Structure: `\par` paragraphs; headings from `\outlinelevelN` or a stylesheet name
//!   `heading N` / `Title`; lists from `\ls`/`\ilvl` (or old `\pnlvl`), ordered when
//!   the `\listtext` marker has a digit; tables from `\intbl` `\cell` `\row` (first row
//!   header, nested cells flattened); `HYPERLINK` fields → links; `\b` `\i` `\strike`.
//! - Skipped: font/colour tables, pictures, objects, headers/footers, footnotes,
//!   annotations, unknown `\*` destinations, hidden text (`\v`, unless
//!   `include_hidden_content`). The `{\info{\title …}}` becomes the title.

use std::collections::HashMap;
use std::rc::Rc;

use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::{Warning, WarningCode};
use crate::ir::{Document, Node};
use crate::limits::{Budget, LimitExceeded, LimitKind};
use crate::richtext::{
    Fmt, ListEntry, Seg, build_inline, build_list, heading_from_name, hyperlink, table,
};

/// Result of parsing an RTF document.
pub(crate) struct RtfOutput {
    pub doc: Document,
    pub warnings: Vec<Warning>,
    pub title: Option<String>,
    pub paragraphs: usize,
    pub tables: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dest {
    Body,
    Skip,
    Fonts,
    Styles,
    Info,
    Title,
    FieldInst,
    ListText,
}

#[derive(Clone)]
struct State {
    dest: Dest,
    fmt: Fmt,
    hidden: bool,
    uc: usize,
    font: Option<i32>,
    link: Option<Rc<str>>,
    /// Style being defined (stylesheet subgroup).
    style_def: Option<i32>,
}

#[derive(Default)]
struct Para {
    outline: Option<u8>,
    style: Option<i32>,
    in_table: bool,
    list_level: Option<u32>,
}

const DESTINATIONS_SKIPPED: &[&str] = &[
    "colortbl",
    "pict",
    "object",
    "objdata",
    "header",
    "headerl",
    "headerr",
    "headerf",
    "footer",
    "footerl",
    "footerr",
    "footerf",
    "footnote",
    "annotation",
    "atnid",
    "atnauthor",
    "atrfstart",
    "atrfend",
    "xe",
    "tc",
    "bkmkstart",
    "bkmkend",
    "listtable",
    "listoverridetable",
    "revtbl",
    "rsidtbl",
    "generator",
    "xmlnstbl",
    "themedata",
    "colorschememapping",
    "datastore",
    "latentstyles",
    "pgdsctbl",
    "shp",
    "shpinst",
    "shppict",
    "nonshppict",
    "fldtype",
    "filetbl",
    "stylesheet_skip",
    "pn",
    "pntxta",
    "pntxtb",
    "nesttableprops",
    "do",
    "template",
    "userprops",
    "docvar",
    "mmathPr",
    "wgrffmtfilter",
    "ftnsep",
    "ftnsepc",
    "ftncn",
    "aftnsep",
    "aftnsepc",
    "aftncn",
];

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
    budget: &'a Budget,
    include_hidden: bool,
    hidden_skipped: usize,
    over_budget: bool,

    state: State,
    stack: Vec<State>,
    ignorable_next: bool,
    /// The next control word is the group's first (destination position).
    group_start: bool,

    codepage: u16,
    default_font: Option<i32>,
    fonts: HashMap<i32, u16>,
    font_def: Option<i32>,
    styles: HashMap<i32, String>,
    style_name: String,
    pending: Vec<u8>,
    skip_fallback: usize,

    field_inst: Vec<(usize, String)>,
    title: String,

    segs: Vec<Seg>,
    para: Para,
    list_marker: String,
    blocks: Vec<Node>,
    list: Vec<ListEntry>,
    rows: Vec<Vec<Vec<Node>>>,
    row: Vec<Vec<Node>>,
    cell: Vec<Node>,
    paragraphs: usize,
    tables: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8], config: &MarkkitBuilder, budget: &'a Budget) -> Self {
        Self {
            bytes,
            pos: 0,
            max_depth: config.limits.nesting_depth(),
            budget,
            include_hidden: config.include_hidden_content,
            hidden_skipped: 0,
            over_budget: false,
            state: State {
                dest: Dest::Body,
                fmt: Fmt::default(),
                hidden: false,
                uc: 1,
                font: None,
                link: None,
                style_def: None,
            },
            stack: Vec::new(),
            ignorable_next: false,
            group_start: false,
            codepage: 1252,
            default_font: None,
            fonts: HashMap::new(),
            font_def: None,
            styles: HashMap::new(),
            style_name: String::new(),
            pending: Vec::new(),
            skip_fallback: 0,
            field_inst: Vec::new(),
            title: String::new(),
            segs: Vec::new(),
            para: Para::default(),
            list_marker: String::new(),
            blocks: Vec::new(),
            list: Vec::new(),
            rows: Vec::new(),
            row: Vec::new(),
            cell: Vec::new(),
            paragraphs: 0,
            tables: 0,
        }
    }

    fn run(&mut self) -> Result<(), Error> {
        while self.pos < self.bytes.len() {
            if self.budget.expired() {
                self.budget.check_time()?;
            }
            if self.over_budget {
                self.budget.add_nodes(0)?;
            }
            let b = self.bytes[self.pos];
            match b {
                b'{' => {
                    self.flush_bytes();
                    self.pos += 1;
                    if self.stack.len() >= self.max_depth {
                        return Err(Error::ResourceLimit(LimitExceeded::new(
                            LimitKind::MaxNestingDepth,
                            format!("RTF groups nested deeper than {}", self.max_depth),
                        )));
                    }
                    self.stack.push(self.state.clone());
                    self.state.style_def = None;
                    self.group_start = true;
                }
                b'}' => {
                    self.flush_bytes();
                    self.pos += 1;
                    self.close_group();
                    self.group_start = false;
                }
                b'\\' => {
                    self.pos += 1;
                    self.control();
                }
                b'\r' | b'\n' => self.pos += 1,
                _ => {
                    let start = self.pos;
                    while self.pos < self.bytes.len()
                        && !matches!(self.bytes[self.pos], b'{' | b'}' | b'\\' | b'\r' | b'\n')
                    {
                        self.pos += 1;
                    }
                    self.group_start = false;
                    for i in start..self.pos {
                        if self.skip_fallback > 0 {
                            self.skip_fallback -= 1;
                            continue;
                        }
                        self.pending.push(self.bytes[i]);
                    }
                }
            }
        }
        self.flush_bytes();
        self.end_paragraph();
        self.flush_table();
        self.flush_list();
        Ok(())
    }

    fn close_group(&mut self) {
        if self.state.dest == Dest::Styles {
            if let Some(id) = self.state.style_def.take() {
                let name = self
                    .style_name
                    .trim()
                    .trim_end_matches(';')
                    .trim()
                    .to_string();
                self.styles.insert(id, name);
            }
            self.style_name.clear();
        }
        if self.state.dest == Dest::ListText {
            // Marker captured; nothing else to do.
        }
        let depth = self.stack.len();
        self.field_inst.retain(|(d, _)| *d < depth);
        if let Some(prev) = self.stack.pop() {
            self.state = prev;
        }
    }

    fn control(&mut self) {
        let Some(&c) = self.bytes.get(self.pos) else {
            return;
        };
        if c.is_ascii_alphabetic() {
            let start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic() {
                self.pos += 1;
            }
            let word = std::str::from_utf8(&self.bytes[start..self.pos])
                .unwrap_or("")
                .to_string();
            let mut param: Option<i32> = None;
            let num_start = self.pos;
            if self.bytes.get(self.pos) == Some(&b'-') {
                self.pos += 1;
            }
            while self.pos < self.bytes.len()
                && self.bytes[self.pos].is_ascii_digit()
                && self.pos - num_start < 10
            {
                self.pos += 1;
            }
            if self.pos > num_start && !(self.pos == num_start + 1 && self.bytes[num_start] == b'-')
            {
                param = std::str::from_utf8(&self.bytes[num_start..self.pos])
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(|v| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
            } else {
                self.pos = num_start;
            }
            if self.bytes.get(self.pos) == Some(&b' ') {
                self.pos += 1;
            }
            let first = std::mem::replace(&mut self.group_start, false);
            self.word(&word, param, first);
            return;
        }
        self.pos += 1;
        self.group_start = false;
        match c {
            b'\'' => {
                let hex = self.bytes.get(self.pos..self.pos + 2);
                if let Some(v) = hex
                    .and_then(|h| std::str::from_utf8(h).ok())
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    self.pos += 2;
                    if self.skip_fallback > 0 {
                        self.skip_fallback -= 1;
                    } else {
                        self.pending.push(v);
                    }
                }
            }
            b'*' => self.ignorable_next = true,
            b'\\' | b'{' | b'}' => self.text_byte(c),
            b'~' => self.text("\u{a0}"),
            b'_' => self.text("-"),
            b'-' => {}
            b'\r' | b'\n' => self.paragraph_end(),
            b'\t' => self.text(" "),
            _ => {}
        }
    }

    fn text_byte(&mut self, b: u8) {
        if self.skip_fallback > 0 {
            self.skip_fallback -= 1;
            return;
        }
        self.pending.push(b);
    }

    fn word(&mut self, word: &str, param: Option<i32>, first: bool) {
        let ignorable = std::mem::replace(&mut self.ignorable_next, false);
        let on = param.is_none_or(|p| p != 0);
        // Destinations.
        if first || ignorable {
            let dest = match word {
                "fonttbl" => Some(Dest::Fonts),
                "stylesheet" => Some(Dest::Styles),
                "info" => Some(Dest::Info),
                "title" if self.state.dest == Dest::Info => Some(Dest::Title),
                "fldinst" => Some(Dest::FieldInst),
                "listtext" | "pntext" => {
                    self.list_marker.clear();
                    Some(Dest::ListText)
                }
                "fldrslt" => {
                    self.flush_bytes();
                    let link = self
                        .field_inst
                        .last()
                        .and_then(|(_, inst)| hyperlink(inst))
                        .map(Rc::from);
                    if link.is_some() {
                        self.state.link = link;
                    }
                    None
                }
                w if DESTINATIONS_SKIPPED.contains(&w) => Some(Dest::Skip),
                _ if ignorable => Some(Dest::Skip),
                _ => None,
            };
            if let Some(dest) = dest {
                self.flush_bytes();
                if self.state.dest != Dest::Skip {
                    self.state.dest = dest;
                }
                return;
            }
        }
        if self.state.dest == Dest::Skip {
            return;
        }
        match word {
            "rtf" => {}
            "ansi" => self.codepage = 1252,
            "mac" => self.codepage = 10000,
            "pc" => self.codepage = 437,
            "pca" => self.codepage = 850,
            "ansicpg" => {
                if let Some(p) = param.and_then(|p| u16::try_from(p).ok()) {
                    self.codepage = p;
                }
            }
            "deff" => self.default_font = param,
            "f" => {
                self.flush_bytes();
                if self.state.dest == Dest::Fonts {
                    self.font_def = param;
                } else {
                    self.state.font = param;
                }
            }
            "fcharset" if self.state.dest == Dest::Fonts => {
                if let (Some(font), Some(cp)) = (self.font_def, param.and_then(charset_codepage)) {
                    self.fonts.insert(font, cp);
                }
            }
            "cpg" if self.state.dest == Dest::Fonts => {
                if let (Some(font), Some(cp)) = (self.font_def, param)
                    && let Ok(cp) = u16::try_from(cp)
                {
                    self.fonts.insert(font, cp);
                }
            }
            "s" if self.state.dest == Dest::Styles => self.state.style_def = param,
            "s" => self.para.style = param,
            "uc" => self.state.uc = param.unwrap_or(1).clamp(0, 16) as usize,
            "u" => {
                if let Some(p) = param {
                    self.flush_bytes();
                    let code = if p < 0 { p + 65536 } else { p } as u32;
                    if let Some(ch) = char::from_u32(code) {
                        self.text(&ch.to_string());
                    }
                    self.skip_fallback = self.state.uc;
                }
            }
            "par" | "sect" => self.paragraph_end(),
            "pard" => {
                self.flush_bytes();
                self.para = Para::default();
            }
            "plain" => {
                self.flush_bytes();
                self.state.fmt = Fmt::default();
                self.state.hidden = false;
            }
            "b" => self.set_fmt(|f| f.bold = on),
            "i" => self.set_fmt(|f| f.italic = on),
            "strike" | "striked" => self.set_fmt(|f| f.strike = on),
            "v" => {
                self.flush_bytes();
                self.state.hidden = on;
            }
            "line" => {
                self.flush_bytes();
                self.push_break();
            }
            "tab" => self.text(" "),
            "emdash" => self.text("—"),
            "endash" => self.text("–"),
            "bullet" => self.text("•"),
            "lquote" => self.text("‘"),
            "rquote" => self.text("’"),
            "ldblquote" => self.text("“"),
            "rdblquote" => self.text("”"),
            "emspace" | "enspace" | "qmspace" => self.text(" "),
            "outlinelevel" => {
                self.para.outline = param.and_then(|p| u8::try_from(p).ok()).filter(|&o| o < 9)
            }
            "intbl" => self.para.in_table = true,
            "ls" => {
                if self.para.list_level.is_none() {
                    self.para.list_level = Some(0);
                }
            }
            "ilvl" | "pnlvl" => self.para.list_level = Some(param.unwrap_or(0).clamp(0, 8) as u32),
            "pnlvlblt" | "pnlvlbody" => {
                if self.para.list_level.is_none() {
                    self.para.list_level = Some(0);
                }
            }
            "cell" => {
                self.paragraph_end();
                let cell = std::mem::take(&mut self.cell);
                self.row.push(cell);
            }
            "nestcell" | "nestrow" => self.text(" "),
            "row" => {
                self.paragraph_end();
                if !self.cell.is_empty() {
                    let cell = std::mem::take(&mut self.cell);
                    self.row.push(cell);
                }
                let row = std::mem::take(&mut self.row);
                if !row.is_empty() {
                    self.flush_list();
                    self.rows.push(row);
                }
            }
            "field" => self.field_inst.push((self.stack.len(), String::new())),
            _ => {}
        }
    }

    fn set_fmt(&mut self, f: impl FnOnce(&mut Fmt)) {
        self.flush_bytes();
        f(&mut self.state.fmt);
    }

    fn codepage_now(&self) -> u16 {
        self.state
            .font
            .or(self.default_font)
            .and_then(|f| self.fonts.get(&f).copied())
            .unwrap_or(self.codepage)
    }

    fn flush_bytes(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let bytes = std::mem::take(&mut self.pending);
        let text = decode(&bytes, self.codepage_now());
        self.text(&text);
    }

    fn text(&mut self, s: &str) {
        if !self.pending.is_empty() {
            let bytes = std::mem::take(&mut self.pending);
            let text = decode(&bytes, self.codepage_now());
            self.text(&text);
        }
        match self.state.dest {
            Dest::Skip | Dest::Fonts | Dest::Info => {}
            Dest::Styles => self.style_name.push_str(s),
            Dest::Title => self.title.push_str(s),
            Dest::FieldInst => {
                if let Some((_, inst)) = self.field_inst.last_mut()
                    && inst.len() < 4096
                {
                    inst.push_str(s);
                }
            }
            Dest::ListText => self.list_marker.push_str(s),
            Dest::Body => {
                if self.state.hidden && !self.include_hidden {
                    self.hidden_skipped += 1;
                    return;
                }
                // THREAT[T11]: terminal escapes and other controls never reach output.
                let cleaned: String;
                let s = if s.chars().any(char::is_control) {
                    cleaned = s
                        .chars()
                        .map(|c| if c == '\t' { ' ' } else { c })
                        .filter(|c| !c.is_control())
                        .collect();
                    cleaned.as_str()
                } else {
                    s
                };
                let (fmt, link) = (self.state.fmt, self.state.link.clone());
                if let Some(last) = self.segs.last_mut()
                    && !last.brk
                    && last.fmt == fmt
                    && last.link == link
                {
                    last.text.push_str(s);
                    return;
                }
                self.segs.push(Seg {
                    text: s.to_string(),
                    fmt,
                    link,
                    brk: false,
                });
            }
        }
    }

    fn push_break(&mut self) {
        if self.state.dest == Dest::Body {
            self.segs.push(Seg {
                text: String::new(),
                fmt: Fmt::default(),
                link: self.state.link.clone(),
                brk: true,
            });
        }
    }

    fn paragraph_end(&mut self) {
        self.flush_bytes();
        if self.state.dest != Dest::Body {
            return;
        }
        self.end_paragraph();
    }

    fn end_paragraph(&mut self) {
        let segs = std::mem::take(&mut self.segs);
        let content = build_inline(segs);
        let marker = std::mem::take(&mut self.list_marker);
        if self.para.in_table {
            if !content.is_empty() {
                if !self.cell.is_empty() {
                    self.cell.push(Node::Text(" ".into()));
                }
                self.cell.extend(content);
            }
            return;
        }
        if content.is_empty() {
            return;
        }
        self.flush_table();
        self.paragraphs += 1;
        if self.budget.add_nodes(content.len() + 1).is_err() {
            self.over_budget = true;
        }
        let heading = self.para.outline.map(|o| (o + 1).min(6)).or_else(|| {
            self.para
                .style
                .and_then(|s| self.styles.get(&s))
                .and_then(|n| heading_from_name(n))
        });
        if let Some(level) = heading {
            self.flush_list();
            self.blocks.push(Node::Heading {
                level,
                children: content,
                source: None,
            });
            return;
        }
        if let Some(level) = self.para.list_level {
            let ordered = marker.chars().any(|c| c.is_ascii_digit())
                || marker.trim().trim_end_matches(['.', ')']).chars().count() == 1
                    && marker
                        .trim()
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic());
            self.list.push(ListEntry {
                level,
                ordered,
                content,
            });
            return;
        }
        self.flush_list();
        self.blocks.push(Node::Paragraph {
            children: content,
            source: None,
        });
    }

    fn flush_list(&mut self) {
        if self.list.is_empty() {
            return;
        }
        let entries = std::mem::take(&mut self.list);
        let mut pos = 0;
        while pos < entries.len() {
            let level = entries[pos].level;
            self.blocks.push(build_list(&entries, &mut pos, level));
        }
    }

    fn flush_table(&mut self) {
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

fn charset_codepage(charset: i32) -> Option<u16> {
    Some(match charset {
        0 => 1252,
        2 => return None, // Symbol
        77 => 10000,
        128 => 932,
        129 => 949,
        130 => 1361,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        255 => 437,
        _ => return None,
    })
}

fn decode(bytes: &[u8], codepage: u16) -> String {
    let encoding = match codepage {
        65001 => encoding_rs::UTF_8,
        437 | 850 => {
            return bytes
                .iter()
                .map(|&b| if b < 0x80 { b as char } else { '\u{FFFD}' })
                .collect();
        }
        10000 => encoding_rs::MACINTOSH,
        874 => encoding_rs::WINDOWS_874,
        932 => encoding_rs::SHIFT_JIS,
        936 => encoding_rs::GBK,
        949 => encoding_rs::EUC_KR,
        950 => encoding_rs::BIG5,
        1250 => encoding_rs::WINDOWS_1250,
        1251 => encoding_rs::WINDOWS_1251,
        1253 => encoding_rs::WINDOWS_1253,
        1254 => encoding_rs::WINDOWS_1254,
        1255 => encoding_rs::WINDOWS_1255,
        1256 => encoding_rs::WINDOWS_1256,
        1257 => encoding_rs::WINDOWS_1257,
        1258 => encoding_rs::WINDOWS_1258,
        _ => encoding_rs::WINDOWS_1252,
    };
    encoding.decode_without_bom_handling(bytes).0.into_owned()
}

/// Parse an RTF document.
pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<RtfOutput, Error> {
    if !crate::format::looks_like_rtf(bytes) {
        return Err(Error::RtfExtract(
            "not an RTF document (no `{\\rtf`)".into(),
        ));
    }
    let mut parser = Parser::new(bytes, config, budget);
    parser.run()?;
    let mut warnings = Vec::new();
    if parser.hidden_skipped > 0 {
        warnings.push(Warning::new(
            WarningCode::HiddenContentSkipped,
            format!("{} hidden RTF text runs skipped", parser.hidden_skipped),
        ));
    }
    let title = Some(parser.title.trim().to_string()).filter(|t| !t.is_empty());
    Ok(RtfOutput {
        doc: Document::new(parser.blocks),
        warnings,
        title,
        paragraphs: parser.paragraphs,
        tables: parser.tables,
    })
}
