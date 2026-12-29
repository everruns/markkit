//! PDF font → Unicode mapping and glyph widths for the text layer.
//!
//! Decision: Unicode comes from, in order, the font's `ToUnicode` CMap, the
//! simple-font encoding (`/Encoding` base + `/Differences` glyph names resolved
//! through an Adobe Glyph List subset), and finally WinAnsi for simple fonts
//! with no usable encoding. Composite (Type0) fonts map codes to CIDs through
//! their `/Encoding` CMap (Identity, an embedded stream, or, with `pdf-cjk`, a
//! predefined Adobe CMap such as `90ms-RKSJ-H`); codes `ToUnicode` lacks fall
//! back to the Adobe CJK ordering's CID → Unicode table (`pdf-cjk`, see
//! `cjk.rs`). Composite fonts with neither carry no reliable Unicode mapping;
//! their text is dropped and reported via the `pdf_unmapped_font` warning
//! instead of emitting CID garbage.
//!
//! How many bytes form a code is decided by the font, never by `ToUnicode`
//! (ISO 32000-1, 9.4.3 and 9.7.6.2): one byte in simple fonts, the codespace of the
//! `/Encoding` CMap in composite fonts. Producers get the `ToUnicode` codespace
//! wrong in both directions, so it only counts if the encoding does not tell.
//!
//! CMap `bfrange`s are kept as ranges (never expanded) and looked up by binary
//! search, so a `<0000> <FFFFFFFF>` range costs nothing.

use std::cmp::Reverse;
use std::collections::HashMap;
#[cfg(feature = "pdf-cjk")]
use std::sync::Arc;

use hayro_syntax::object::{Array, Dict, Name, Object, Stream};

#[cfg(feature = "pdf-cjk")]
use super::cjk;
use super::guard::{self, Kind};

/// One decoded character code.
pub(crate) struct Glyph {
    pub text: Option<String>,
    /// Advance in text-space units (glyph width / 1000).
    pub width: f32,
    /// Single-byte code 32 (word spacing applies).
    pub is_space: bool,
}

pub(crate) struct Font {
    cmap: Option<CMap>,
    simple: Option<Vec<Option<String>>>,
    composite: bool,
    /// Splits strings of composite fonts into codes; unused for simple fonts.
    codespace: Vec<CodeRange>,
    /// Composite fonts: code → CID (widths are keyed by CID).
    cids: Cids,
    /// Composite fonts: CID → Unicode when `ToUnicode` has no entry.
    #[cfg(feature = "pdf-cjk")]
    ordering: Option<cjk::Ordering>,
    first_char: u32,
    widths: Vec<f32>,
    cid_widths: Vec<(u32, u32, f32)>,
    default_width: f32,
    /// Composite font with neither ToUnicode nor a known ordering: text
    /// cannot be mapped.
    pub unmapped: bool,
    pub name: String,
    pub bold: bool,
    pub italic: bool,
}

