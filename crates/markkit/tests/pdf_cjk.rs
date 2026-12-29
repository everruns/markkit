//! Predefined CJK CMaps and Adobe orderings for composite fonts without
//! `ToUnicode` (feature `pdf-cjk`).

#![cfg(feature = "pdf-cjk")]

mod common;

use common::*;
use markkit::{DocumentHint, Markkit, WarningCode};

fn extract(bytes: &[u8]) -> markkit::Extraction {
    Markkit::builder()
        .build()
        .extract_document_sync(bytes, DocumentHint::content_type("application/pdf"))
        .unwrap()
}

/// A page showing `codes` (hex) in a Type0 font with this `/Encoding` (a name
/// like `/GB-EUC-H`, or embedded CMap data), no `ToUnicode`, and a descendant
/// with `/CIDSystemInfo` `registry`/`ordering` when given.
fn cjk_pdf(encoding: &str, ordering: Option<(&str, &str)>, codes: &str) -> Vec<u8> {
    let enc = if encoding.starts_with('/') {
        encoding
    } else {
        "10 0 R"
    };
    let info = ordering
        .map(|(r, o)| format!("/CIDSystemInfo << /Registry ({r}) /Ordering ({o}) /Supplement 0 >>"))
        .unwrap_or_default();
    let extra = vec![
        b"<< >>".to_vec(),
        format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /CJK /Encoding {enc} /DescendantFonts [9 0 R] >>"
        )
        .into_bytes(),
        b"<< >>".to_vec(),
        format!("<< /Type /Font /Subtype /CIDFontType0 /BaseFont /CJK {info} /DW 1000 >>")
            .into_bytes(),
        pdf_stream("/Type /CMap /CMapName /Custom", encoding.as_bytes()),
    ];
    let content = format!("BT /F2 12 Tf 72 700 Td <{codes}> Tj ET");
    pdf_pages_with(&[&content], "/F2 7 0 R", &extra)
}

fn text(e: &markkit::Extraction) -> String {
    e.markdown.trim().to_string()
}

fn unmapped(e: &markkit::Extraction) -> bool {
    e.warnings
        .iter()
        .any(|w| w.code == WarningCode::PdfUnmappedFont)
}

#[test]
fn predefined_cmap_for_each_adobe_ordering() {
    for (enc, codes, want) in [
        ("/90ms-RKSJ-H", "82A082A241", "あいA"), // Adobe-Japan1, mixed 1- and 2-byte
        ("/GB-EUC-H", "D6D0CEC4", "中文"),       // Adobe-GB1
        ("/ETen-B5-H", "A4A4A4E5", "中文"),      // Adobe-CNS1
        ("/KSC-EUC-H", "C7D1B1DB", "한글"),      // Adobe-Korea1
        ("/UniGB-UCS2-H", "4E2D6587", "中文"),
        ("/UniJIS-UCS2-H", "30423044", "あい"),
        ("/UniKS-UCS2-V", "D55CAE00", "한글"),
    ] {
        let e = extract(&cjk_pdf(enc, None, codes));
        assert_eq!(text(&e), want, "{enc}");
        assert!(!unmapped(&e), "{enc}: {:?}", e.warnings);
    }
}

#[test]
fn identity_with_adobe_ordering_maps_cids() {
    // CID 843 = あ in Adobe-Japan1; CID 4559 = 中 in Adobe-GB1.
    let e = extract(&cjk_pdf("/Identity-H", Some(("Adobe", "Japan1")), "034B"));
    assert_eq!(text(&e), "あ");
    assert!(!unmapped(&e));
    let e = extract(&cjk_pdf("/Identity-V", Some(("Adobe", "GB1")), "11CF"));
    assert_eq!(text(&e), "中");
}

#[test]
fn embedded_encoding_cmap_uses_predefined_base_and_own_cidranges() {
    let usecmap = "/90ms-RKSJ-H usecmap\n";
    let e = extract(&cjk_pdf(usecmap, None, "82A0"));
    assert_eq!(text(&e), "あ");

    let own = "1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
               1 begincidrange <0100> <0101> 4559 endcidrange\n\
               1 begincidchar <0200> 843 endcidchar";
    let e = extract(&cjk_pdf(own, Some(("Adobe", "GB1")), "01000200"));
    // CID 843 in Adobe-GB1 is not あ: the ordering of the font decides.
    assert!(text(&e).starts_with('中'), "{}", text(&e));
    assert!(!unmapped(&e));
}

#[test]
fn unknown_cmap_or_identity_ordering_still_warns() {
    // A name Adobe never predefined: its codes are not CIDs of the font's
    // ordering, so nothing is guessed even with an Adobe CIDSystemInfo.
    for (enc, ord) in [
        ("/Foo-Bar-H", Some(("Adobe", "Japan1"))),
        ("/Identity-H", Some(("Adobe", "Identity"))),
        ("/Identity-H", Some(("Custom", "GB1"))),
        ("/Identity-H", None),
        ("/Foo-Bar-H", None),
        ("/BogusName usecmap", None),
    ] {
        let e = extract(&cjk_pdf(enc, ord, "034B"));
        assert_eq!(text(&e), "", "{enc} {ord:?}");
        assert!(unmapped(&e), "{enc} {ord:?}: {:?}", e.warnings);
    }
}

#[test]
fn cids_beyond_the_table_are_not_guessed() {
    // Valid Adobe-Japan1 font, CIDs past any Supplement and .notdef.
    let e = extract(&cjk_pdf(
        "/Identity-H",
        Some(("Adobe", "Japan1")),
        "FFFF0000034B",
    ));
    assert_eq!(text(&e), "あ");
    // Shift-JIS codes outside the CMap's ranges map to CID 0.
    let e = extract(&cjk_pdf("/90ms-RKSJ-H", None, "FFFF82A0"));
    assert_eq!(text(&e), "あ");
}

#[test]
fn hostile_embedded_encoding_cmaps_are_bounded() {
    // Overflowing and inverted cidranges, a usecmap pointing at itself and
    // at a non-predefined name, and many entries: no panic, no guessing.
    let mut cmap = String::from(
        "/Self usecmap /Self usecmap\n1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
         3 begincidrange <0000> <FFFF> 4294967295 <0010> <0001> 5 <00000000> <FFFFFFFF> 1 endcidrange\n",
    );
    for i in 0..70_000u32 {
        cmap.push_str(&format!(
            "1 begincidchar <{:04X}> 4559 endcidchar\n",
            i & 0xFFFF
        ));
    }
    let e = extract(&cjk_pdf(&cmap, Some(("Adobe", "GB1")), "0002"));
    assert!(text(&e).len() <= "中".len());
}
