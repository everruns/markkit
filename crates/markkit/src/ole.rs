//! OLE2 compound files (XLS, PPT, DOC): a read-only [MS-CFB] reader plus
//! shared helpers (little-endian reads, UTF-16 text, `SummaryInformation`
//! title).
//!
//! Decisions:
//! - Own reader instead of the `cfb` crate (2026-12-31). Markkit only reads a
//!   few named streams from an in-memory buffer; the crate also writes and
//!   pulled `uuid`, `web-time` and `fnv`. `cfb` stays a dev-dependency as the
//!   fixture writer and differential oracle.
//! - Borrowed input, no I/O. Every sector index is checked against the file,
//!   every chain is walked at most once per sector (cycles are errors), and a
//!   stream's declared size is checked against the caller's cap before any
//!   copy, so work and memory are bounded by the input length.
//! - Lenient where real files are sloppy: header FAT/directory sector counts
//!   are not trusted (v3 files leave the directory count 0), the upper 32 bits
//!   of v3 stream sizes are ignored, unknown directory entry types are
//!   skipped. A chain shorter than the declared size is an error.
//! - Names match case-insensitively (MS-CFB compares upper-cased names); the
//!   red-black sibling trees are walked exhaustively, not by order, so a
//!   mis-sorted tree still finds every entry.
//! - Every read is bounds-checked and returns `Option`/`Result`; no `unsafe`,
//!   no unchecked indexing.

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
pub(crate) fn title(comp: &CompoundFile<'_>) -> Option<String> {
    const CAP: u64 = 1024 * 1024;
    let data = comp.read_stream("/\u{5}SummaryInformation", CAP).ok()??;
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

// ─── Compound file reader ([MS-CFB]) ────────────────────────────────

const MAGIC: &[u8; 8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";
const MAX_REGULAR: u32 = 0xFFFF_FFFA;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const FREE: u32 = 0xFFFF_FFFF;
const NO_STREAM: u32 = 0xFFFF_FFFF;
const HEADER_DIFAT: usize = 109;
const DIR_ENTRY: usize = 128;
const MINI_SECTOR: usize = 64;

const TYPE_STORAGE: u8 = 1;
const TYPE_STREAM: u8 = 2;
const TYPE_ROOT: u8 = 5;

/// Why a compound file or stream could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CfbError {
    /// Malformed container; the message names what.
    Invalid(&'static str),
    /// The stream's declared size exceeds the caller's cap.
    TooLarge { size: u64 },
}

impl std::fmt::Display for CfbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CfbError::Invalid(what) => f.write_str(what),
            CfbError::TooLarge { size } => write!(f, "stream of {size} bytes exceeds the limit"),
        }
    }
}

fn invalid<T>(what: &'static str) -> Result<T, CfbError> {
    Err(CfbError::Invalid(what))
}

#[derive(Debug, Clone)]
struct Entry {
    /// Upper-cased name, for case-insensitive lookup.
    key: String,
    kind: u8,
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    size: u64,
}

/// A parsed compound file: FAT, MiniFAT and directory over borrowed bytes.
pub(crate) struct CompoundFile<'a> {
    data: &'a [u8],
    sector_size: usize,
    mini_cutoff: u64,
    fat: Vec<u32>,
    minifat: Vec<u32>,
    entries: Vec<Entry>,
}