impl Font {
    pub(crate) fn load(dict: &Dict<'_>, cap: usize) -> Self {
        let subtype = name_of(dict.get::<Name<'_>>(b"Subtype"));
        let composite = subtype == "Type0";
        let cmap = dict
            .get::<Stream<'_>>(b"ToUnicode")
            .and_then(|s| decode_stream(&s, cap))
            .map(|d| CMap::parse(&d));
        let name = name_of(dict.get::<Name<'_>>(b"BaseFont"));

        let mut font = Font {
            cmap,
            simple: None,
            composite,
            codespace: Vec::new(),
            cids: Cids::Code,
            #[cfg(feature = "pdf-cjk")]
            ordering: None,
            first_char: 0,
            widths: Vec::new(),
            cid_widths: Vec::new(),
            default_width: 0.5,
            unmapped: false,
            bold: name.to_ascii_lowercase().contains("bold")
                || name.to_ascii_lowercase().contains("black"),
            italic: name.to_ascii_lowercase().contains("italic")
                || name.to_ascii_lowercase().contains("oblique"),
            name,
        };

        if composite {
            (font.codespace, font.cids) = encoding(dict, cap);
            if font.codespace.is_empty()
                && let Some(cmap) = &font.cmap
            {
                font.codespace = cmap.codespace.clone();
            }
            let desc = dict
                .get::<Array<'_>>(b"DescendantFonts")
                .and_then(|a| a.iter::<Dict<'_>>().next());
            #[cfg(feature = "pdf-cjk")]
            {
                font.ordering = font.cids.ordering().or_else(|| {
                    if matches!(font.cids, Cids::Unknown) {
                        return None;
                    }
                    let info = desc.as_ref()?.get::<Dict<'_>>(b"CIDSystemInfo")?;
                    let s = |k: &[u8]| {
                        info.get::<hayro_syntax::object::String<'_>>(k)
                            .map(|v| v.as_bytes().to_vec())
                    };
                    cjk::Ordering::from_registry_ordering(&s(b"Registry")?, &s(b"Ordering")?)
                });
            }
            if let Some(desc) = desc {
                font.default_width = desc.get::<f32>(b"DW").unwrap_or(1000.0) / 1000.0;
                if let Some(w) = desc.get::<Array<'_>>(b"W") {
                    font.cid_widths = parse_cid_widths(&w);
                }
            } else {
                font.default_width = 1.0;
            }
            font.unmapped = font.cmap.as_ref().is_none_or(|c| c.is_empty());
            #[cfg(feature = "pdf-cjk")]
            {
                font.unmapped &= font.ordering.is_none();
            }
        } else {
            font.simple = Some(simple_encoding(dict));
            font.first_char = dict.get::<u32>(b"FirstChar").unwrap_or(0);
            if let Some(w) = dict.get::<Array<'_>>(b"Widths") {
                font.widths = w
                    .iter::<Object<'_>>()
                    .take(256)
                    .map(|o| o.into_f32().unwrap_or(0.0) / 1000.0)
                    .collect();
            }
            if let Some(mw) = dict
                .get::<Dict<'_>>(b"FontDescriptor")
                .and_then(|d| d.get::<f32>(b"MissingWidth"))
                .filter(|w| *w > 0.0)
            {
                font.default_width = mw / 1000.0;
            }
        }
        font
    }

    /// Fallback for a missing / unloadable font: single-byte WinAnsi.
    pub(crate) fn fallback() -> Self {
        Font {
            cmap: None,
            simple: Some(to_strings(base_table(BaseEncoding::WinAnsi))),
            composite: false,
            codespace: Vec::new(),
            cids: Cids::Code,
            #[cfg(feature = "pdf-cjk")]
            ordering: None,
            first_char: 0,
            widths: Vec::new(),
            cid_widths: Vec::new(),
            default_width: 0.5,
            unmapped: false,
            name: String::new(),
            bold: false,
            italic: false,
        }
    }

    pub(crate) fn decode(&self, bytes: &[u8], out: &mut Vec<Glyph>) {
        let mut i = 0;
        while i < bytes.len() {
            let len = self.code_len(&bytes[i..]);
            let code = bytes[i..i + len]
                .iter()
                .fold(0u32, |a, &b| (a << 8) | b as u32);
            // Simple fonts: the width index is the code itself.
            let cid = if self.composite {
                self.cids.cid(code, len as u8)
            } else {
                code
            };
            i += len;
            let text = match self.cmap.as_ref().and_then(|c| c.lookup(code)) {
                Some(s) => Some(s),
                None if self.composite => self.ordering_text(cid),
                None => self
                    .simple
                    .as_ref()
                    .and_then(|t| t[(code & 0xFF) as usize].clone()),
            };
            out.push(Glyph {
                text,
                width: self.width(cid),
                is_space: len == 1 && code == 32,
            });
        }
    }

    #[cfg(feature = "pdf-cjk")]
    fn ordering_text(&self, cid: u32) -> Option<String> {
        self.ordering.as_ref()?.text(cid)
    }

    #[cfg(not(feature = "pdf-cjk"))]
    fn ordering_text(&self, _cid: u32) -> Option<String> {
        None
    }

    fn code_len(&self, rest: &[u8]) -> usize {
        if self.composite {
            code_len(&self.codespace, rest)
        } else {
            1
        }
    }

    /// `code` is the CID for composite fonts, the byte for simple ones.
    fn width(&self, code: u32) -> f32 {
        if self.composite {
            let i = self.cid_widths.partition_point(|&(lo, _, _)| lo <= code);
            if i > 0 {
                let (lo, hi, w) = self.cid_widths[i - 1];
                if (lo..=hi).contains(&code) {
                    return w;
                }
            }
            return self.default_width;
        }
        code.checked_sub(self.first_char)
            .and_then(|i| self.widths.get(i as usize))
            .copied()
            .filter(|w| *w > 0.0)
            .unwrap_or(self.default_width)
    }
}

pub(crate) fn name_of(n: Option<Name<'_>>) -> String {
    n.map(|n| n.as_str().to_string()).unwrap_or_default()
}

/// Decode a stream through the bounded decoders (never hayro's `decoded()`).
pub(crate) fn decode_stream(s: &Stream<'_>, cap: usize) -> Option<Vec<u8>> {
    let chain: Vec<Kind> = s.filters().into_iter().map(Kind::from_filter).collect();
    if chain.contains(&Kind::Image) {
        return None;
    }
    guard::decode(&chain, &s.raw_data(), cap).ok()
}

// ─── Codespaces ─────────────────────────────────────────────────────

/// (code length in bytes, first code, last code). A code is inside if each of
/// its bytes is between the bytes of the two at the same position.
type CodeRange = (u8, u32, u32);

/// Every code of a string is compared to all ranges, so their number multiplies
/// the time of a hostile file. Seven is the most seen in a real one.
const MAX_CODESPACE_RANGES: usize = 16;

/// Length of the next code. If no range contains it, the range that matches the
/// most leading bytes decides, then the shortest one (ISO 32000-1, 9.7.6.3).
fn code_len(codespace: &[CodeRange], rest: &[u8]) -> usize {
    codespace
        .iter()
        .map(|&(len, lo, hi)| {
            let len = usize::from(len);
            let (lo, hi) = (lo.to_be_bytes(), hi.to_be_bytes());
            let matched = rest
                .iter()
                .zip(lo[4 - len..].iter().zip(&hi[4 - len..]))
                .take_while(|&(b, (lo, hi))| (lo..=hi).contains(&b))
                .count();
            (matched == len, matched, Reverse(len))
        })
        .max()
        .map_or(2, |(_, _, Reverse(len))| len)
        .min(rest.len())
}

/// How a composite font's codes become CIDs.
enum Cids {
    /// Identity: the CID is the code.
    Code,
    /// A CMap name we do not know: codes are not CIDs of any ordering, so
    /// text stays unmapped (widths still index by code, as before).
    Unknown,
    /// A predefined Adobe CMap (`pdf-cjk`).
    #[cfg(feature = "pdf-cjk")]
    Predefined(Arc<hayro_cmap::CMap>),
    /// An embedded CMap stream: its own `cidrange`/`cidchar`s, then the
    /// predefined CMap it names in `usecmap` (`pdf-cjk`).
    Embedded {
        ranges: Vec<CidRange>,
        #[cfg(feature = "pdf-cjk")]
        base: Option<Arc<hayro_cmap::CMap>>,
    },
}

impl Cids {
    fn cid(&self, code: u32, len: u8) -> u32 {
        match self {
            Cids::Code | Cids::Unknown => code,
            #[cfg(feature = "pdf-cjk")]
            Cids::Predefined(c) => cjk::cid(c, code, len).unwrap_or(0),
            Cids::Embedded {
                ranges,
                #[cfg(feature = "pdf-cjk")]
                base,
            } => {
                if let Some(cid) = lookup_cid(ranges, code, len) {
                    return cid;
                }
                #[cfg(feature = "pdf-cjk")]
                if let Some(base) = base {
                    return cjk::cid(base, code, len).unwrap_or(0);
                }
                // No cidranges at all: treat like Identity (previous behavior).
                if ranges.is_empty() { code } else { 0 }
            }
        }
    }

