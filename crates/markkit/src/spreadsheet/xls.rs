//! XLS (Excel 97-2003 BIFF8, and BIFF5 from Excel 5/95) reader: the
//! `Workbook` stream of an OLE2 compound file.
//!
//! Decisions:
//! - Own reader (replaced calamine, whose BIFF reader indexed records without
//!   bounds checks: RUSTSEC-2026-0436, RUSTSEC-2026-0628). Every read is
//!   checked; a malformed record is skipped, never a panic, and nothing is
//!   allocated from a declared size (DIMENSIONS, SST counts, string lengths
//!   only bound reads of bytes that exist).
//! - Cached values only: NUMBER, RK, MULRK, LABELSST, LABEL, RSTRING, BOOLERR,
//!   and FORMULA results (with the STRING record after a text result).
//!   Formula token streams are never decoded, so no formula code runs.
//! - Sheets are located by BOUNDSHEET offsets; embedded substreams (charts)
//!   are skipped. Chart, macro and VBA sheets are not worksheets.
//! - Encrypted workbooks (FILEPASS) are rejected with a clear error.
//! - BIFF5 text is decoded with the workbook CODEPAGE; BIFF8 text is UTF-16 or
//!   Latin-1 ("compressed") per string, including SST strings split across
//!   CONTINUE records.

use super::SheetSink;
use super::value::{NumKind, Value, builtin_kind, custom_kind, error_text, rk};
use crate::error::Error;
use crate::limits::Budget;
use crate::ole::{read_u16, read_u32};

fn err(msg: impl std::fmt::Display) -> Error {
    Error::SpreadsheetExtract(format!("XLS: {msg}"))
}

const BOF: u16 = 0x0809;
const EOF: u16 = 0x000A;
const CONTINUE: u16 = 0x003C;

/// Iterate BIFF records `(offset of data, type, data)` until the stream ends
/// or a record overruns it.
fn records_at(stream: &[u8]) -> impl Iterator<Item = (usize, u16, &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let typ = read_u16(stream, pos)?;
        let len = read_u16(stream, pos.checked_add(2)?)? as usize;
        let start = pos.checked_add(4)?;
        let data = stream.get(start..start.checked_add(len)?)?;
        pos = start + len;
        Some((start, typ, data))
    })
}

