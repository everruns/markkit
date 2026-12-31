//! Bounded, read-only ZIP access shared by the DOCX, PPTX, ODT, EPUB and
//! spreadsheet parsers.
//!
//! Decisions:
//! - Own reader (replaced the `zip` crate): Markkit only lists entries and reads
//!   whole entries into memory, so it needs the central directory, stored and
//!   deflate entries, and ZIP64 sizes. Inflate is `miniz_oxide`, the same engine
//!   the PDF reader uses. Writing, extraction to disk, encryption and legacy
//!   codecs (where the crate's 2025-26 advisories were) are not implemented.
//! - Declared sizes are attacker-controlled: nothing is allocated from them.
//!   Limits are enforced on bytes the decompressor actually produces
//!   (`max_archive_entry_size` per entry, `max_archive_total_size` over every
//!   entry read during one extraction); the entry count is checked while the
//!   central directory is walked.
//! - The central directory is authoritative. An entry whose local header
//!   disagrees on its name (a parser-differential trick), whose data runs past
//!   the input, whose CRC-32 does not match, or that is encrypted or uses an
//!   unsupported method is an error when read. Duplicate names are rejected at
//!   open, so no two readers can pick different entries.
//! - Names: UTF-8 when general-purpose bit 11 is set or the bytes are valid
//!   UTF-8, else CP437. Lookup is exact first, then ASCII case-insensitive (OPC
//!   part names are case-insensitive).
//! - Parsers read only the parts they reference.

use crate::config::MarkkitBuilder;
use crate::limits::{LimitExceeded, LimitKind};

/// Archive failure, split so callers can map limit violations to
/// [`crate::Error::ResourceLimit`] and everything else to a format error.
#[derive(Debug)]
pub(crate) enum ArchiveError {
    Limit(LimitExceeded),
    Invalid(String),
}

fn invalid(msg: impl std::fmt::Display) -> ArchiveError {
    ArchiveError::Invalid(format!("invalid ZIP container: {msg}"))
}

const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;
/// EOCD (22 bytes) plus the longest comment (65 535 bytes).
const EOCD_SEARCH: usize = 22 + 0xFFFF;

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        d.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        d.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn u64_at(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        d.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

struct Entry {
    name: String,
    raw_name: (usize, usize),
    flags: u16,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    local_offset: u64,
}

pub(crate) struct ZipGuard<'a> {
    bytes: &'a [u8],
    entries: Vec<Entry>,
    max_entry: u64,
    max_total: u64,
    total: u64,
}

/// Locate the end of central directory: `(central dir offset, size, entries)`.
fn find_directory(bytes: &[u8]) -> Result<(u64, u64, u64), ArchiveError> {
    if bytes.len() < 22 {
        return Err(invalid("too short"));
    }
    let start = bytes.len().saturating_sub(EOCD_SEARCH);
    let eocd = (start..=bytes.len() - 22)
        .rev()
        .find(|&i| u32_at(bytes, i) == Some(EOCD_SIG))
        .ok_or_else(|| invalid("no end of central directory"))?;
    let read = |at: usize| u16_at(bytes, eocd + at).unwrap_or(0);
    let read32 = |at: usize| u32_at(bytes, eocd + at).unwrap_or(0);
    let (mut count, mut size, mut offset) = (
        u64::from(read(10)),
        u64::from(read32(12)),
        u64::from(read32(16)),
    );
    // ZIP64: locator right before the EOCD points at the ZIP64 EOCD record.
    if (count == 0xFFFF || size == 0xFFFF_FFFF || offset == 0xFFFF_FFFF)
        && let Some(loc) = eocd.checked_sub(20)
        && u32_at(bytes, loc) == Some(ZIP64_LOCATOR_SIG)
    {
        let at = u64_at(bytes, loc + 8)
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&at| u32_at(bytes, at) == Some(ZIP64_EOCD_SIG))
            .ok_or_else(|| invalid("bad ZIP64 end of central directory"))?;
        let field =
            |o: usize| u64_at(bytes, at + o).ok_or_else(|| invalid("truncated ZIP64 record"));
        count = field(32)?;
        size = field(40)?;
        offset = field(48)?;
    }
    Ok((offset, size, count))
}