    #[cfg(feature = "pdf-cjk")]
    fn ordering(&self) -> Option<cjk::Ordering> {
        let cmap = match self {
            Cids::Predefined(c) => c,
            Cids::Embedded { base: Some(c), .. } => c,
            _ => return None,
        };
        cjk::Ordering::from_family(&cjk::collection_of(cmap)?)
    }
}

/// Codespace and code → CID mapping of a composite font's `/Encoding`; the
/// codespace is empty if missing or unknown. Without `pdf-cjk` only Identity
/// is known among the predefined CMaps.
fn encoding(dict: &Dict<'_>, cap: usize) -> (Vec<CodeRange>, Cids) {
    if let Some(name) = dict.get::<Name<'_>>(b"Encoding") {
        return match name.as_str() {
            "Identity-H" | "Identity-V" => (vec![(2, 0, 0xFFFF)], Cids::Code),
            #[cfg(feature = "pdf-cjk")]
            other => match cjk::predefined(other.as_bytes()) {
                Some(c) => (cjk::codespace(&c), Cids::Predefined(c)),
                None => (Vec::new(), Cids::Unknown),
            },
            #[cfg(not(feature = "pdf-cjk"))]
            _ => (Vec::new(), Cids::Unknown),
        };
    }
    let Some(cmap) = dict
        .get::<Stream<'_>>(b"Encoding")
        .and_then(|s| decode_stream(&s, cap))
        .map(|d| CMap::parse(&d))
    else {
        return (Vec::new(), Cids::Code);
    };
    #[cfg(feature = "pdf-cjk")]
    let base = cmap.usecmap.as_deref().and_then(cjk::predefined);
    #[cfg(feature = "pdf-cjk")]
    let codespace = match &base {
        Some(base) if cmap.codespace.is_empty() => cjk::codespace(base),
        _ => cmap.codespace,
    };
    #[cfg(not(feature = "pdf-cjk"))]
    let codespace = cmap.codespace;
    let mut ranges = cmap.cids;
    ranges.sort_by_key(|r| (r.0, r.1));
    (
        codespace,
        Cids::Embedded {
            ranges,
            #[cfg(feature = "pdf-cjk")]
            base,
        },
    )
}

/// (code length, first code, last code, CID of the first code).
type CidRange = (u8, u32, u32, u32);

/// Bounds the `cidrange`/`cidchar` entries kept from one embedded CMap;
/// Adobe's largest predefined CMaps have about 20,000.
const MAX_CID_RANGES: usize = 65_536;

fn lookup_cid(ranges: &[CidRange], code: u32, len: u8) -> Option<u32> {
    let i = ranges.partition_point(|r| (r.0, r.1) <= (len, code));
    // Ranges may overlap; check a few preceding candidates.
    ranges[..i]
        .iter()
        .rev()
        .take(8)
        .find(|r| r.0 == len && code <= r.2)
        .and_then(|r| r.3.checked_add(code - r.1))
}

/// `/W` array: `c [w1 w2 ...]` and `c_first c_last w` forms, sorted by start.
fn parse_cid_widths(w: &Array<'_>) -> Vec<(u32, u32, f32)> {
    const MAX: usize = 65_536;
    let items: Vec<Object<'_>> = w.iter::<Object<'_>>().take(MAX * 3).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < items.len() && out.len() < MAX {
        let Some(start) = items[i].clone().into_f32().map(|v| v as u32) else {
            break;
        };
        match items.get(i + 1) {
            Some(Object::Array(arr)) => {
                for (k, o) in arr.iter::<Object<'_>>().take(MAX).enumerate() {
                    let wv = o.into_f32().unwrap_or(0.0) / 1000.0;
                    let c = start.saturating_add(k as u32);
                    out.push((c, c, wv));
                }
                i += 2;
            }
            Some(Object::Number(end)) => {
                let wv = items
                    .get(i + 2)
                    .and_then(|o| o.clone().into_f32())
                    .unwrap_or(0.0)
                    / 1000.0;
                out.push((start, end.as_f64().max(0.0) as u32, wv));
                i += 3;
            }
            _ => break,
        }
    }
    out.sort_by_key(|&(lo, _, _)| lo);
    out
}