impl<'a> CompoundFile<'a> {
    pub(crate) fn open(data: &'a [u8]) -> Result<Self, CfbError> {
        if data.len() < 512 || &data[..8] != MAGIC {
            return invalid("not an OLE2 compound file");
        }
        if read_u16(data, 28) != Some(0xFFFE) {
            return invalid("bad byte order mark");
        }
        let sector_size = match (read_u16(data, 26), read_u16(data, 30)) {
            (Some(3), Some(9)) => 512,
            (Some(4), Some(12)) => 4096,
            _ => return invalid("unsupported version or sector size"),
        };
        let v3 = sector_size == 512;
        let mut cfb = CompoundFile {
            data,
            sector_size,
            mini_cutoff: u64::from(read_u32(data, 56).unwrap_or(4096)),
            fat: Vec::new(),
            minifat: Vec::new(),
            entries: Vec::new(),
        };
        let sectors = cfb.sector_count();

        // DIFAT: 109 header slots, then a chain of DIFAT sectors whose last
        // slot links to the next. Bounded by the number of sectors in the file.
        let mut fat_sectors: Vec<u32> = (0..HEADER_DIFAT)
            .filter_map(|i| read_u32(data, 76 + i * 4))
            .filter(|&s| s <= MAX_REGULAR)
            .collect();
        let per = sector_size / 4 - 1;
        let mut next = read_u32(data, 68).unwrap_or(END_OF_CHAIN);
        let mut hops = 0usize;
        while next <= MAX_REGULAR {
            hops += 1;
            if hops > sectors {
                return invalid("DIFAT chain loops");
            }
            let sec = cfb
                .sector(next)
                .ok_or(CfbError::Invalid("DIFAT sector out of range"))?;
            fat_sectors.extend(
                (0..per)
                    .filter_map(|i| read_u32(sec, i * 4))
                    .filter(|&s| s <= MAX_REGULAR),
            );
            next = read_u32(sec, per * 4).unwrap_or(END_OF_CHAIN);
        }
        if fat_sectors.len() > sectors {
            return invalid("more FAT sectors than the file holds");
        }
        // A FAT sector past the end (or cut short) reads as free entries, so
        // later sectors keep their indices and intact chains still resolve.
        let per_fat = sector_size / 4;
        let mut fat = Vec::with_capacity(fat_sectors.len() * per_fat);
        for s in fat_sectors {
            let sec = cfb.sector(s).unwrap_or(&[]);
            let entries = sec.as_chunks::<4>().0;
            fat.extend(entries.iter().map(|b| u32::from_le_bytes(*b)));
            fat.extend(std::iter::repeat_n(FREE, per_fat - entries.len()));
        }
        cfb.fat = fat;

        // Directory.
        let dir = cfb.chain_bytes(read_u32(data, 48).unwrap_or(END_OF_CHAIN))?;
        let (raw, _) = dir.as_chunks::<DIR_ENTRY>();
        cfb.entries = raw
            .iter()
            .map(|e| {
                let len = usize::from(read_u16(e, 64).unwrap_or(0)).min(64);
                let units = (len / 2).saturating_sub(1);
                let key = utf16le(&e[..units * 2]).to_uppercase();
                let size = read_u64(e, 120).unwrap_or(0);
                Entry {
                    key,
                    kind: e[66],
                    left: read_u32(e, 68).unwrap_or(NO_STREAM),
                    right: read_u32(e, 72).unwrap_or(NO_STREAM),
                    child: read_u32(e, 76).unwrap_or(NO_STREAM),
                    start: read_u32(e, 116).unwrap_or(END_OF_CHAIN),
                    size: if v3 { size & 0xFFFF_FFFF } else { size },
                }
            })
            .collect();
        if cfb.entries.first().map(|e| e.kind) != Some(TYPE_ROOT) {
            return invalid("missing root directory entry");
        }

        // MiniFAT (only needed when small streams exist).
        let minifat = cfb.chain_bytes(read_u32(data, 60).unwrap_or(END_OF_CHAIN))?;
        cfb.minifat = minifat
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        Ok(cfb)
    }

    fn sector_count(&self) -> usize {
        self.data.len().div_ceil(self.sector_size).saturating_sub(1)
    }