impl<'a> ZipGuard<'a> {
    /// Parse the central directory and check the entry count.
    pub fn open(bytes: &'a [u8], config: &MarkkitBuilder) -> Result<Self, ArchiveError> {
        let max_entries = config.limits.max_archive_entries;
        let (offset, _size, declared) = find_directory(bytes)?;
        let too_many = |n: u64| {
            ArchiveError::Limit(LimitExceeded::new(
                LimitKind::MaxArchiveEntries,
                format!("archive has {n} entries, limit is {max_entries}"),
            ))
        };
        if declared > max_entries as u64 {
            return Err(too_many(declared));
        }
        let mut pos = usize::try_from(offset).map_err(|_| invalid("bad directory offset"))?;
        let mut entries: Vec<Entry> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        while u32_at(bytes, pos) == Some(CENTRAL_SIG) {
            if entries.len() >= max_entries {
                return Err(too_many(entries.len() as u64 + 1));
            }
            let h = |o: usize| u16_at(bytes, pos + o).ok_or_else(|| invalid("truncated directory"));
            let w = |o: usize| u32_at(bytes, pos + o).ok_or_else(|| invalid("truncated directory"));
            let flags = h(8)?;
            let method = h(10)?;
            let crc = w(16)?;
            let mut compressed = u64::from(w(20)?);
            let mut size = u64::from(w(24)?);
            let name_len = usize::from(h(28)?);
            let extra_len = usize::from(h(30)?);
            let comment_len = usize::from(h(32)?);
            let mut local_offset = u64::from(w(42)?);
            let name_at = pos + 46;
            let raw = bytes
                .get(name_at..name_at + name_len)
                .ok_or_else(|| invalid("truncated entry name"))?;
            let extra = bytes
                .get(name_at + name_len..name_at + name_len + extra_len)
                .ok_or_else(|| invalid("truncated extra field"))?;
            // ZIP64 extended information: only the fields saturated above, in order.
            let mut e = 0usize;
            while let (Some(id), Some(len)) = (u16_at(extra, e), u16_at(extra, e + 2)) {
                let body = extra.get(e + 4..e + 4 + usize::from(len)).unwrap_or(&[]);
                if id == 0x0001 {
                    let mut f = 0usize;
                    let mut take = |v: &mut u64| {
                        if *v == 0xFFFF_FFFF
                            && let Some(x) = u64_at(body, f)
                        {
                            *v = x;
                            f += 8;
                        }
                    };
                    take(&mut size);
                    take(&mut compressed);
                    take(&mut local_offset);
                }
                e += 4 + usize::from(len);
            }
            let name = decode_name(raw, flags & 0x0800 != 0);
            if !seen.insert(name.clone()) {
                return Err(invalid(format!("duplicate entry '{name}'")));
            }
            entries.push(Entry {
                name,
                raw_name: (name_at, name_len),
                flags,
                method,
                crc,
                compressed,
                size,
                local_offset,
            });
            pos = name_at + name_len + extra_len + comment_len;
        }
        if entries.is_empty() && declared > 0 {
            return Err(invalid("central directory not found"));
        }
        Ok(Self {
            bytes,
            entries,
            max_entry: config.limits.max_archive_entry_size,
            max_total: config.limits.max_archive_total_size,
            total: 0,
        })
    }