// ─── CMaps (ToUnicode, embedded encodings) ──────────────────────────

#[derive(Default)]
struct CMap {
    codespace: Vec<CodeRange>,
    chars: HashMap<u32, String>,
    /// (lo, hi, dst): dst is the UTF-16 for `lo` (last unit incremented), or an
    /// explicit per-code array.
    ranges: Vec<(u32, u32, RangeDst)>,
    /// `cidrange`/`cidchar` entries (embedded `/Encoding` CMaps).
    cids: Vec<CidRange>,
    /// Name given to `usecmap` (resolved only against predefined CMaps).
    usecmap: Option<Vec<u8>>,
}

enum RangeDst {
    Start(Vec<u16>),
    List(Vec<String>),
}

#[derive(Debug, PartialEq)]
enum Tok<'a> {
    Hex(Vec<u8>),
    Word(&'a [u8]),
    Open,
    Close,
}

fn tokens(data: &[u8]) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'%' => {
                while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                    i += 1;
                }
            }
            b'<' if data.get(i + 1) == Some(&b'<') => i += 2,
            b'>' if data.get(i + 1) == Some(&b'>') => i += 2,
            b'<' => {
                let end = data[i..].iter().position(|&b| b == b'>').map(|p| i + p);
                let end = end.unwrap_or(data.len());
                let digits: Vec<u8> = data[i + 1..end]
                    .iter()
                    .filter_map(|b| (*b as char).to_digit(16).map(|d| d as u8))
                    .collect();
                let mut bytes: Vec<u8> = digits
                    .chunks(2)
                    .map(|c| c[0] << 4 | c.get(1).copied().unwrap_or(0))
                    .collect();
                if digits.is_empty() {
                    bytes.clear();
                }
                out.push(Tok::Hex(bytes));
                i = end + 1;
            }
            b'[' => {
                out.push(Tok::Open);
                i += 1;
            }
            b']' => {
                out.push(Tok::Close);
                i += 1;
            }
            b if b.is_ascii_whitespace() => i += 1,
            _ => {
                let start = i;
                while i < data.len()
                    && !data[i].is_ascii_whitespace()
                    && !matches!(data[i], b'<' | b'>' | b'[' | b']' | b'%')
                {
                    i += 1;
                }
                if i == start {
                    i += 1;
                } else {
                    out.push(Tok::Word(&data[start..i]));
                }
            }
        }
    }
    out
}

fn be(bytes: &[u8]) -> u32 {
    bytes.iter().take(4).fold(0u32, |a, &b| (a << 8) | b as u32)
}

fn utf16(bytes: &[u8]) -> Vec<u16> {
    bytes
        .chunks(2)
        .map(|c| u16::from_be_bytes([c[0], c.get(1).copied().unwrap_or(0)]))
        .collect()
}

fn utf16_string(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied())
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

impl CMap {
    fn is_empty(&self) -> bool {
        self.chars.is_empty() && self.ranges.is_empty()
    }