    /// One sector; the last may be cut short (truncated files are common and
    /// Office still opens them), so callers never assume a full sector.
    fn sector(&self, id: u32) -> Option<&'a [u8]> {
        let start = (id as usize)
            .checked_add(1)?
            .checked_mul(self.sector_size)?;
        let end = start.checked_add(self.sector_size)?.min(self.data.len());
        self.data.get(start..end).filter(|s| !s.is_empty())
    }

    /// Sector ids of a FAT chain; cycles and out-of-range links are errors.
    fn chain(&self, start: u32) -> Result<Vec<u32>, CfbError> {
        let mut ids = Vec::new();
        let mut cur = start;
        while cur != END_OF_CHAIN && cur != FREE {
            if ids.len() >= self.fat.len().max(1) || cur > MAX_REGULAR {
                return invalid("FAT chain loops or is broken");
            }
            ids.push(cur);
            cur = *self
                .fat
                .get(cur as usize)
                .ok_or(CfbError::Invalid("FAT chain leaves the table"))?;
        }
        Ok(ids)
    }

    fn chain_bytes(&self, start: u32) -> Result<Vec<u8>, CfbError> {
        let ids = self.chain(start)?;
        let mut out = Vec::with_capacity(ids.len() * self.sector_size);
        for id in ids {
            out.extend_from_slice(
                self.sector(id)
                    .ok_or(CfbError::Invalid("sector out of range"))?,
            );
        }
        Ok(out)
    }

    /// Entry index for a `/`-separated path, matching case-insensitively.
    fn find(&self, path: &str) -> Option<usize> {
        let mut current = 0usize;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let key = part.to_uppercase();
            let parent = self.entries.get(current)?;
            if parent.kind != TYPE_ROOT && parent.kind != TYPE_STORAGE {
                return None;
            }
            current = self.find_sibling(parent.child, &key)?;
        }
        Some(current)
    }

    /// Exhaustive walk of one sibling tree (cycle-safe).
    fn find_sibling(&self, root: u32, key: &str) -> Option<usize> {
        let mut seen = vec![false; self.entries.len()];
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let i = id as usize;
            let Some(e) = self.entries.get(i) else {
                continue;
            };
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            if e.key == key && (e.kind == TYPE_STREAM || e.kind == TYPE_STORAGE) {
                return Some(i);
            }
            stack.push(e.left);
            stack.push(e.right);
        }
        None
    }

    #[cfg(any(feature = "ppt", test))]
    pub(crate) fn exists(&self, path: &str) -> bool {
        self.find(path).is_some()
    }

    #[cfg(any(feature = "spreadsheet", test))]
    pub(crate) fn is_stream(&self, path: &str) -> bool {
        self.find(path)
            .is_some_and(|i| self.entries[i].kind == TYPE_STREAM)
    }

    /// Stream contents, or `None` when the path names no stream. A declared
    /// size above `cap` fails before anything is copied.
    pub(crate) fn read_stream(&self, path: &str, cap: u64) -> Result<Option<Vec<u8>>, CfbError> {
        let Some(i) = self.find(path) else {
            return Ok(None);
        };
        let e = &self.entries[i];
        if e.kind != TYPE_STREAM {
            return Ok(None);
        }
        if e.size > cap {
            return Err(CfbError::TooLarge { size: e.size });
        }
        let size = e.size as usize;
        let mut out = if e.size < self.mini_cutoff {
            self.mini_bytes(e.start, size)?
        } else {
            self.chain_bytes(e.start)?
        };
        if out.len() < size {
            return invalid("stream shorter than its declared size");
        }
        out.truncate(size);
        Ok(Some(out))
    }

    /// Bytes of a MiniFAT chain inside the root entry's mini stream.
    fn mini_bytes(&self, start: u32, size: usize) -> Result<Vec<u8>, CfbError> {
        if size == 0 {
            return Ok(Vec::new());
        }
        let root = &self.entries[0];
        let ids = {
            let mut ids = Vec::new();
            let mut cur = start;
            while cur != END_OF_CHAIN && cur != FREE {
                if ids.len() >= self.minifat.len() || cur > MAX_REGULAR {
                    return invalid("MiniFAT chain loops or is broken");
                }
                ids.push(cur);
                cur = *self
                    .minifat
                    .get(cur as usize)
                    .ok_or(CfbError::Invalid("MiniFAT chain leaves the table"))?;
            }
            ids
        };
        // Map mini sectors onto the mini stream's FAT chain without copying it.
        let container = self.chain(root.start)?;
        let per = self.sector_size / MINI_SECTOR;
        let mut out = Vec::with_capacity(ids.len().min(size.div_ceil(MINI_SECTOR)) * MINI_SECTOR);
        for id in ids {
            let id = id as usize;
            if (id as u64 + 1) * MINI_SECTOR as u64 > root.size {
                return invalid("mini sector beyond the mini stream");
            }
            let sec = container
                .get(id / per)
                .and_then(|&s| self.sector(s))
                .ok_or(CfbError::Invalid("mini stream sector out of range"))?;
            let off = (id % per) * MINI_SECTOR;
            let part = sec
                .get(off..)
                .map(|rest| &rest[..rest.len().min(MINI_SECTOR)])
                .ok_or(CfbError::Invalid("mini sector beyond the file"))?;
            out.extend_from_slice(part);
            if out.len() >= size {
                break;
            }
        }
        Ok(out)
    }
}