fn f64_at(d: &[u8], at: usize) -> Option<f64> {
    Some(f64::from_le_bytes(
        d.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// Decode 8-bit text in a Windows code page.
fn decode(bytes: &[u8], codepage: u16) -> String {
    let encoding = match codepage {
        1200 => return crate::ole::utf16le(bytes),
        65001 => encoding_rs::UTF_8,
        // 367 = US-ASCII; 32768/32769 = Mac Roman / Windows-1252 (BIFF quirks).
        367 | 1252 | 32769 => encoding_rs::WINDOWS_1252,
        10000 | 32768 => encoding_rs::MACINTOSH,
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

/// BIFF8 character data: UTF-16LE when `wide`, else one byte per char (Latin-1).
fn chars(bytes: &[u8], wide: bool) -> String {
    if wide {
        crate::ole::utf16le(bytes)
    } else {
        bytes.iter().map(|&b| char::from(b)).collect()
    }
}

/// Reader over a record and its CONTINUE records, for SST strings.
struct Cont<'a> {
    segs: Vec<&'a [u8]>,
    i: usize,
    pos: usize,
}

impl<'a> Cont<'a> {
    fn byte(&mut self) -> Option<u8> {
        loop {
            let s = self.segs.get(self.i)?;
            if let Some(&b) = s.get(self.pos) {
                self.pos += 1;
                return Some(b);
            }
            self.i += 1;
            self.pos = 0;
        }
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes([self.byte()?, self.byte()?]))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes([
            self.byte()?,
            self.byte()?,
            self.byte()?,
            self.byte()?,
        ]))
    }

    fn skip(&mut self, mut n: usize) -> Option<()> {
        while n > 0 {
            let s = self.segs.get(self.i)?;
            let avail = s.len().saturating_sub(self.pos);
            if avail == 0 {
                self.i += 1;
                self.pos = 0;
                continue;
            }
            let k = avail.min(n);
            self.pos += k;
            n -= k;
        }
        Some(())
    }

    /// `cch` characters; a CONTINUE boundary inside the characters starts
    /// with a fresh option byte that says whether the rest is wide.
    fn chars(&mut self, mut cch: usize, mut wide: bool) -> Option<String> {
        let mut out = String::new();
        while cch > 0 {
            let s = self.segs.get(self.i)?;
            let avail = s.len().saturating_sub(self.pos);
            let width = if wide { 2 } else { 1 };
            if avail < width {
                if avail != 0 {
                    return None;
                }
                self.i += 1;
                let next = self.segs.get(self.i)?;
                wide = next.first()? & 1 != 0;
                self.pos = 1;
                continue;
            }
            let n = cch.min(avail / width);
            out.push_str(&chars(&s[self.pos..self.pos + n * width], wide));
            self.pos += n * width;
            cch -= n;
        }
        Some(out)
    }
}

/// SST strings ([MS-XLS] 2.4.265, XLUnicodeRichExtendedString). Stops at the
/// first malformed or truncated entry, keeping what was read.
fn read_sst(segs: Vec<&[u8]>) -> Vec<String> {
    let mut c = Cont { segs, i: 0, pos: 0 };
    let mut out = Vec::new();
    // cstTotal, cstUnique
    if c.skip(8).is_none() {
        return out;
    }
    while let Some(cch) = c.u16() {
        let Some(flags) = c.byte() else { break };
        let runs = if flags & 0x8 != 0 { c.u16() } else { Some(0) };
        let ext = if flags & 0x4 != 0 { c.u32() } else { Some(0) };
        let (Some(runs), Some(ext)) = (runs, ext) else {
            break;
        };
        let Some(s) = c.chars(cch.into(), flags & 1 != 0) else {
            break;
        };
        out.push(s);
        let skip = usize::from(runs) * 4 + ext as usize;
        if c.skip(skip).is_none() {
            break;
        }
    }
    out
}

struct Sheet {
    name: String,
    pos: usize,
    visible: bool,
    worksheet: bool,
}

struct Globals {
    biff8: bool,
    codepage: u16,
    is_1904: bool,
    sheets: Vec<Sheet>,
    strings: Vec<String>,
    xf_kinds: Vec<NumKind>,
}

/// BIFF version from a BOF record: BIFF8 unless it says otherwise.
fn bof_is_biff8(data: &[u8]) -> bool {
    match read_u16(data, 0).unwrap_or(0) {
        0x0200 | 0x0002 | 0x0007 | 0x0300 | 0x0400 | 0x0500 => false,
        0 => read_u16(data, 2) != Some(0x1000),
        _ => true,
    }
}

/// BIFF8 `XLUnicodeString` (u16 count) or `ShortXLUnicodeString` (u8 count)
/// at `at`; BIFF5 byte string in the code page.
fn biff_string(d: &[u8], at: usize, short: bool, g: &Globals) -> Option<String> {
    let (cch, mut p) = if short {
        (usize::from(*d.get(at)?), at + 1)
    } else {
        (usize::from(read_u16(d, at)?), at + 2)
    };
    if !g.biff8 {
        return Some(decode(d.get(p..p.checked_add(cch)?)?, g.codepage));
    }
    let wide = d.get(p)? & 1 != 0;
    p += 1;
    let n = if wide { cch * 2 } else { cch };
    // Long strings may continue in a CONTINUE record: keep what is here.
    let end = p.checked_add(n)?.min(d.len());
    let bytes = d.get(p..end)?;
    let bytes = if wide {
        &bytes[..bytes.len() & !1]
    } else {
        bytes
    };
    Some(chars(bytes, wide))
}

fn read_globals(stream: &[u8]) -> Result<Globals, Error> {
    let mut g = Globals {
        biff8: true,
        codepage: 1252,
        is_1904: false,
        sheets: Vec::new(),
        strings: Vec::new(),
        xf_kinds: Vec::new(),
    };
    let mut custom = std::collections::HashMap::new();
    let mut xf_fmts: Vec<u16> = Vec::new();
    let mut recs = records_at(stream).peekable();
    let mut first = true;
    while let Some((_, typ, d)) = recs.next() {
        if first {
            if typ != BOF {
                return Err(err("Workbook stream does not start with BOF"));
            }
            g.biff8 = bof_is_biff8(d);
            first = false;
            continue;
        }
        match typ {
            EOF => break,
            0x002F => return Err(err("encrypted workbooks are not supported")),
            0x0042 => g.codepage = read_u16(d, 0).unwrap_or(1252),
            0x0022 => g.is_1904 = read_u16(d, 0) == Some(1),
            // FORMAT: ifmt + string (BIFF8 u16 count, BIFF5 u8 count).
            0x041E => {
                if let (Some(id), Some(code)) = (read_u16(d, 0), biff_string(d, 2, !g.biff8, &g)) {
                    custom.insert(id, custom_kind(&code));
                }
            }
            // XF: ifnt, ifmt.
            0x00E0 => xf_fmts.push(read_u16(d, 2).unwrap_or(0)),
            // BOUNDSHEET: lbPlyPos, hsState, dt, name.
            0x0085 => {
                let (Some(pos), Some(&state), Some(&dt)) = (read_u32(d, 0), d.get(4), d.get(5))
                else {
                    continue;
                };
                let name = biff_string(d, 6, true, &g).unwrap_or_default();
                g.sheets.push(Sheet {
                    name,
                    pos: pos as usize,
                    visible: state & 0x03 == 0,
                    worksheet: dt == 0,
                });
            }
            // SST + CONTINUE records.
            0x00FC => {
                let mut segs = vec![d];
                while let Some(&(_, CONTINUE, c)) = recs.peek() {
                    segs.push(c);
                    recs.next();
                }
                g.strings = read_sst(segs);
            }
            _ => {}
        }
    }
    if first {
        return Err(err("empty Workbook stream"));
    }
    g.xf_kinds = xf_fmts
        .into_iter()
        .map(|id| {
            custom
                .get(&id)
                .copied()
                .unwrap_or_else(|| builtin_kind(id.into()))
        })
        .collect();
    Ok(g)
}

impl Globals {
    fn num(&self, d: &[u8], n: f64) -> Value {
        let xf = read_u16(d, 4).unwrap_or(0) as usize;
        self.xf_kinds
            .get(xf)
            .copied()
            .unwrap_or(NumKind::Number)
            .apply(n)
    }

    /// Stream one sheet's cells from its BOF at `pos`.
    fn read_sheet(
        &self,
        stream: &[u8],
        pos: usize,
        budget: &Budget,
        sink: &mut dyn SheetSink,
    ) -> Result<(), Error> {
        let sheet = stream
            .get(pos..)
            .filter(|s| read_u16(s, 0) == Some(BOF))
            .ok_or_else(|| err("sheet offset does not point at a BOF record"))?;
        let mut depth = 0usize;
        let mut first = true;
        // FORMULA with a text result: the STRING record that follows holds it.
        let mut pending: Option<(u32, u32)> = None;
        for (_, typ, d) in records_at(sheet) {
            if budget.expired() {
                return Err(budget.timeout_error());
            }
            if first {
                first = false;
                continue;
            }
            if depth > 0 {
                match typ {
                    BOF => depth += 1,
                    EOF => depth -= 1,
                    _ => {}
                }
                continue;
            }
            let rc = || Some((u32::from(read_u16(d, 0)?), u32::from(read_u16(d, 2)?)));
            let mut emit = |cell: Option<((u32, u32), Value)>| match cell {
                Some(((r, c), v)) => sink.cell(r, c, v),
                None => Ok(()),
            };
            match typ {
                BOF => depth += 1,
                EOF => break,
                // NUMBER
                0x0203 => emit(rc().zip(f64_at(d, 6).map(|n| self.num(d, n))))?,
                // RK
                0x027E => emit(rc().zip(read_u32(d, 6).map(|v| self.num(d, rk(v)))))?,
                // MULRK: row, first col, (ixfe, RK)*, last col.
                0x00BD => {
                    let (Some(r), Some(first_col)) = (read_u16(d, 0), read_u16(d, 2)) else {
                        continue;
                    };
                    let n = d.len().saturating_sub(6) / 6;
                    for i in 0..n {
                        let at = 4 + 6 * i;
                        let (Some(xf), Some(v)) = (read_u16(d, at), read_u32(d, at + 2)) else {
                            break;
                        };
                        let kind = self.xf_kinds.get(xf as usize).copied().unwrap_or_default();
                        let col = u32::from(first_col) + i as u32;
                        sink.cell(r.into(), col, kind.apply(rk(v)))?;
                    }
                }
                // LABELSST
                0x00FD => {
                    let s = read_u32(d, 6).and_then(|i| self.strings.get(i as usize));
                    emit(rc().zip(s.map(|s| Value::Text(s.clone()))))?;
                }
                // LABEL, RSTRING
                0x0204 | 0x00D6 => {
                    emit(rc().zip(biff_string(d, 6, false, self).map(Value::Text)))?;
                }
                // BOOLERR
                0x0205 => {
                    let v = match (d.get(6), d.get(7)) {
                        (Some(&b), Some(0)) => Some(Value::Bool(b != 0)),
                        (Some(&e), Some(_)) => Some(Value::Error(error_text(e).to_string())),
                        _ => None,
                    };
                    emit(rc().zip(v))?;
                }
                // FORMULA (BIFF5/8; BIFF3 0x0206, BIFF4 0x0406): cached result
                // in bytes 6..14.
                0x0006 | 0x0206 | 0x0406 => {
                    pending = None;
                    let Some(pos) = rc() else { continue };
                    let Some(res) = d.get(6..14) else { continue };
                    let v = if res[6..8] == [0xFF, 0xFF] {
                        match res[0] {
                            0 => {
                                pending = Some(pos);
                                None
                            }
                            1 => Some(Value::Bool(res[2] != 0)),
                            2 => Some(Value::Error(error_text(res[2]).to_string())),
                            _ => None,
                        }
                    } else {
                        f64_at(d, 6).map(|n| self.num(d, n))
                    };
                    emit(v.map(|v| (pos, v)))?;
                }
                // STRING: text result of the preceding FORMULA.
                0x0207 => {
                    if let Some(pos) = pending.take() {
                        emit(biff_string(d, 0, false, self).map(|s| (pos, Value::Text(s))))?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Read every worksheet of a `Workbook` stream into `sink`.
pub(crate) fn read(stream: &[u8], budget: &Budget, sink: &mut dyn SheetSink) -> Result<(), Error> {
    let g = read_globals(stream)?;
    sink.set_1904(g.is_1904);
    budget.check_time()?;
    for s in &g.sheets {
        if !s.worksheet {
            continue;
        }
        if !sink.begin(&s.name, s.visible) {
            continue;
        }
        let res = g.read_sheet(stream, s.pos, budget, sink);
        match res {
            Ok(()) => sink.end(),
            Err(e @ Error::ResourceLimit(_)) => return Err(e),
            Err(e) => sink.fail(&s.name, e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Limits;

    fn rec(out: &mut Vec<u8>, typ: u16, data: &[u8]) {
        out.extend_from_slice(&typ.to_le_bytes());
        out.extend_from_slice(&(data.len() as u16).to_le_bytes());
        out.extend_from_slice(data);
    }

    fn cell(r: u16, c: u16, xf: u16, tail: &[u8]) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&r.to_le_bytes());
        d.extend_from_slice(&c.to_le_bytes());
        d.extend_from_slice(&xf.to_le_bytes());
        d.extend_from_slice(tail);
        d
    }

    #[derive(Default)]
    struct Rec {
        sheets: Vec<(String, bool)>,
        cells: Vec<(u32, u32, Value)>,
        failed: Vec<String>,
    }

    impl SheetSink for Rec {
        fn begin(&mut self, name: &str, visible: bool) -> bool {
            self.sheets.push((name.into(), visible));
            true
        }
        fn cell(&mut self, r: u32, c: u32, v: Value) -> Result<(), Error> {
            self.cells.push((r, c, v));
            Ok(())
        }
        fn end(&mut self) {}
        fn fail(&mut self, name: &str, _e: Error) {
            self.failed.push(name.into());
        }
    }

    /// Globals (BOF, XF ×2 with a date format on the second, SST, BOUNDSHEETs)
    /// followed by one sheet substream holding `cells`.
    fn workbook(sst: &[u8], conts: &[&[u8]], sheet_recs: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut globals = Vec::new();
        rec(&mut globals, BOF, &[0x00, 0x06, 0x05, 0x00]);
        rec(&mut globals, 0x00E0, &[0, 0, 0, 0]);
        rec(&mut globals, 0x00E0, &[0, 0, 14, 0]);
        rec(&mut globals, 0x00FC, sst);
        for c in conts {
            rec(&mut globals, CONTINUE, c);
        }
        // Placeholder BOUNDSHEETs patched below: "S" visible, "H" hidden, "C" chart.
        let bs = |state: u8, dt: u8, name: u8| {
            let mut d = vec![0, 0, 0, 0, state, dt, 1, 0];
            d.push(name);
            d
        };
        let at = globals.len();
        rec(&mut globals, 0x0085, &bs(0, 0, b'S'));
        rec(&mut globals, 0x0085, &bs(1, 0, b'H'));
        rec(&mut globals, 0x0085, &bs(0, 2, b'C'));
        rec(&mut globals, EOF, &[]);
        let sheet_pos = globals.len() as u32;
        for i in 0..3 {
            let p = at + i * 13 + 4;
            globals[p..p + 4].copy_from_slice(&sheet_pos.to_le_bytes());
        }
        let mut s = globals;
        rec(&mut s, BOF, &[0x00, 0x06, 0x10, 0x00]);
        for (t, d) in sheet_recs {
            rec(&mut s, *t, d);
        }
        rec(&mut s, EOF, &[]);
        s
    }

    fn run(stream: &[u8]) -> Rec {
        let budget = Budget::new(&Limits::default());
        let mut r = Rec::default();
        read(stream, &budget, &mut r).unwrap();
        r
    }

    #[test]
    fn cells_of_every_kind() {
        // SST: 2 strings, "ab" compressed and "é" wide.
        let sst = [
            2, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, b'a', b'b', 1, 0, 1, 0xE9, 0x00,
        ];
        let mut mulrk = vec![1, 0, 3, 0];
        for v in [(7u32 << 2) | 2, (8u32 << 2) | 2] {
            mulrk.extend_from_slice(&0u16.to_le_bytes());
            mulrk.extend_from_slice(&v.to_le_bytes());
        }
        mulrk.extend_from_slice(&4u16.to_le_bytes());
        let mut fstr = cell(2, 0, 0, &[0, 0, 0, 0, 0, 0, 0xFF, 0xFF]);
        fstr.extend_from_slice(&[0; 6]);
        let mut fnum = cell(2, 1, 0, &2.5f64.to_le_bytes());
        fnum.extend_from_slice(&[0; 6]);
        let recs = vec![
            (0x00FD, cell(0, 0, 0, &0u32.to_le_bytes())),
            (0x00FD, cell(0, 1, 0, &1u32.to_le_bytes())),
            (0x00FD, cell(0, 2, 0, &9u32.to_le_bytes())),
            (0x0203, cell(0, 3, 1, &44927f64.to_le_bytes())),
            (0x027E, cell(1, 0, 0, &((5u32 << 2) | 2).to_le_bytes())),
            (0x00BD, mulrk),
            (0x0205, cell(1, 5, 0, &[1, 0])),
            (0x0205, cell(1, 6, 0, &[0x07, 1])),
            (0x0204, cell(1, 7, 0, &[2, 0, 0, b'h', b'i'])),
            (0x0006, fstr),
            (0x0207, vec![3, 0, 0, b'f', b'o', b'o']),
            (0x0006, fnum),
            // Truncated NUMBER: skipped.
            (0x0203, cell(3, 0, 0, &[1, 2])),
            // Embedded chart substream: skipped.
            (BOF, vec![0x00, 0x06, 0x20, 0x00]),
            (0x0203, cell(9, 9, 0, &1f64.to_le_bytes())),
            (EOF, vec![]),
        ];
        let r = run(&workbook(&sst, &[], &recs));
        assert_eq!(r.sheets, vec![("S".into(), true), ("H".into(), false)]);
        let first: Vec<_> = r.cells.iter().take(13).cloned().collect();
        assert_eq!(
            first,
            vec![
                (0, 0, Value::Text("ab".into())),
                (0, 1, Value::Text("é".into())),
                (0, 3, Value::DateTime(44927.0)),
                (1, 0, Value::Number(5.0)),
                (1, 3, Value::Number(7.0)),
                (1, 4, Value::Number(8.0)),
                (1, 5, Value::Bool(true)),
                (1, 6, Value::Error("#DIV/0!".into())),
                (1, 7, Value::Text("hi".into())),
                (2, 0, Value::Text("foo".into())),
                (2, 1, Value::Number(2.5)),
                // Second sheet "H" points at the same substream.
                (0, 0, Value::Text("ab".into())),
                (0, 1, Value::Text("é".into())),
            ]
        );
    }

    #[test]
    fn sst_strings_split_across_continue() {
        // "abcd": 2 compressed chars, then CONTINUE with fHighByte=1 and "cd" wide.
        let sst = [1, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, b'a', b'b'];
        let cont: &[u8] = &[1, b'c', 0, b'd', 0];
        let recs = vec![(0x00FD, cell(0, 0, 0, &0u32.to_le_bytes()))];
        let r = run(&workbook(&sst, &[cont], &recs));
        assert_eq!(r.cells[0].2, Value::Text("abcd".into()));
    }

    #[test]
    fn sst_with_rich_and_ext_runs() {
        // flags 0x0C: 1 run (4 bytes) + 2 ext bytes, then a second string.
        let mut sst = vec![2, 0, 0, 0, 2, 0, 0, 0];
        sst.extend_from_slice(&[1, 0, 0x0C, 1, 0, 2, 0, 0, 0, b'x', 9, 9, 9, 9, 7, 7]);
        sst.extend_from_slice(&[1, 0, 0, b'y']);
        let recs = vec![(0x00FD, cell(0, 0, 0, &1u32.to_le_bytes()))];
        let r = run(&workbook(&sst, &[], &recs));
        assert_eq!(r.cells[0].2, Value::Text("y".into()));
    }

    #[test]
    fn malformed_sst_keeps_read_strings() {
        // Second entry claims 60 000 chars that are not there.
        let sst = [2, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, b'a', 0x60, 0xEA, 0];
        assert_eq!(read_sst(vec![&sst]), vec!["a".to_string()]);
        assert!(read_sst(vec![&[1, 2, 3]]).is_empty());
    }

    #[test]
    fn encrypted_and_garbage_streams_error() {
        let mut s = Vec::new();
        rec(&mut s, BOF, &[0x00, 0x06, 0x05, 0x00]);
        rec(&mut s, 0x002F, &[0, 0]);
        let budget = Budget::new(&Limits::default());
        let mut r = Rec::default();
        let e = read(&s, &budget, &mut r).unwrap_err();
        assert!(e.to_string().contains("encrypted"), "{e}");
        assert!(read(b"", &budget, &mut r).is_err());
        assert!(read(&[1, 2, 3, 4, 5], &budget, &mut r).is_err());
    }

    #[test]
    fn bad_sheet_offset_fails_that_sheet_only() {
        let mut s = workbook(&[0; 8], &[], &[]);
        // Point "S" at garbage.
        let p = s.iter().position(|&b| b == 0x85).unwrap() + 4;
        s[p..p + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let r = run(&s);
        assert_eq!(r.failed, vec!["S".to_string()]);
    }

    #[test]
    fn biff5_strings_use_codepage() {
        let g = Globals {
            biff8: false,
            codepage: 1251,
            is_1904: false,
            sheets: vec![],
            strings: vec![],
            xf_kinds: vec![],
        };
        assert_eq!(
            biff_string(&[2, 0, 0xCF, 0xF0], 0, false, &g).unwrap(),
            "Пр"
        );
        assert_eq!(
            biff_string(
                &[1, 0xE9],
                0,
                true,
                &Globals {
                    codepage: 1252,
                    ..g
                }
            )
            .unwrap(),
            "é"
        );
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_streams_never_panic(data in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..1024)) {
            let budget = Budget::new(&Limits::default());
            let mut r = Rec::default();
            let _ = read(&data, &budget, &mut r);
            let mut s = Vec::new();
            rec(&mut s, BOF, &[0x00, 0x06, 0x05, 0x00]);
            s.extend_from_slice(&data);
            let _ = read(&s, &budget, &mut r);
        }
    }
}