    fn parse(data: &[u8]) -> Self {
        let toks = tokens(data);
        let mut cmap = CMap::default();
        let mut i = 0;
        let hex = |t: Option<&Tok<'_>>| match t {
            Some(Tok::Hex(b)) => Some(b.clone()),
            _ => None,
        };
        let int = |t: Option<&Tok<'_>>| match t {
            Some(Tok::Word(w)) => std::str::from_utf8(w).ok()?.parse::<u32>().ok(),
            _ => None,
        };
        while i < toks.len() {
            match &toks[i] {
                Tok::Word(b"begincodespacerange") => {
                    i += 1;
                    while let (Some(lo), Some(hi)) = (hex(toks.get(i)), hex(toks.get(i + 1))) {
                        if (1..=4).contains(&lo.len())
                            && lo.len() == hi.len()
                            && cmap.codespace.len() < MAX_CODESPACE_RANGES
                        {
                            cmap.codespace.push((lo.len() as u8, be(&lo), be(&hi)));
                        }
                        i += 2;
                    }
                }
                Tok::Word(b"begincidrange") => {
                    i += 1;
                    while let (Some(lo), Some(hi), Some(cid)) =
                        (hex(toks.get(i)), hex(toks.get(i + 1)), int(toks.get(i + 2)))
                    {
                        let (l, h) = (be(&lo), be(&hi));
                        if (1..=4).contains(&lo.len())
                            && lo.len() == hi.len()
                            && h >= l
                            && cmap.cids.len() < MAX_CID_RANGES
                        {
                            cmap.cids.push((lo.len() as u8, l, h, cid));
                        }
                        i += 3;
                    }
                }
                Tok::Word(b"begincidchar") => {
                    i += 1;
                    while let (Some(src), Some(cid)) = (hex(toks.get(i)), int(toks.get(i + 1))) {
                        if (1..=4).contains(&src.len()) && cmap.cids.len() < MAX_CID_RANGES {
                            let c = be(&src);
                            cmap.cids.push((src.len() as u8, c, c, cid));
                        }
                        i += 2;
                    }
                }
                Tok::Word(b"usecmap") => {
                    if let Some(Tok::Word(name)) = i.checked_sub(1).and_then(|p| toks.get(p))
                        && let Some(name) = name.strip_prefix(b"/")
                    {
                        cmap.usecmap = Some(name.to_vec());
                    }
                    i += 1;
                }
                Tok::Word(b"beginbfchar") => {
                    i += 1;
                    while let (Some(src), Some(dst)) = (hex(toks.get(i)), hex(toks.get(i + 1))) {
                        cmap.chars.insert(be(&src), utf16_string(&utf16(&dst)));
                        i += 2;
                    }
                }
                Tok::Word(b"beginbfrange") => {
                    i += 1;
                    while let (Some(lo), Some(hi)) = (hex(toks.get(i)), hex(toks.get(i + 1))) {
                        let (lo, hi) = (be(&lo), be(&hi));
                        match toks.get(i + 2) {
                            Some(Tok::Hex(dst)) => {
                                if hi >= lo && !dst.is_empty() {
                                    cmap.ranges.push((lo, hi, RangeDst::Start(utf16(dst))));
                                }
                                i += 3;
                            }
                            Some(Tok::Open) => {
                                let mut list = Vec::new();
                                i += 3;
                                while let Some(Tok::Hex(d)) = toks.get(i) {
                                    list.push(utf16_string(&utf16(d)));
                                    i += 1;
                                }
                                if toks.get(i) == Some(&Tok::Close) {
                                    i += 1;
                                }
                                if hi >= lo {
                                    cmap.ranges.push((lo, hi, RangeDst::List(list)));
                                }
                            }
                            _ => break,
                        }
                    }
                }
                _ => i += 1,
            }
        }
        cmap.ranges.sort_by_key(|r| r.0);
        cmap
    }

    fn lookup(&self, code: u32) -> Option<String> {
        if let Some(s) = self.chars.get(&code) {
            return Some(s.clone());
        }
        let i = self.ranges.partition_point(|r| r.0 <= code);
        // Ranges may overlap; check a few preceding candidates.
        for (lo, hi, dst) in self.ranges[..i].iter().rev().take(8) {
            if code > *hi {
                continue;
            }
            let off = code - lo;
            return match dst {
                RangeDst::List(l) => l.get(off as usize).cloned(),
                RangeDst::Start(units) => {
                    let mut u = units.clone();
                    let last = u.last_mut()?;
                    *last = last.wrapping_add(off as u16);
                    Some(utf16_string(&u))
                }
            };
        }
        None
    }
}

// ─── Simple-font encodings ──────────────────────────────────────────

#[derive(Clone, Copy)]
enum BaseEncoding {
    Standard,
    WinAnsi,
    MacRoman,
}

fn simple_encoding(dict: &Dict<'_>) -> Vec<Option<String>> {
    let base_of = |n: &str| match n {
        "WinAnsiEncoding" => Some(BaseEncoding::WinAnsi),
        "MacRomanEncoding" => Some(BaseEncoding::MacRoman),
        "StandardEncoding" => Some(BaseEncoding::Standard),
        _ => None,
    };
    // Unknown / absent base: WinAnsi agrees with Standard on printable ASCII and
    // covers the high range that symbolic TrueType fonts usually use.
    let mut base = BaseEncoding::WinAnsi;
    let mut diffs = None;
    if let Some(n) = dict.get::<Name<'_>>(b"Encoding") {
        base = base_of(n.as_str()).unwrap_or(base);
    } else if let Some(enc) = dict.get::<Dict<'_>>(b"Encoding") {
        if let Some(b) = enc
            .get::<Name<'_>>(b"BaseEncoding")
            .and_then(|n| base_of(n.as_str()))
        {
            base = b;
        }
        diffs = enc.get::<Array<'_>>(b"Differences");
    }
    let mut table = to_strings(base_table(base));
    if let Some(diffs) = diffs {
        let mut code: usize = 0;
        for o in diffs.iter::<Object<'_>>().take(1024) {
            match o {
                Object::Number(n) => code = n.as_f64().clamp(0.0, 255.0) as usize,
                Object::Name(n) => {
                    if code < 256 {
                        table[code] = glyph_name_text(n.as_str());
                    }
                    code += 1;
                }
                _ => {}
            }
        }
    }
    table
}

const WIN_ANSI_80: [char; 32] = [
    '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0', '\0', '‘',
    '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\0', 'ž', 'Ÿ',
];