fn read_u64(d: &[u8], at: usize) -> Option<u64> {
    d.get(at..at + 8)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap_or([0; 8])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    /// Pattern bytes so misplaced sectors show up as mismatches.
    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31) ^ seed)
            .collect()
    }

    /// Compound file written by the `cfb` crate (the oracle).
    fn build(version: cfb::Version, streams: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut comp =
            cfb::CompoundFile::create_with_version(version, Cursor::new(Vec::new())).unwrap();
        for (path, data) in streams {
            if let Some((dir, _)) = path.rsplit_once('/')
                && !dir.is_empty()
            {
                comp.create_storage_all(dir).unwrap();
            }
            comp.create_stream(path).unwrap().write_all(data).unwrap();
        }
        comp.flush().unwrap();
        comp.into_inner().into_inner()
    }

    fn sample() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("/Workbook", pattern(70_000, 1)), // regular sectors, many FAT links
            ("/\u{5}SummaryInformation", pattern(300, 2)), // mini stream
            ("/Empty", Vec::new()),
            ("/ObjectPool/_1234/Ole10Native", pattern(5000, 3)),
            ("/ObjectPool/_1234/tiny", pattern(10, 4)),
        ]
    }

    #[test]
    fn reads_streams_written_by_cfb_v3_and_v4() {
        for version in [cfb::Version::V3, cfb::Version::V4] {
            let bytes = build(version, &sample());
            let comp = CompoundFile::open(&bytes).unwrap();
            for (path, data) in sample() {
                let got = comp.read_stream(path, u64::MAX).unwrap().unwrap();
                assert_eq!(got, data, "{path} ({version:?})");
            }
            assert!(comp.exists("/ObjectPool/_1234"));
            assert!(!comp.is_stream("/ObjectPool"));
            assert_eq!(comp.read_stream("/ObjectPool", u64::MAX), Ok(None));
            assert_eq!(comp.read_stream("/Missing", u64::MAX), Ok(None));
        }
    }

    #[test]
    fn names_match_case_insensitively() {
        let bytes = build(cfb::Version::V3, &sample());
        let comp = CompoundFile::open(&bytes).unwrap();
        assert!(comp.is_stream("/WORKBOOK"));
        assert!(comp.is_stream("/objectpool/_1234/TINY"));
    }

    #[test]
    fn oversized_stream_fails_before_copying() {
        let bytes = build(cfb::Version::V3, &sample());
        let comp = CompoundFile::open(&bytes).unwrap();
        assert_eq!(
            comp.read_stream("/Workbook", 69_999),
            Err(CfbError::TooLarge { size: 70_000 })
        );
        assert!(comp.read_stream("/Workbook", 70_000).unwrap().is_some());
    }

    #[test]
    fn truncated_last_sector_still_reads_what_is_there() {
        let mut bytes = build(cfb::Version::V3, &[("/Workbook", pattern(5000, 9))]);
        // The stream's last sector holds 5000 - 9*512 = 392 bytes; cut the
        // zero padding after it, as some writers do.
        let end = bytes.len() - (512 - 392);
        assert!(bytes[end..].iter().all(|&b| b == 0));
        bytes.truncate(end);
        let comp = CompoundFile::open(&bytes).unwrap();
        assert_eq!(
            comp.read_stream("/Workbook", u64::MAX).unwrap().unwrap(),
            pattern(5000, 9)
        );
    }

    #[test]
    fn rejects_non_cfb_and_bad_headers() {
        assert!(CompoundFile::open(b"").is_err());
        assert!(CompoundFile::open(&[0u8; 1024]).is_err());
        let good = build(cfb::Version::V3, &sample());
        let mut bad = good.clone();
        bad[28] = 0; // byte order mark
        assert!(CompoundFile::open(&bad).is_err());
        let mut bad = good.clone();
        bad[30] = 10; // sector shift that doesn't match version 3
        assert!(CompoundFile::open(&bad).is_err());
    }

    /// Header field helpers for hand-made corruptions.
    fn set_u32(d: &mut [u8], at: usize, v: u32) {
        d[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn fat_cycle_is_an_error_not_a_hang() {
        let mut bytes = build(cfb::Version::V3, &[("/Workbook", pattern(70_000, 1))]);
        let comp = CompoundFile::open(&bytes).unwrap();
        let start = comp.entries[comp.find("/Workbook").unwrap()].start;
        // Point the stream's first FAT entry back at itself.
        let fat_sector = read_u32(&bytes, 76).unwrap() as usize;
        set_u32(
            &mut bytes,
            (fat_sector + 1) * 512 + start as usize * 4,
            start,
        );
        let comp = CompoundFile::open(&bytes).unwrap();
        assert!(matches!(
            comp.read_stream("/Workbook", u64::MAX),
            Err(CfbError::Invalid(_))
        ));
    }

    #[test]
    fn difat_loop_is_an_error() {
        let mut bytes = build(cfb::Version::V3, &sample());
        // First DIFAT sector = sector 0 whose last slot also points to 0.
        set_u32(&mut bytes, 68, 0);
        set_u32(&mut bytes, 512 + 508, 0);
        assert!(CompoundFile::open(&bytes).is_err());
    }

    #[test]
    fn sibling_cycles_and_wild_links_do_not_hang() {
        let bytes = build(cfb::Version::V3, &sample());
        let comp = CompoundFile::open(&bytes).unwrap();
        let dir_sector = read_u32(&bytes, 48).unwrap() as usize;
        let mut bad = bytes.clone();
        // Every entry's left/right point at the root's child and far away.
        let child = comp.entries[0].child;
        for i in 1..comp.entries.len() {
            let at = (dir_sector + 1) * 512 + i * DIR_ENTRY;
            if at + DIR_ENTRY > bad.len() {
                break;
            }
            set_u32(&mut bad, at + 68, child);
            set_u32(&mut bad, at + 72, 0x7FFF_FFFF);
        }
        let comp = CompoundFile::open(&bad).unwrap();
        let _ = comp.read_stream("/Missing", u64::MAX);
        let _ = comp.read_stream("/Workbook", u64::MAX);
    }

    #[test]
    fn declared_size_beyond_chain_is_an_error() {
        let mut bytes = build(cfb::Version::V3, &[("/Workbook", pattern(5000, 1))]);
        let comp = CompoundFile::open(&bytes).unwrap();
        let i = comp.find("/Workbook").unwrap();
        let dir_sector = read_u32(&bytes, 48).unwrap() as usize;
        set_u32(
            &mut bytes,
            (dir_sector + 1) * 512 + i * DIR_ENTRY + 120,
            50_000,
        );
        let comp = CompoundFile::open(&bytes).unwrap();
        assert!(matches!(
            comp.read_stream("/Workbook", u64::MAX),
            Err(CfbError::Invalid(_))
        ));
    }

    #[test]
    fn random_corruption_never_panics() {
        let good = build(cfb::Version::V3, &sample());
        let mut state = 0x1234_5678u32;
        for _ in 0..2000 {
            let mut bytes = good.clone();
            for _ in 0..8 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let at = state as usize % bytes.len();
                bytes[at] = (state >> 24) as u8;
            }
            if let Ok(comp) = CompoundFile::open(&bytes) {
                for (path, _) in sample() {
                    let _ = comp.read_stream(path, 1 << 20);
                }
                let _ = title(&comp);
            }
        }
    }
}
