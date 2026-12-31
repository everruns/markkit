//! Predefined CJK CMaps and Adobe CID → Unicode orderings (feature `pdf-cjk`).
//!
//! Decision (2026-12-31): own tables instead of the `hayro-cmap` crate. The
//! crate shipped the same Adobe CMap resources (BSD-3-Clause, see NOTICE) as a
//! brotli blob and pulled the whole `brotli` crate (encoder included, ~270k
//! lines, ~130 `unsafe` blocks) to decompress it once. `cmaps.bin` holds the
//! same tables in a flat format (below), deflated, inflated with the
//! `miniz_oxide` the PDF reader already uses. It is generated from hayro-cmap
//! by `regenerate_tables` (an ignored test; hayro-cmap is a dev-dependency)
//! and `matches_hayro_cmap_on_every_code` checks every 1- and 2-byte code of
//! every CMap and every CID of every ordering against it.
//!
//! Decision: untrusted PDF input only *selects* a predefined CMap by name and
//! supplies character codes. Embedded `/Encoding` CMap streams are read by
//! markkit's own bounded parser (`font::CMap`); only their `usecmap` name
//! reaches this module. The tables are trusted, compiled-in data: a decode
//! failure is a build bug and panics on first use (covered by tests).
//!
//! Decision: CIDs map to Unicode through `Adobe-{GB1,CNS1,Japan1,Korea1}-UCS2`.
//! A CID the table lacks (a newer Supplement, a private glyph) yields no text;
//! nothing is guessed. `Adobe-Identity` and non-Adobe orderings are not mapped
//! because their CIDs are glyph ids.
//!
//! Lookup follows Acrobat (and hayro-cmap): codespaces are not checked; CID
//! ranges of the CMap and then its `usecmap` chain, then `.notdef` ranges of
//! the chain. Unlike hayro-cmap, a font that names an `Adobe-*-UCS2` ordering
//! as its encoding gets no CIDs (hayro returned the Unicode value as the CID).
//!
//! Format of the inflated `cmaps.bin` (`v` = LEB128 varint, `z` = zigzag
//! varint delta from the previous entry's value, `gap` = start minus the
//! previous entry's end, both starting at 0):
//! ```text
//! "MKCMAP2\0"
//! v cmap count, then per CMap (sorted by name):
//!   u8 name len, name; u8 base index (0xFF: none); u8 family (0 none,
//!   1 Japan1, 2 GB1, 3 CNS1, 4 Korea1)
//!   u8 codespace count, each: u8 byte len, v low, v high
//!   for cid ranges, then notdef ranges, for byte len 1..=4:
//!     v count, each: v gap, v end - start, z first cid
//! u8 ordering count, then per ordering:
//!   u8 family; v count, each: v gap, v last - first, u8 units,
//!   z first unit, v other units (UTF-16; later CIDs add their offset to
//!   the last unit)
//! ```

use std::sync::{Arc, LazyLock};

const MAGIC: &[u8; 8] = b"MKCMAP2\0";
const NO_BASE: u8 = 0xFF;

/// Registry/ordering of an Adobe CJK character collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Japan1,
    Gb1,
    Cns1,
    Korea1,
}