const MAC_ROMAN_80: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø¿¡¬√ƒ≈∆«»…\u{A0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{F8FF}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";

const STANDARD_HIGH: &[(u8, char)] = &[
    (0xA1, '¡'),
    (0xA2, '¢'),
    (0xA3, '£'),
    (0xA4, '⁄'),
    (0xA5, '¥'),
    (0xA6, 'ƒ'),
    (0xA7, '§'),
    (0xA8, '¤'),
    (0xA9, '\''),
    (0xAA, '“'),
    (0xAB, '«'),
    (0xAC, '‹'),
    (0xAD, '›'),
    (0xAE, 'ﬁ'),
    (0xAF, 'ﬂ'),
    (0xB1, '–'),
    (0xB2, '†'),
    (0xB3, '‡'),
    (0xB4, '·'),
    (0xB6, '¶'),
    (0xB7, '•'),
    (0xB8, '‚'),
    (0xB9, '„'),
    (0xBA, '”'),
    (0xBB, '»'),
    (0xBC, '…'),
    (0xBD, '‰'),
    (0xBF, '¿'),
    (0xC1, '`'),
    (0xC2, '´'),
    (0xC3, 'ˆ'),
    (0xC4, '˜'),
    (0xC5, '¯'),
    (0xC6, '˘'),
    (0xC7, '˙'),
    (0xC8, '¨'),
    (0xCA, '˚'),
    (0xCB, '¸'),
    (0xCD, '˝'),
    (0xCE, '˛'),
    (0xCF, 'ˇ'),
    (0xD0, '—'),
    (0xE1, 'Æ'),
    (0xE3, 'ª'),
    (0xE8, 'Ł'),
    (0xE9, 'Ø'),
    (0xEA, 'Œ'),
    (0xEB, 'º'),
    (0xF1, 'æ'),
    (0xF5, 'ı'),
    (0xF8, 'ł'),
    (0xF9, 'ø'),
    (0xFA, 'œ'),
    (0xFB, 'ß'),
];

fn base_table(base: BaseEncoding) -> [Option<char>; 256] {
    let mut t = [None; 256];
    for (c, slot) in t.iter_mut().enumerate().take(0x7F).skip(0x20) {
        *slot = Some(c as u8 as char);
    }
    match base {
        BaseEncoding::WinAnsi => {
            for (i, c) in WIN_ANSI_80.iter().enumerate() {
                t[0x80 + i] = (*c != '\0').then_some(*c);
            }
            for (c, slot) in t.iter_mut().enumerate().skip(0xA0) {
                *slot = char::from_u32(c as u32);
            }
        }
        BaseEncoding::MacRoman => {
            for (i, c) in MAC_ROMAN_80.chars().enumerate() {
                t[0x80 + i] = Some(c);
            }
        }
        BaseEncoding::Standard => {
            t[0x27] = Some('’');
            t[0x60] = Some('‘');
            for &(code, c) in STANDARD_HIGH {
                t[code as usize] = Some(c);
            }
        }
    }
    t
}

/// Glyph names for U+0020..U+007E, then U+00A0..U+00FF.
const ASCII_NAMES: [&str; 95] = [
    "space",
    "exclam",
    "quotedbl",
    "numbersign",
    "dollar",
    "percent",
    "ampersand",
    "quotesingle",
    "parenleft",
    "parenright",
    "asterisk",
    "plus",
    "comma",
    "hyphen",
    "period",
    "slash",
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "colon",
    "semicolon",
    "less",
    "equal",
    "greater",
    "question",
    "at",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "bracketleft",
    "backslash",
    "bracketright",
    "asciicircum",
    "underscore",
    "grave",
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "braceleft",
    "bar",
    "braceright",
    "asciitilde",
];

const LATIN1_NAMES: [&str; 96] = [
    "nbspace",
    "exclamdown",
    "cent",
    "sterling",
    "currency",
    "yen",
    "brokenbar",
    "section",
    "dieresis",
    "copyright",
    "ordfeminine",
    "guillemotleft",
    "logicalnot",
    "sfthyphen",
    "registered",
    "macron",
    "degree",
    "plusminus",
    "twosuperior",
    "threesuperior",
    "acute",
    "mu",
    "paragraph",
    "periodcentered",
    "cedilla",
    "onesuperior",
    "ordmasculine",
    "guillemotright",
    "onequarter",
    "onehalf",
    "threequarters",
    "questiondown",
    "Agrave",
    "Aacute",
    "Acircumflex",
    "Atilde",
    "Adieresis",
    "Aring",
    "AE",
    "Ccedilla",
    "Egrave",
    "Eacute",
    "Ecircumflex",
    "Edieresis",
    "Igrave",
    "Iacute",
    "Icircumflex",
    "Idieresis",
    "Eth",
    "Ntilde",
    "Ograve",
    "Oacute",
    "Ocircumflex",
    "Otilde",
    "Odieresis",
    "multiply",
    "Oslash",
    "Ugrave",
    "Uacute",
    "Ucircumflex",
    "Udieresis",
    "Yacute",
    "Thorn",
    "germandbls",
    "agrave",
    "aacute",
    "acircumflex",
    "atilde",
    "adieresis",
    "aring",
    "ae",
    "ccedilla",
    "egrave",
    "eacute",
    "ecircumflex",
    "edieresis",
    "igrave",
    "iacute",
    "icircumflex",
    "idieresis",
    "eth",
    "ntilde",
    "ograve",
    "oacute",
    "ocircumflex",
    "otilde",
    "odieresis",
    "divide",
    "oslash",
    "ugrave",
    "uacute",
    "ucircumflex",
    "udieresis",
    "yacute",
    "thorn",
    "ydieresis",
];

const EXTRA_NAMES: &[(&str, &str)] = &[
    ("quoteleft", "‘"),
    ("quoteright", "’"),
    ("quotedblleft", "“"),
    ("quotedblright", "”"),
    ("quotesinglbase", "‚"),
    ("quotedblbase", "„"),
    ("endash", "–"),
    ("emdash", "—"),
    ("bullet", "•"),
    ("ellipsis", "…"),
    ("dagger", "†"),
    ("daggerdbl", "‡"),
    ("fi", "fi"),
    ("fl", "fl"),
    ("ff", "ff"),
    ("ffi", "ffi"),
    ("ffl", "ffl"),
    ("trademark", "™"),
    ("minus", "−"),
    ("Euro", "€"),
    ("florin", "ƒ"),
    ("perthousand", "‰"),
    ("guilsinglleft", "‹"),
    ("guilsinglright", "›"),
    ("circumflex", "ˆ"),
    ("tilde", "˜"),
    ("OE", "Œ"),
    ("oe", "œ"),
    ("Scaron", "Š"),
    ("scaron", "š"),
    ("Zcaron", "Ž"),
    ("zcaron", "ž"),
    ("Ydieresis", "Ÿ"),
    ("dotlessi", "ı"),
    ("Lslash", "Ł"),
    ("lslash", "ł"),
    ("fraction", "⁄"),
    ("nonbreakingspace", "\u{A0}"),
    ("middot", "·"),
    ("hyphenminus", "-"),
];

/// Map a glyph name to text (AGL subset + `uniXXXX` / `uXXXX` conventions).
fn glyph_name_text(name: &str) -> Option<String> {
    let base = name.split('.').next().unwrap_or(name);
    if base.is_empty() {
        return None;
    }
    if base.contains('_') {
        let parts: Option<String> = base.split('_').map(glyph_name_text).collect();
        return parts;
    }
    if let Some(i) = ASCII_NAMES.iter().position(|n| *n == base) {
        return Some(((0x20 + i) as u8 as char).to_string());
    }
    if let Some(i) = LATIN1_NAMES.iter().position(|n| *n == base) {
        return char::from_u32(0xA0 + i as u32).map(String::from);
    }
    if let Some((_, s)) = EXTRA_NAMES.iter().find(|(n, _)| *n == base) {
        return Some(s.to_string());
    }
    if let Some(hex) = base.strip_prefix("uni")
        && hex.len() >= 4
        && hex.len() % 4 == 0
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let units: Vec<u16> = (0..hex.len())
            .step_by(4)
            .filter_map(|i| u16::from_str_radix(&hex[i..i + 4], 16).ok())
            .collect();
        return Some(utf16_string(&units));
    }
    if let Some(hex) = base.strip_prefix('u')
        && (4..=6).contains(&hex.len())
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return u32::from_str_radix(hex, 16)
            .ok()
            .and_then(char::from_u32)
            .map(String::from);
    }
    None
}

