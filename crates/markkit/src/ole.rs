//! Shared helpers for OLE2 compound files (XLS, PPT, DOC): little-endian
//! reads, UTF-16 text and the `SummaryInformation` title.
//!
//! Decisions:
//! - Every read is bounds-checked and returns `Option`; callers treat `None`
//!   as malformed input. No `unsafe`, no unchecked indexing.

use std::io::{Read, Seek};

/// Longest title kept (characters); longer titles are cut.
pub(crate) const MAX_TITLE_CHARS: usize = 1024;

pub(crate) fn clean_title(raw: &str) -> Option<String> {
    let t: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect();
    (!t.is_empty()).then_some(t)
}

/// Title (PIDSI_TITLE) from the `\u{5}SummaryInformation` property set
/// ([MS-OLEPS]). Best effort: anything malformed yields `None`.
pub(crate) fn title<F: Read + Seek>(comp: &mut cfb::CompoundFile<F>) -> Option<String> {
    const CAP: u64 = 1024 * 1024;
    let mut data = Vec::new();
    comp.open_stream("/\u{5}SummaryInformation")
        .ok()?
        .take(CAP)
        .read_to_end(&mut data)
        .ok()?;
    summary_title(&data)
}

/// Decode UTF-16LE (lossy; a trailing odd byte is ignored).
pub(crate) fn utf16le(bytes: &[u8]) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|b| u16::from_le_bytes(*b)).collect();
    String::from_utf16_lossy(&units)
}

pub(crate) fn summary_title(d: &[u8]) -> Option<String> {
    const PID_CODEPAGE: u32 = 1;
    const PID_TITLE: u32 = 2;
    const VT_I2: u32 = 0x0002;
    const VT_LPSTR: u32 = 0x001E;
    const VT_LPWSTR: u32 = 0x001F;
    if read_u16(d, 0)? != 0xFFFE || read_u32(d, 24)? == 0 {
        return None;
    }
    let set = read_u32(d, 44)? as usize;
    let count = read_u32(d, set.checked_add(4)?)? as usize;
    let mut codepage = None;
    let mut title_at = None;
    for i in 0..count.min(1024) {
        let entry = set.checked_add(8 + i * 8)?;
        let (pid, off) = (read_u32(d, entry)?, read_u32(d, entry + 4)? as usize);
        let at = set.checked_add(off)?;
        match pid {
            PID_CODEPAGE if read_u32(d, at)? & 0xFFFF == VT_I2 => {
                codepage = Some(read_u16(d, at + 4)?);
            }
            PID_TITLE => title_at = Some(at),
            _ => {}
        }
    }
    let at = title_at?;
    let typ = read_u32(d, at)? & 0xFFFF;
    let n = read_u32(d, at + 4)? as usize;
    let start = at + 8;
    let raw = match typ {
        VT_LPWSTR => utf16le(d.get(start..start.checked_add(n.checked_mul(2)?)?)?),
        VT_LPSTR => {
            let bytes = d.get(start..start.checked_add(n)?)?;
            match codepage {
                Some(1200) => utf16le(bytes),
                // UTF-8 when valid, otherwise Latin-1 (close to Windows-1252).
                _ => match std::str::from_utf8(bytes) {
                    Ok(s) => s.to_string(),
                    Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
                },
            }
        }
        _ => return None,
    };
    clean_title(raw.trim_end_matches('\0'))
}

pub(crate) fn read_u16(d: &[u8], at: usize) -> Option<u16> {
    d.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

pub(crate) fn read_u32(d: &[u8], at: usize) -> Option<u32> {
    d.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