impl Family {
    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Family::Japan1,
            2 => Family::Gb1,
            3 => Family::Cns1,
            4 => Family::Korea1,
            _ => return None,
        })
    }

    /// `Adobe` + `GB1`/`CNS1`/`Japan1`/`Korea1`; anything else is unmapped.
    pub(crate) fn from_registry_ordering(registry: &[u8], ordering: &[u8]) -> Option<Self> {
        if registry != b"Adobe" {
            return None;
        }
        Some(match ordering {
            b"Japan1" => Family::Japan1,
            b"GB1" => Family::Gb1,
            b"CNS1" => Family::Cns1,
            b"Korea1" => Family::Korea1,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Range {
    start: u32,
    end: u32,
    value: u32,
}

/// One predefined CMap: its own ranges plus its `usecmap` base.
#[derive(Debug)]
pub(crate) struct CMap {
    name: Vec<u8>,
    base: Option<usize>,
    family: Option<Family>,
    codespace: Vec<(u8, u32, u32)>,
    /// Indexed by byte length - 1; sorted, non-overlapping.
    cids: [Vec<Range>; 4],
    notdef: [Vec<Range>; 4],
}

struct OrderingTable {
    family: Family,
    /// (first cid, last cid, UTF-16 units of the first cid), sorted.
    entries: Vec<(u32, u32, Vec<u16>)>,
}

struct Tables {
    cmaps: Vec<Arc<CMap>>,
    orderings: Vec<OrderingTable>,
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let raw = miniz_oxide::inflate::decompress_to_vec(include_bytes!("cmaps.bin"))
        .expect("bundled CMap tables inflate");
    decode(&raw).expect("bundled CMap tables decode")
});

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }
    fn v(&mut self) -> Option<u32> {
        let mut out = 0u32;
        for shift in (0..35).step_by(7) {
            let b = self.u8()?;
            out |= u32::from(b & 0x7F).checked_shl(shift)?;
            if b & 0x80 == 0 {
                return Some(out);
            }
        }
        None
    }
    /// Zigzag delta applied to `prev`.
    fn z(&mut self, prev: &mut u32) -> Option<u32> {
        let v = self.v()?;
        let delta = (v >> 1) as i32 ^ -((v & 1) as i32);
        *prev = prev.wrapping_add_signed(delta);
        Some(*prev)
    }
}

fn decode(raw: &[u8]) -> Option<Tables> {
    let mut r = Reader(raw);
    if r.bytes(8)? != MAGIC {
        return None;
    }
    let count = r.v()? as usize;
    let mut cmaps = Vec::new();
    for _ in 0..count {
        let len = usize::from(r.u8()?);
        let name = r.bytes(len)?.to_vec();
        let base = match r.u8()? {
            NO_BASE => None,
            i => Some(usize::from(i)).filter(|&i| i < count),
        };
        let family = Family::from_code(r.u8()?);
        let codespace = (0..r.u8()?)
            .map(|_| Some((r.u8()?, r.v()?, r.v()?)))
            .collect::<Option<Vec<_>>>()?;
        let mut lists: [[Vec<Range>; 4]; 2] = Default::default();
        for list in &mut lists {
            for by_len in list.iter_mut() {
                let (mut end, mut value) = (0u32, 0u32);
                *by_len = (0..r.v()?)
                    .map(|_| {
                        let start = end.checked_add(r.v()?)?;
                        end = start.checked_add(r.v()?)?;
                        let value = r.z(&mut value)?;
                        Some(Range { start, end, value })
                    })
                    .collect::<Option<Vec<_>>>()?;
            }
        }
        let [cids, notdef] = lists;
        cmaps.push(Arc::new(CMap {
            name,
            base,
            family,
            codespace,
            cids,
            notdef,
        }));
    }
    let mut orderings = Vec::new();
    for _ in 0..r.u8()? {
        let family = Family::from_code(r.u8()?)?;
        let (mut last, mut unit) = (0u32, 0u32);
        let entries = (0..r.v()?)
            .map(|_| {
                let first = last.checked_add(r.v()?)?;
                last = first.checked_add(r.v()?)?;
                let n = r.u8()?;
                let mut units = Vec::with_capacity(usize::from(n));
                for i in 0..n {
                    let u = if i == 0 { r.z(&mut unit)? } else { r.v()? };
                    units.push(u16::try_from(u).ok()?);
                }
                Some((first, last, units))
            })
            .collect::<Option<Vec<_>>>()?;
        orderings.push(OrderingTable { family, entries });
    }
    r.0.is_empty().then_some(Tables { cmaps, orderings })
}

