//! Predefined CJK CMaps and Adobe CID → Unicode orderings (feature `pdf-cjk`).
//!
//! Decision: the tables are the Adobe CMap resources compiled into
//! `hayro-cmap` (BSD-3-Clause data, see NOTICE). Untrusted PDF input only
//! *selects* a predefined CMap by name and supplies character codes; it is
//! never handed to `hayro-cmap`'s parser, which also accepts binary bcmap
//! data. Embedded `/Encoding` CMap streams are read by markkit's own bounded
//! parser (`font::CMap`), and only their `usecmap` name reaches this module.
//!
//! Decision: CIDs map to Unicode through `Adobe-{GB1,CNS1,Japan1,Korea1}-UCS2`.
//! A CID the table lacks (a newer Supplement, a private glyph) yields no text;
//! nothing is guessed. `Adobe-Identity` and non-Adobe orderings are not mapped
//! because their CIDs are glyph ids.
//!
//! Parsed predefined CMaps are cached process-wide: at most the 65 bundled
//! names, each parsed once (the largest takes well under a millisecond).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use hayro_cmap::{BfString, CMap, CMapName, CidFamily, load_embedded};

/// Keyed by predefined name only, so it holds at most the bundled CMaps.
type Cache = Mutex<HashMap<Vec<u8>, Option<Arc<CMap>>>>;

static CACHE: LazyLock<Cache> = LazyLock::new(Default::default);

/// A bundled CMap by name; `None` for any name Adobe does not predefine.
pub(crate) fn predefined(name: &[u8]) -> Option<Arc<CMap>> {
    let parsed = CMapName::from_bytes(name);
    if matches!(parsed, CMapName::Custom(_)) {
        return None;
    }
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .entry(name.to_vec())
        .or_insert_with(|| {
            let data = load_embedded(parsed)?;
            CMap::parse(data, load_embedded).map(Arc::new)
        })
        .clone()
}

/// Every predefined CMap name `hayro-cmap` bundles (plus the UCS2 orderings).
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

/// The registry/ordering a predefined CMap's CIDs belong to, unless Identity.
pub(crate) fn collection_of(cmap: &CMap) -> Option<CidFamily> {
    cmap.metadata()
        .character_collection
        .as_ref()
        .map(|c| c.family.clone())
        .filter(|f| f.ucs2_cmap().is_some())
}

/// CID → Unicode for an Adobe CJK ordering.
pub(crate) struct Ordering(Arc<CMap>);

impl Ordering {
    pub(crate) fn from_registry_ordering(registry: &[u8], ordering: &[u8]) -> Option<Self> {
        Self::from_family(&CidFamily::from_registry_ordering(registry, ordering))
    }

    pub(crate) fn from_family(family: &CidFamily) -> Option<Self> {
        predefined(family.ucs2_cmap()?.to_bytes()).map(Self)
    }

    pub(crate) fn text(&self, cid: u32) -> Option<String> {
        // CID 0 is .notdef in every ordering.
        if cid == 0 {
            return None;
        }
        match self.0.lookup_bf_string(cid)? {
            BfString::Char(c) => Some(c.to_string()),
            BfString::String(s) => Some(s),
        }
    }
}

/// The CID of `code` (`len` bytes) through a predefined CMap.
pub(crate) fn cid(cmap: &CMap, code: u32, len: u8) -> Option<u32> {
    cmap.lookup_cid_code(code, len)
}

/// Codespace of a predefined CMap as markkit code ranges.
pub(crate) fn codespace(cmap: &CMap) -> Vec<(u8, u32, u32)> {
    let mut out = Vec::new();
    for c in std::iter::successors(Some(cmap), |c| c.base()) {
        if !c.codespace_ranges().is_empty() {
            out = c
                .codespace_ranges()
                .iter()
                .filter(|r| (1..=4).contains(&r.byte_len()))
                .map(|r| (r.byte_len(), r.low(), r.high()))
                .collect();
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(enc: &str, code: u32, len: u8) -> Option<String> {
        let cmap = predefined(enc.as_bytes()).unwrap();
        let ord = Ordering::from_family(&collection_of(&cmap).unwrap()).unwrap();
        ord.text(cid(&cmap, code, len)?)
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
        assert!(collection_of(&id).is_none());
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
}