    /// Names of all entries, in central-directory order.
    #[cfg(any(feature = "spreadsheet", feature = "epub"))]
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }

    /// Read one entry fully (bounded). `Ok(None)` when it does not exist.
    pub fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>, ArchiveError> {
        let name = name.trim_start_matches('/');
        let index = match self.entries.iter().position(|e| e.name == name) {
            Some(i) => i,
            None => match self
                .entries
                .iter()
                .position(|e| e.name.eq_ignore_ascii_case(name))
            {
                Some(i) => i,
                None => return Ok(None),
            },
        };
        let out = self.read_index(index)?;
        Ok(Some(out))
    }

    fn read_index(&mut self, index: usize) -> Result<Vec<u8>, ArchiveError> {
        let e = &self.entries[index];
        let name = e.name.as_str();
        let bad = |what: &str| invalid(format!("entry '{name}': {what}"));
        if e.flags & 0x0001 != 0 {
            return Err(bad("encrypted entries are not supported"));
        }
        let lh = usize::try_from(e.local_offset).map_err(|_| bad("bad offset"))?;
        if u32_at(self.bytes, lh) != Some(LOCAL_SIG) {
            return Err(bad("missing local header"));
        }
        let (Some(name_len), Some(extra_len)) =
            (u16_at(self.bytes, lh + 26), u16_at(self.bytes, lh + 28))
        else {
            return Err(bad("truncated local header"));
        };
        let (cn_at, cn_len) = e.raw_name;
        let local_name = self.bytes.get(lh + 30..lh + 30 + usize::from(name_len));
        if local_name != self.bytes.get(cn_at..cn_at + cn_len) {
            return Err(bad("local header name differs from the central directory"));
        }
        let start = lh + 30 + usize::from(name_len) + usize::from(extra_len);
        let data = usize::try_from(e.compressed)
            .ok()
            .and_then(|n| self.bytes.get(start..start.checked_add(n)?))
            .ok_or_else(|| bad("data runs past the end of the archive"))?;

        // Produce at most min(entry cap, remaining total) + 1 bytes.
        let remaining = self.max_total.saturating_sub(self.total);
        let (cap, kind) = if self.max_entry <= remaining {
            (self.max_entry, LimitKind::MaxArchiveEntrySize)
        } else {
            (remaining, LimitKind::MaxArchiveTotalSize)
        };
        let over = || {
            ArchiveError::Limit(LimitExceeded::new(
                kind,
                match kind {
                    LimitKind::MaxArchiveEntrySize => {
                        format!("entry '{name}' decompresses to more than {cap} bytes")
                    }
                    _ => format!("archive decompresses to more than {} bytes", self.max_total),
                },
            ))
        };
        let lim = usize::try_from(cap.saturating_add(1)).unwrap_or(usize::MAX);
        let out = match e.method {
            0 => {
                if data.len() > lim.saturating_sub(1) {
                    return Err(over());
                }
                data.to_vec()
            }
            8 => match inflate(data, lim, e.size) {
                Ok(v) => v,
                Err(Inflate::TooLarge) => return Err(over()),
                Err(Inflate::Corrupt) => return Err(bad("corrupt deflate data")),
            },
            m => return Err(bad(&format!("unsupported compression method {m}"))),
        };
        if out.len() as u64 > cap {
            return Err(over());
        }
        if crc32(&out) != e.crc {
            return Err(bad("CRC-32 mismatch"));
        }
        let _ = e.size; // Declared size is informational only.
        self.total = self.total.saturating_add(out.len() as u64);
        Ok(out)
    }
}