fn find(ranges: &[Range], code: u32) -> Option<&Range> {
    let i = ranges.partition_point(|r| r.end < code);
    ranges.get(i).filter(|r| r.start <= code)
}

/// A bundled CMap by name; `None` for any name Adobe does not predefine.
pub(crate) fn predefined(name: &[u8]) -> Option<Arc<CMap>> {
    let tables = &*TABLES;
    let i = tables
        .cmaps
        .binary_search_by(|c| c.name.as_slice().cmp(name))
        .ok()?;
    Some(tables.cmaps[i].clone())
}

impl CMap {
    fn chain(&self) -> impl Iterator<Item = &CMap> {
        std::iter::successors(Some(self), |c| Some(&*TABLES.cmaps[c.base?]))
    }

    /// The Adobe ordering this CMap's CIDs belong to (none for Identity).
    pub(crate) fn family(&self) -> Option<Family> {
        self.family
    }

    /// The CID of `code` (`len` bytes).
    pub(crate) fn cid(&self, code: u32, len: u8) -> Option<u32> {
        let at = usize::from(len.checked_sub(1)?);
        if at >= 4 {
            return None;
        }
        if let Some(r) = self.chain().find_map(|c| find(&c.cids[at], code)) {
            return r.value.checked_add(code - r.start);
        }
        self.chain()
            .find_map(|c| find(&c.notdef[at], code))
            .map(|r| r.value)
    }

    /// Codespace as markkit code ranges (the nearest one declared in the chain).
    pub(crate) fn codespace(&self) -> Vec<(u8, u32, u32)> {
        self.chain()
            .find(|c| !c.codespace.is_empty())
            .map(|c| c.codespace.clone())
            .unwrap_or_default()
    }
}