fn to_strings(t: [Option<char>; 256]) -> Vec<Option<String>> {
    t.iter().map(|c| c.map(String::from)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_roman_table_is_complete() {
        assert_eq!(MAC_ROMAN_80.chars().count(), 128);
    }

    #[test]
    fn glyph_names() {
        let g = |n| glyph_name_text(n);
        assert_eq!(g("A").as_deref(), Some("A"));
        assert_eq!(g("eacute").as_deref(), Some("é"));
        assert_eq!(g("quoteright").as_deref(), Some("’"));
        assert_eq!(g("uni00E9").as_deref(), Some("é"));
        assert_eq!(g("uni00410042").as_deref(), Some("AB"));
        assert_eq!(g("u1F600").as_deref(), Some("😀"));
        assert_eq!(g("a.sc").as_deref(), Some("a"));
        assert_eq!(g("fi").as_deref(), Some("fi"));
        assert_eq!(g("g123"), None);
        assert_eq!(glyph_name_text("f_f_i").as_deref(), Some("ffi"));
    }

    #[test]
    fn cmap_bfchar_bfrange_and_codespace() {
        let cmap = CMap::parse(
            b"1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
              2 beginbfchar <0003> <0020> <0024> <00410042> endbfchar\n\
              2 beginbfrange <0010> <0012> <0061> <0020> <0021> [<0058> <D83DDE00>] endbfrange",
        );
        assert_eq!(cmap.codespace, vec![(2, 0, 0xFFFF)]);
        assert_eq!(cmap.lookup(3).as_deref(), Some(" "));
        assert_eq!(cmap.lookup(0x24).as_deref(), Some("AB"));
        assert_eq!(cmap.lookup(0x11).as_deref(), Some("b"));
        assert_eq!(cmap.lookup(0x21).as_deref(), Some("😀"));
        assert_eq!(cmap.lookup(0x13), None);
    }

    /// Codespace of the CMap 90ms-RKSJ-H (Shift-JIS).
    const SJIS: &[CodeRange] = &[
        (1, 0x00, 0x80),
        (2, 0x8140, 0x9FFC),
        (1, 0xA0, 0xDF),
        (2, 0xE040, 0xFCFC),
    ];

    #[test]
    fn code_length_from_codespace() {
        assert_eq!(code_len(SJIS, b"A\x82\xA0"), 1);
        assert_eq!(code_len(SJIS, b"\x82\xA0A"), 2);
        assert_eq!(code_len(SJIS, b"\xB1\x82\xA0"), 1);
        let utf16 = &[
            (2, 0x0000, 0xD7FF),
            (4, 0xD800_DC00, 0xDBFF_DFFF),
            (2, 0xE000, 0xFFFF),
        ];
        assert_eq!(code_len(utf16, b"\x30\x42\x30\x44"), 2);
        assert_eq!(code_len(utf16, b"\xD8\x40\xDC\x0B"), 4);
    }

    #[test]
    fn code_length_of_invalid_codes() {
        // The best partial match decides, then the shortest range.
        assert_eq!(code_len(SJIS, b"\x81\x20A"), 2);
        assert_eq!(code_len(SJIS, b"\xFFAA"), 1);
        assert_eq!(code_len(&[(2, 0x0100, 0x01FF)], b"\x05\x05\x05"), 2);
        // Never longer than the string, never zero.
        assert_eq!(code_len(SJIS, b"\x81"), 1);
        assert_eq!(code_len(&[(2, 0, 0xFFFF)], b"A"), 1);
        assert_eq!(code_len(&[], b"ABC"), 2);
    }

    #[test]
    fn malformed_codespace_ranges_are_ignored() {
        let cmap = CMap::parse(
            b"begincodespacerange <00> <FFFF> <0000000000> <FFFFFFFFFF> <> <> <20> <7E>",
        );
        assert_eq!(cmap.codespace, vec![(1, 0x20, 0x7E)]);
    }

    #[test]
    fn codespace_ranges_are_capped() {
        // The limit is per CMap, not per block.
        let block = "begincodespacerange <61616100> <61616160> endcodespacerange ";
        let ranges = |n| CMap::parse(block.repeat(n).as_bytes()).codespace.len();
        assert_eq!(ranges(16), 16);
        assert_eq!(ranges(17), 16);
        assert_eq!(ranges(10_000), 16);
        let one_block = format!("begincodespacerange {}", "<00> <FF> ".repeat(10_000));
        assert_eq!(CMap::parse(one_block.as_bytes()).codespace.len(), 16);
    }

    #[test]
    fn cidrange_cidchar_and_usecmap() {
        let mut cmap = CMap::parse(
            b"/90ms-RKSJ-H usecmap 1 begincodespacerange <00> <FF> endcodespacerange\n\
              2 begincidrange <0100> <01FF> 1000 <20> <7E> 1 endcidrange\n\
              1 begincidchar <0300> 7 endcidchar\n\
              1 begincidrange <0010> <0001> 5 endcidrange",
        );
        assert_eq!(cmap.usecmap.as_deref(), Some(&b"90ms-RKSJ-H"[..]));
        // The inverted range is dropped.
        assert_eq!(cmap.cids.len(), 3);
        cmap.cids.sort_by_key(|r| (r.0, r.1));
        assert_eq!(lookup_cid(&cmap.cids, 0x0105, 2), Some(1005));
        assert_eq!(lookup_cid(&cmap.cids, 0x0300, 2), Some(7));
        assert_eq!(lookup_cid(&cmap.cids, 0x41, 1), Some(34));
        // Same value, different code length: no match.
        assert_eq!(lookup_cid(&cmap.cids, 0x41, 2), None);
        assert_eq!(lookup_cid(&cmap.cids, 0x0400, 2), None);
    }

    #[test]
    fn cid_entries_are_capped_and_overflow_is_not_wrapped() {
        let mut data = b"1 begincidrange <00000000> <FFFFFFFF> 4294967295 endcidrange\n".to_vec();
        for _ in 0..MAX_CID_RANGES + 10 {
            data.extend_from_slice(b"1 begincidchar <0001> 1 endcidchar\n");
        }
        let mut cmap = CMap::parse(&data);
        assert_eq!(cmap.cids.len(), MAX_CID_RANGES);
        cmap.cids.sort_by_key(|r| (r.0, r.1));
        let ranges = std::mem::take(&mut cmap.cids);
        assert_eq!(lookup_cid(&ranges, 5, 4), None);
        let cids = Cids::Embedded {
            ranges,
            #[cfg(feature = "pdf-cjk")]
            base: None,
        };
        // Overflow → CID 0 (.notdef), never a wrapped value.
        assert_eq!(cids.cid(5, 4), 0);
        assert_eq!(
            Cids::Embedded {
                ranges: Vec::new(),
                #[cfg(feature = "pdf-cjk")]
                base: None
            }
            .cid(9, 2),
            9
        );
    }

    #[test]
    fn huge_bfrange_is_not_expanded() {
        let cmap = CMap::parse(b"beginbfrange <00000000> <FFFFFFFF> <0041> endbfrange");
        assert_eq!(cmap.ranges.len(), 1);
        assert_eq!(cmap.lookup(1).as_deref(), Some("B"));
    }

    #[test]
    fn malformed_cmap_never_panics() {
        for s in [
            &b"beginbfchar <"[..],
            b"beginbfrange <00> <01> [",
            b"<<>>[[]]%",
            b"begincodespacerange <> <>",
        ] {
            let _ = CMap::parse(s);
        }
    }

    #[test]
    fn win_ansi_high_range() {
        let t = base_table(BaseEncoding::WinAnsi);
        assert_eq!(t[0x93], Some('“'));
        assert_eq!(t[0xE9], Some('é'));
        assert_eq!(t[0x81], None);
    }
}