/// Entry name: UTF-8 when flagged or valid, else CP437 (APPNOTE appendix D).
fn decode_name(raw: &[u8], utf8_flag: bool) -> String {
    if utf8_flag {
        return String::from_utf8_lossy(raw).into_owned();
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    raw.iter()
        .map(|&b| {
            if b < 0x80 {
                char::from(b)
            } else {
                CP437_HIGH[usize::from(b - 0x80)]
            }
        })
        .collect()
}

const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', //
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', //
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', //
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', //
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', //
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀', //
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', //
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

enum Inflate {
    TooLarge,
    Corrupt,
}

/// Raw deflate into at most `lim` bytes. The output buffer starts at the
/// declared size, which is untrusted: it is clamped to `lim` and to 16x the
/// compressed size (+4 KiB), so a lying header can make us zero at most 16
/// bytes per input byte up front. Honest entries (XML compresses well under
/// 16:1) inflate in one pass with no regrowth; others double up to `lim`.
fn inflate(data: &[u8], lim: usize, declared: u64) -> Result<Vec<u8>, Inflate> {
    use miniz_oxide::inflate::core::DecompressorOxide;
    let ratio_cap = data.len().saturating_mul(16).saturating_add(4096);
    let declared = usize::try_from(declared).unwrap_or(usize::MAX);
    let first = declared
        .max(data.len().saturating_mul(2))
        .min(ratio_cap)
        .min(lim)
        .max(1);
    let mut out = vec![0u8; first];
    // The ~11 KB decompressor state is reused per thread: `init` resets it
    // without re-zeroing the tables, which dominated small entries.
    thread_local! {
        static DECOMP: std::cell::RefCell<Option<Box<DecompressorOxide>>> =
            const { std::cell::RefCell::new(None) };
    }
    let mut decomp = DECOMP.with(|d| d.borrow_mut().take()).unwrap_or_default();
    decomp.init();
    let result = inflate_into(&mut decomp, data, lim, &mut out);
    DECOMP.with(|d| *d.borrow_mut() = Some(decomp));
    result.map(|n| {
        out.truncate(n);
        out
    })
}

fn inflate_into(
    decomp: &mut miniz_oxide::inflate::core::DecompressorOxide,
    data: &[u8],
    lim: usize,
    out: &mut Vec<u8>,
) -> Result<usize, Inflate> {
    use miniz_oxide::inflate::TINFLStatus;
    use miniz_oxide::inflate::core::{decompress, inflate_flags};
    let flags = inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
    let (mut input, mut pos) = (data, 0usize);
    loop {
        let (status, used, written) = decompress(decomp, input, out, pos, flags);
        pos += written;
        match status {
            TINFLStatus::Done => return Ok(pos),
            TINFLStatus::HasMoreOutput => {
                input = input.get(used..).ok_or(Inflate::Corrupt)?;
                if out.len() >= lim {
                    return Err(Inflate::TooLarge);
                }
                let next = out.len().saturating_mul(2).min(lim);
                out.resize(next, 0);
            }
            _ => return Err(Inflate::Corrupt),
        }
    }
}

/// CRC-32 (IEEE 802.3, reflected), slicing-by-8 tables.
fn crc32(data: &[u8]) -> u32 {
    static TABLES: std::sync::OnceLock<[[u32; 256]; 8]> = std::sync::OnceLock::new();
    let t = TABLES.get_or_init(|| {
        let mut t = [[0u32; 256]; 8];
        for (i, slot) in t[0].iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        for k in 1..8 {
            for i in 0..256 {
                let prev = t[k - 1][i];
                t[k][i] = t[0][(prev & 0xFF) as usize] ^ (prev >> 8);
            }
        }
        t
    });
    let mut c = !0u32;
    let (chunks, rest) = data.as_chunks::<8>();
    for b in chunks {
        let lo = c ^ u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        c = t[7][(lo & 0xFF) as usize]
            ^ t[6][((lo >> 8) & 0xFF) as usize]
            ^ t[5][((lo >> 16) & 0xFF) as usize]
            ^ t[4][(lo >> 24) as usize]
            ^ t[3][usize::from(b[4])]
            ^ t[2][usize::from(b[5])]
            ^ t[1][usize::from(b[6])]
            ^ t[0][usize::from(b[7])];
    }
    for &b in rest {
        c = t[0][((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn zip_of(entries: &[(&str, &[u8])], method: zip::CompressionMethod) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            w.start_file(
                *name,
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn zip_with_name(name: &str) -> Vec<u8> {
        zip_of(&[(name, b"content")], zip::CompressionMethod::Deflated)
    }

    fn guard(bytes: &[u8]) -> Result<ZipGuard<'_>, ArchiveError> {
        ZipGuard::open(bytes, &MarkkitBuilder::default())
    }

    #[test]
    fn crc32_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        // Slicing-by-8 agrees with the bytewise definition at every length/alignment.
        let data: Vec<u8> = (0..1000u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        let bytewise = |d: &[u8]| {
            !d.iter().fold(!0u32, |mut c, &b| {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
                c
            })
        };
        for (s, e) in [(0, 0), (0, 7), (1, 9), (3, 64), (5, 1000), (0, 1000)] {
            assert_eq!(crc32(&data[s..e]), bytewise(&data[s..e]), "{s}..{e}");
        }
    }

    #[test]
    fn inflate_state_reuse_survives_errors() {
        // The decompressor is reused per thread; a corrupt or truncated entry
        // must not leak state into the next one.
        let raw: Vec<u8> = (0..20_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let packed = miniz_oxide::deflate::compress_to_vec(&raw, 6);
        for _ in 0..3 {
            assert!(matches!(
                inflate(&[0xFF, 0xFF, 0xFF], 100, 3),
                Err(Inflate::Corrupt)
            ));
            assert!(inflate(&packed[..packed.len() / 2], 1 << 20, 0).is_err());
            assert!(matches!(inflate(&packed, 100, 0), Err(Inflate::TooLarge)));
            assert_eq!(inflate(&packed, 1 << 20, 0).ok().unwrap(), raw);
        }
    }

    #[test]
    fn inflate_ignores_lying_declared_size() {
        let raw = vec![42u8; 50_000];
        let packed = miniz_oxide::deflate::compress_to_vec(&raw, 6);
        for declared in [0, 10, 50_000, 1 << 40] {
            assert_eq!(inflate(&packed, 50_001, declared).ok().unwrap(), raw);
            assert!(matches!(
                inflate(&packed, 49_999, declared),
                Err(Inflate::TooLarge)
            ));
        }
        assert!(matches!(
            inflate(&[0xFF, 0xFF, 0xFF], 100, 3),
            Err(Inflate::Corrupt)
        ));
    }

    #[test]
    fn reads_stored_and_deflated() {
        for m in [
            zip::CompressionMethod::Stored,
            zip::CompressionMethod::Deflated,
        ] {
            let bytes = zip_of(&[("a.xml", b"aaa"), ("dir/b.xml", &[7u8; 10_000])], m);
            let mut g = guard(&bytes).unwrap();
            assert_eq!(g.names().collect::<Vec<_>>(), vec!["a.xml", "dir/b.xml"]);
            assert_eq!(g.read("a.xml").unwrap(), Some(b"aaa".to_vec()));
            assert_eq!(g.read("/dir/b.xml").unwrap(), Some(vec![7u8; 10_000]));
            assert_eq!(g.read("missing").unwrap(), None);
        }
    }

    #[test]
    fn unicode_names_keep_case_insensitive_opc_lookup() {
        let bytes = zip_with_name("café/Document.xml");
        let mut g = guard(&bytes).unwrap();
        assert_eq!(
            g.read("café/document.XML").unwrap(),
            Some(b"content".to_vec())
        );
    }

    #[test]
    fn legacy_cp437_names_are_read_by_decoded_name() {
        let mut bytes = zip_with_name("e.xml");
        for i in 0..bytes.len() - 4 {
            if bytes[i..i + 5] == *b"e.xml" {
                bytes[i] = 0x82;
            }
        }
        let mut g = guard(&bytes).unwrap();
        assert_eq!(g.read("é.xml").unwrap(), Some(b"content".to_vec()));
    }

    #[test]
    fn entry_and_total_caps() {
        let bytes = zip_of(
            &[("a", &[0u8; 5000]), ("b", &[0u8; 5000])],
            zip::CompressionMethod::Deflated,
        );
        let cfg = MarkkitBuilder::default().max_archive_entry_size(4999);
        let mut g = ZipGuard::open(&bytes, &cfg).unwrap();
        assert!(
            matches!(g.read("a"), Err(ArchiveError::Limit(l)) if l.kind == LimitKind::MaxArchiveEntrySize)
        );
        let cfg = MarkkitBuilder::default().max_archive_total_size(9000);
        let mut g = ZipGuard::open(&bytes, &cfg).unwrap();
        g.read("a").unwrap();
        assert!(
            matches!(g.read("b"), Err(ArchiveError::Limit(l)) if l.kind == LimitKind::MaxArchiveTotalSize)
        );
        let cfg = MarkkitBuilder::default().max_archive_entries(1);
        assert!(matches!(
            ZipGuard::open(&bytes, &cfg),
            Err(ArchiveError::Limit(_))
        ));
    }

    #[test]
    fn local_name_mismatch_rejected() {
        let mut bytes = zip_with_name("a.xml");
        // First occurrence of the name is the local header's.
        let i = bytes.windows(5).position(|w| w == b"a.xml").unwrap();
        bytes[i] = b'z';
        let mut g = guard(&bytes).unwrap();
        assert!(matches!(g.read("a.xml"), Err(ArchiveError::Invalid(m)) if m.contains("differs")));
    }

    #[test]
    fn crc_mismatch_rejected() {
        let mut bytes = zip_of(&[("a", b"hello")], zip::CompressionMethod::Stored);
        let i = bytes.windows(5).position(|w| w == b"hello").unwrap();
        bytes[i] = b'j';
        let mut g = guard(&bytes).unwrap();
        assert!(matches!(g.read("a"), Err(ArchiveError::Invalid(m)) if m.contains("CRC")));
    }

    #[test]
    fn duplicate_names_rejected() {
        let mut bytes = zip_of(&[("a", b"1"), ("b", b"2")], zip::CompressionMethod::Stored);
        // Rename every "b" name byte (local and central) to "a".
        for i in 0..bytes.len() {
            if bytes[i] == b'b' && i > 0 && bytes[i - 1] != b'b' {
                bytes[i] = b'a';
            }
        }
        assert!(guard(&bytes).is_err());
    }

    #[test]
    fn garbage_is_invalid_not_panic() {
        for b in [&b""[..], b"PK", b"PK\x05\x06", &[0u8; 100]] {
            assert!(guard(b).is_err());
        }
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(data in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..2048)) {
            if let Ok(mut g) = guard(&data) {
                let names: Vec<String> = g.names().map(str::to_string).collect();
                for n in names {
                    let _ = g.read(&n);
                }
            }
        }

        #[test]
        fn mutated_archives_never_panic(
            pos in 0usize..400,
            byte in proptest::prelude::any::<u8>(),
        ) {
            let mut bytes = zip_of(&[("a.xml", b"<a>hello</a>"), ("b", &[1u8; 300])], zip::CompressionMethod::Deflated);
            let p = pos % bytes.len();
            bytes[p] = byte;
            if let Ok(mut g) = guard(&bytes) {
                let names: Vec<String> = g.names().map(str::to_string).collect();
                for n in names {
                    let _ = g.read(&n);
                }
            }
        }
    }
}