/// CID → Unicode for an Adobe CJK ordering.
pub(crate) struct Ordering(&'static OrderingTable);

impl Ordering {
    pub(crate) fn from_registry_ordering(registry: &[u8], ordering: &[u8]) -> Option<Self> {
        Self::from_family(Family::from_registry_ordering(registry, ordering)?)
    }

    pub(crate) fn from_family(family: Family) -> Option<Self> {
        TABLES
            .orderings
            .iter()
            .find(|o| o.family == family)
            .map(Self)
    }

    pub(crate) fn text(&self, cid: u32) -> Option<String> {
        // CID 0 is .notdef in every ordering.
        if cid == 0 {
            return None;
        }
        let entries = &self.0.entries;
        let i = entries.partition_point(|e| e.1 < cid);
        let (first, _, units) = entries.get(i).filter(|e| e.0 <= cid)?;
        let mut units = units.clone();
        let offset = u16::try_from(cid - first).ok()?;
        let last = units.last_mut()?;
        *last = last.checked_add(offset)?;
        String::from_utf16(&units).ok()
    }
}

/// Every predefined CMap name Adobe ships (plus the UCS2 orderings).
#[cfg(test)]
const STATIC_NAMES: &[&[u8]] = &[
    b"83pv-RKSJ-H",
    b"90ms-RKSJ-H",
    b"90ms-RKSJ-V",
    b"90msp-RKSJ-H",
    b"90msp-RKSJ-V",
    b"90pv-RKSJ-H",
    b"Add-RKSJ-H",
    b"Add-RKSJ-V",
    b"Adobe-CNS1-UCS2",
    b"Adobe-GB1-UCS2",
    b"Adobe-Japan1-UCS2",
    b"Adobe-Korea1-UCS2",
    b"B5pc-H",
    b"B5pc-V",
    b"CNS-EUC-H",
    b"CNS-EUC-V",
    b"ETen-B5-H",
    b"ETen-B5-V",
    b"ETenms-B5-H",
    b"ETenms-B5-V",
    b"EUC-H",
    b"EUC-V",
    b"Ext-RKSJ-H",
    b"Ext-RKSJ-V",
    b"GB-EUC-H",
    b"GB-EUC-V",
    b"GBK-EUC-H",
    b"GBK-EUC-V",
    b"GBK2K-H",
    b"GBK2K-V",
    b"GBKp-EUC-H",
    b"GBKp-EUC-V",
    b"GBpc-EUC-H",
    b"GBpc-EUC-V",
    b"H",
    b"HKscs-B5-H",
    b"HKscs-B5-V",
    b"Identity-H",
    b"Identity-V",
    b"KSC-EUC-H",
    b"KSC-EUC-V",
    b"KSCms-UHC-H",
    b"KSCms-UHC-HW-H",
    b"KSCms-UHC-HW-V",
    b"KSCms-UHC-V",
    b"KSCpc-EUC-H",
    b"UniCNS-UCS2-H",
    b"UniCNS-UCS2-V",
    b"UniCNS-UTF16-H",
    b"UniCNS-UTF16-V",
    b"UniGB-UCS2-H",
    b"UniGB-UCS2-V",
    b"UniGB-UTF16-H",
    b"UniGB-UTF16-V",
    b"UniJIS-UCS2-H",
    b"UniJIS-UCS2-HW-H",
    b"UniJIS-UCS2-HW-V",
    b"UniJIS-UCS2-V",
    b"UniJIS-UTF16-H",
    b"UniJIS-UTF16-V",
    b"UniKS-UCS2-H",
    b"UniKS-UCS2-V",
    b"UniKS-UTF16-H",
    b"UniKS-UTF16-V",
    b"V",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn map(enc: &str, code: u32, len: u8) -> Option<String> {
        let cmap = predefined(enc.as_bytes()).unwrap();
        let ord = Ordering::from_family(cmap.family().unwrap()).unwrap();
        ord.text(cmap.cid(code, len)?)
    }

    #[test]
    fn every_bundled_name_loads() {
        for name in STATIC_NAMES {
            assert!(
                predefined(name).is_some(),
                "{}",
                String::from_utf8_lossy(name)
            );
        }
        assert_eq!(TABLES.cmaps.len(), STATIC_NAMES.len());
    }

    #[test]
    fn legacy_encodings_map_through_their_ordering() {
        assert_eq!(map("90ms-RKSJ-H", 0x82A0, 2).as_deref(), Some("あ"));
        assert_eq!(map("GB-EUC-H", 0xD6D0, 2).as_deref(), Some("中"));
        assert_eq!(map("ETen-B5-H", 0xA4A4, 2).as_deref(), Some("中"));
        assert_eq!(map("KSC-EUC-H", 0xC7D1, 2).as_deref(), Some("한"));
        assert_eq!(map("UniGB-UCS2-H", 0x4E2D, 2).as_deref(), Some("中"));
        assert_eq!(map("UniJIS-UCS2-H", 0x3042, 2).as_deref(), Some("あ"));
    }

    #[test]
    fn unknown_and_identity_names_have_no_ordering() {
        assert!(predefined(b"Foo-Bar-H").is_none());
        assert!(predefined(b"").is_none());
        let id = predefined(b"Identity-H").unwrap();
        assert!(id.family().is_none());
        assert_eq!(id.cid(0x1234, 2), Some(0x1234));
        assert!(Ordering::from_registry_ordering(b"Adobe", b"Identity").is_none());
        assert!(Ordering::from_registry_ordering(b"Evil", b"GB1").is_none());
    }

    #[test]
    fn notdef_and_out_of_table_cids_are_not_guessed() {
        let ord = Ordering::from_registry_ordering(b"Adobe", b"GB1").unwrap();
        assert_eq!(ord.text(0), None);
        assert_eq!(ord.text(u32::MAX), None);
        assert_eq!(ord.text(1_000_000), None);
    }

    #[test]
    fn bad_code_lengths_and_corrupt_tables_fail_closed() {
        let cmap = predefined(b"90ms-RKSJ-H").unwrap();
        assert_eq!(cmap.cid(0x41, 0), None);
        assert_eq!(cmap.cid(0x41, 5), None);
        assert!(decode(b"").is_none());
        assert!(decode(b"MKCMAP2\0\x01").is_none());
        let raw = miniz_oxide::inflate::decompress_to_vec(include_bytes!("cmaps.bin")).unwrap();
        assert!(decode(&raw[..raw.len() - 1]).is_none());
        let mut extra = raw.clone();
        extra.push(0);
        assert!(decode(&extra).is_none());
    }

    fn family_code(c: &hayro_cmap::CMap) -> u8 {
        use hayro_cmap::CidFamily as F;
        match c
            .metadata()
            .character_collection
            .as_ref()
            .map(|c| &c.family)
        {
            Some(F::AdobeJapan1) => 1,
            Some(F::AdobeGB1) => 2,
            Some(F::AdobeCNS1) => 3,
            Some(F::AdobeKorea1) => 4,
            _ => 0,
        }
    }

    fn hayro(name: &[u8]) -> hayro_cmap::CMap {
        let data = hayro_cmap::load_embedded(hayro_cmap::CMapName::from_bytes(name)).unwrap();
        hayro_cmap::CMap::parse(data, hayro_cmap::load_embedded).unwrap()
    }

    fn hayro_text(c: &hayro_cmap::CMap, cid: u32) -> Option<String> {
        match c.lookup_bf_string(cid)? {
            hayro_cmap::BfString::Char(c) => Some(c.to_string()),
            hayro_cmap::BfString::String(s) => Some(s),
        }
    }

    const ORDERINGS: [(u8, &[u8]); 4] = [
        (1, b"Adobe-Japan1-UCS2"),
        (2, b"Adobe-GB1-UCS2"),
        (3, b"Adobe-CNS1-UCS2"),
        (4, b"Adobe-Korea1-UCS2"),
    ];

    fn put_v(out: &mut Vec<u8>, mut v: u32) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn put_z(out: &mut Vec<u8>, prev: &mut u32, v: u32) {
        let d = v.wrapping_sub(*prev) as i32;
        put_v(out, ((d << 1) ^ (d >> 31)) as u32);
        *prev = v;
    }

    /// Rebuild `cmaps.bin` from hayro-cmap's bundle:
    /// `cargo test -p markkit --features pdf-cjk --lib regenerate_tables -- --ignored`
    #[test]
    #[ignore = "writes src/pdf/cmaps.bin"]
    fn regenerate_tables() {
        let mut names: Vec<&[u8]> = STATIC_NAMES.to_vec();
        names.sort();
        let mut out = MAGIC.to_vec();
        put_v(&mut out, names.len() as u32);
        for name in &names {
            let c = hayro(name);
            out.push(name.len() as u8);
            out.extend_from_slice(name);
            let base = c.base().and_then(|b| {
                let bn = b.metadata().name.clone()?;
                names.iter().position(|n| *n == bn.as_slice())
            });
            assert_eq!(base.is_some(), c.base().is_some(), "base of {name:?}");
            out.push(base.map_or(NO_BASE, |i| i as u8));
            out.push(family_code(&c));
            out.push(c.codespace_ranges().len() as u8);
            for r in c.codespace_ranges() {
                out.push(r.byte_len());
                put_v(&mut out, r.low());
                put_v(&mut out, r.high());
            }
            for notdef in [false, true] {
                for len in 1..=4u8 {
                    let list = if notdef {
                        c.notdef_ranges(len)
                    } else {
                        c.cid_ranges(len)
                    };
                    put_v(&mut out, list.len() as u32);
                    let (mut end, mut value) = (0u32, 0u32);
                    for r in list {
                        put_v(&mut out, r.start() - end);
                        put_v(&mut out, r.end() - r.start());
                        put_z(&mut out, &mut value, r.cid_start());
                        end = r.end();
                    }
                }
            }
        }
        out.push(ORDERINGS.len() as u8);
        for (family, name) in ORDERINGS {
            let c = hayro(name);
            // Runs of consecutive CIDs whose UTF-16 differs only by the same
            // offset in the last unit.
            let mut runs: Vec<(u32, u32, Vec<u16>)> = Vec::new();
            for cid in 0..=0xFFFFu32 {
                let Some(text) = hayro_text(&c, cid) else {
                    continue;
                };
                let units: Vec<u16> = text.encode_utf16().collect();
                if let Some((first, last, base)) = runs.last_mut()
                    && *last + 1 == cid
                    && base.len() == units.len()
                    && base[..base.len() - 1] == units[..units.len() - 1]
                    && u32::from(*base.last().unwrap()) + (cid - *first)
                        == u32::from(*units.last().unwrap())
                {
                    *last = cid;
                    continue;
                }
                runs.push((cid, cid, units));
            }
            out.push(family);
            put_v(&mut out, runs.len() as u32);
            let (mut last, mut unit) = (0u32, 0u32);
            for (first, end, units) in runs {
                put_v(&mut out, first - last);
                put_v(&mut out, end - first);
                last = end;
                out.push(units.len() as u8);
                for (i, u) in units.into_iter().enumerate() {
                    if i == 0 {
                        put_z(&mut out, &mut unit, u32::from(u));
                    } else {
                        put_v(&mut out, u32::from(u));
                    }
                }
            }
        }
        let packed = miniz_oxide::deflate::compress_to_vec(&out, 10);
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/pdf/cmaps.bin");
        std::fs::write(path, packed).unwrap();
    }

    /// Differential check against hayro-cmap, the tables' source.
    #[test]
    fn matches_hayro_cmap_on_every_code() {
        for name in STATIC_NAMES {
            let ours = predefined(name).unwrap();
            let theirs = hayro(name);
            assert_eq!(
                ours.family(),
                Family::from_code(family_code(&theirs)),
                "family {name:?}"
            );
            let codespace: Vec<_> = std::iter::successors(Some(&theirs), |c| c.base())
                .find(|c| !c.codespace_ranges().is_empty())
                .map(|c| {
                    c.codespace_ranges()
                        .iter()
                        .map(|r| (r.byte_len(), r.low(), r.high()))
                        .collect()
                })
                .unwrap_or_default();
            assert_eq!(ours.codespace(), codespace, "codespace {name:?}");
            // The UCS2 orderings are CID → Unicode maps, not encodings; hayro
            // would return a code's Unicode value as its "CID". Ours maps none.
            if name.ends_with(b"-UCS2") && name.starts_with(b"Adobe-") {
                assert_eq!(ours.cid(0x4E2D, 2), None);
                continue;
            }
            for len in 1..=2u8 {
                for code in 0..(1u32 << (8 * len)) {
                    assert_eq!(
                        ours.cid(code, len),
                        theirs.lookup_cid_code(code, len),
                        "{} code {code:#x}/{len}",
                        String::from_utf8_lossy(name)
                    );
                }
            }
            // 4-byte codes (UTF-16 surrogate pairs, GBK2K): every range edge.
            for r in theirs.cid_ranges(4).iter().chain(theirs.notdef_ranges(4)) {
                for code in [r.start(), r.end(), r.start().saturating_sub(1), r.end() + 1] {
                    assert_eq!(ours.cid(code, 4), theirs.lookup_cid_code(code, 4));
                }
            }
        }
        for (family, name) in ORDERINGS {
            let ours = Ordering::from_family(Family::from_code(family).unwrap()).unwrap();
            let theirs = hayro(name);
            for cid in 1..=0x1_0000u32 {
                assert_eq!(
                    ours.text(cid),
                    hayro_text(&theirs, cid),
                    "{name:?} cid {cid}"
                );
            }
        }
    }
}
