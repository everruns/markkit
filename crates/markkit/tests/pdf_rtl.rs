//! Right-to-left PDF text (Arabic, Hebrew, Persian, Urdu): logical order from
//! visual text layers, `pdf_rtl` modes, the uncertainty warning, and bounds.

#![cfg(feature = "pdf")]

mod common;

use std::collections::BTreeMap;

use common::*;
use markkit::{DocumentHint, Markkit, MarkkitBuilder, PdfRtl, WarningCode};

/// A Type0/Identity-H font whose `ToUnicode` maps one code per distinct
/// glyph text. `runs`: `(x, y, Tz, glyphs)`; each glyph is shown in order in
/// one `Tj` (a glyph may map to several characters, like a lam-alef ligature).
fn rtl_pdf(runs: &[(f32, f32, i32, Vec<&str>)]) -> Vec<u8> {
    let mut codes = BTreeMap::new();
    for (_, _, _, glyphs) in runs {
        for g in glyphs {
            let n = codes.len() + 1;
            codes.entry(g.to_string()).or_insert(n);
        }
    }
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
         1 begincodespacerange <0000> <FFFF> endcodespacerange\n",
    );
    cmap.push_str(&format!("{} beginbfchar\n", codes.len()));
    for (text, code) in &codes {
        let hex = text
            .encode_utf16()
            .map(|u| format!("{u:04X}"))
            .collect::<String>();
        cmap.push_str(&format!("<{code:04X}> <{hex}>\n"));
    }
    cmap.push_str("endbfchar\nendcmap end end");
    let mut content = String::new();
    for (x, y, tz, glyphs) in runs {
        let hex = glyphs
            .iter()
            .map(|g| format!("{:04X}", codes[*g]))
            .collect::<String>();
        content.push_str(&format!(
            "BT /F2 12 Tf {tz} Tz 1 0 0 1 {x} {y} Tm <{hex}> Tj ET\n"
        ));
    }
    let font = "<< /Type /Font /Subtype /Type0 /BaseFont /Sub+Font /Encoding /Identity-H /DescendantFonts [9 0 R] /ToUnicode 8 0 R >>";
    let desc = "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Sub+Font /DW 500 >>";
    pdf_pages_with(
        &[&content],
        "/F2 7 0 R",
        &[
            b"<< >>".to_vec(),
            font.as_bytes().to_vec(),
            pdf_stream("", cmap.as_bytes()),
            desc.as_bytes().to_vec(),
        ],
    )
}

/// One glyph per character.
fn glyphs(s: &str) -> Vec<&str> {
    s.char_indices()
        .map(|(i, c)| &s[i..i + c.len_utf8()])
        .collect()
}

/// Lines painted left to right, one `Tj` each, 30pt apart.
fn lines(painted: &[&str]) -> Vec<u8> {
    let runs = painted
        .iter()
        .enumerate()
        .map(|(i, l)| (72.0, 700.0 - 30.0 * i as f32, 100, glyphs(l)))
        .collect::<Vec<_>>();
    rtl_pdf(&runs)
}

fn run(b: MarkkitBuilder, pdf: &[u8]) -> markkit::Extraction {
    b.build()
        .extract_document_sync(pdf, DocumentHint::content_type("application/pdf"))
        .unwrap()
}
fn extract(pdf: &[u8]) -> markkit::Extraction {
    run(Markkit::builder(), pdf)
}
fn text_lines(e: &markkit::Extraction) -> Vec<String> {
    e.markdown
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}
fn uncertain(e: &markkit::Extraction) -> bool {
    e.warnings
        .iter()
        .any(|w| w.code == WarningCode::PdfRtlUncertain)
}

#[test]
fn visual_hebrew_and_arabic_become_logical() {
    let e = extract(&lines(&[
        "םלוע םולש",
        "ﻢﻜﻴﻠﻋ ﻡﻼﺴﻟﺍ",
        "ﺭﻻﻭﺩ 1,234.50 ﻎﻠﺒﻤﻟﺍ",
        "ﺪﻳﺪﺟ PDF ﻒﻠﻣ",
        "2026 (ABC-123) ﺓﺭﻮﺗﺎﻔﻟﺍ",
        "?עמשנ המ",
    ]));
    assert_eq!(
        text_lines(&e),
        [
            "שלום עולם",
            "السلام عليكم",
            "المبلغ 1,234.50 دولار",
            "ملف PDF جديد",
            "الفاتورة (ABC-123) 2026",
            "מה נשמע?",
        ]
    );
    assert!(!uncertain(&e), "{:?}", e.warnings);
}

#[test]
fn persian_and_urdu_function_words_and_final_letters() {
    let e = extract(&lines(&["تسا بوخ نیا", "ںیہ ےسیک پآ"]));
    assert_eq!(text_lines(&e), ["این خوب است", "آپ کیسے ہیں"]);
    assert!(!uncertain(&e));
}

#[test]
fn logical_text_layer_is_kept() {
    let e = extract(&lines(&["שלום עולם", "السلام عليكم", "Plain English line."]));
    assert_eq!(
        text_lines(&e),
        ["שלום עולם", "السلام عليكم", "Plain English line."]
    );
    assert!(!uncertain(&e));
}

#[test]
fn visual_ltr_paragraph_reverses_only_rtl_spans() {
    let e = extract(&lines(&[
        "Item: םולש / END",
        "Order: 12345 הנמזה רפסמ / END",
    ]));
    assert_eq!(
        text_lines(&e),
        ["Item: שלום / END", "Order: מספר הזמנה 12345 / END"]
    );
}

#[test]
fn ambiguous_line_follows_page_evidence_or_is_flagged() {
    // "ספר" alone has no order evidence; the page's other line is clearly
    // visual (two word-final letters at word starts), so it follows the page.
    let e = extract(&lines(&["רפס", "םלוע םולש"]));
    assert_eq!(text_lines(&e), ["ספר", "שלום עולם"]);
    assert!(!uncertain(&e), "{:?}", e.warnings);
    // With no evidence anywhere the visual default applies, flagged.
    let e = extract(&lines(&["רפס", "Plain line"]));
    assert_eq!(text_lines(&e), ["ספר", "Plain line"]);
    let w = e
        .warnings
        .iter()
        .find(|w| w.code == WarningCode::PdfRtlUncertain)
        .expect("flagged");
    assert!(w.detail.contains("1 right-to-left line"), "{}", w.detail);
    assert!(w.detail.contains("page(s) 1"), "{}", w.detail);
}

#[test]
fn explicit_modes() {
    let pdf = lines(&["ﻢﻜﻴﻠﻋ ﻡﻼﺴﻟﺍ"]);
    let with = |m| text_lines(&run(Markkit::builder().pdf_rtl(m), &pdf));
    assert_eq!(with(PdfRtl::Auto), ["السلام عليكم"]);
    assert_eq!(with(PdfRtl::VisualRtl), ["السلام عليكم"]);
    // Logical: sequence kept, presentation forms expanded.
    assert_eq!(with(PdfRtl::Logical), ["مكيلع ملاسلا"]);
    // Preserve: decoded sequence and forms untouched.
    assert_eq!(with(PdfRtl::Preserve), ["ﻢﻜﻴﻠﻋ ﻡﻼﺴﻟﺍ"]);
    let pdf = lines(&["Item: םולש / END"]);
    assert_eq!(
        text_lines(&run(Markkit::builder().pdf_rtl(PdfRtl::VisualLtr), &pdf)),
        ["Item: שלום / END"]
    );
    assert_eq!("visual-rtl".parse::<PdfRtl>(), Ok(PdfRtl::VisualRtl));
    assert!("rtl".parse::<PdfRtl>().is_err());
    assert_eq!(PdfRtl::default(), PdfRtl::Auto);
}

#[test]
fn lam_alef_glyph_keeps_letter_order() {
    // Visual "سلام": meem, one lam-alef glyph mapped to "لا", seen.
    let e = extract(&rtl_pdf(&[(72.0, 700.0, 100, vec!["م", "لا", "س"])]));
    assert_eq!(text_lines(&e), ["سلام"]);
}

#[test]
fn glyphs_advancing_leftwards_read_in_logical_order() {
    // Negative horizontal scaling paints each glyph left of the previous one:
    // the content order is logical, the page shows it right to left.
    let e = extract(&rtl_pdf(&[(300.0, 700.0, -100, glyphs("שלום עולם"))]));
    assert_eq!(text_lines(&e), ["שלום עולם"]);
}

#[test]
fn rtl_page_reads_right_column_first() {
    let mut runs = Vec::new();
    for (i, (right, left)) in [
        ("ראשון עמוד", "שני עמוד"),
        ("ימין שורה", "שמאל שורה"),
        ("סוף ימין", "סוף שמאל"),
    ]
    .iter()
    .enumerate()
    {
        let y = 700.0 - 40.0 * i as f32;
        // Logical text layer, painted left to right.
        runs.push((330.0, y, 100, glyphs(right)));
        runs.push((72.0, y, 100, glyphs(left)));
    }
    let e = extract(&rtl_pdf(&runs));
    let text = text_lines(&e);
    let right = text.iter().position(|l| l == "ראשון עמוד").unwrap();
    let left = text.iter().position(|l| l == "שני עמוד").unwrap();
    assert!(right < left, "{text:?}");
}

#[test]
fn layout_spans_keep_decoded_strings() {
    let e = run(Markkit::builder().pdf_layout(true), &lines(&["םלוע םולש"]));
    assert_eq!(text_lines(&e), ["שלום עולם"]);
    let layout = e.layout.unwrap();
    let span = &layout.pages[0].spans[0];
    assert_eq!(span.text, "םלוע םולש");
}

// ─── Security ───────────────────────────────────────────────────────────

#[test]
fn explicit_bidi_controls_keep_sequence_and_flag() {
    let e = extract(&lines(&["םלוע\u{202E} םולש"]));
    assert_eq!(text_lines(&e), ["םלוע\u{202E} םולש"]);
    assert!(uncertain(&e));
}

#[test]
fn long_lines_and_mark_floods_are_bounded() {
    // Over MAX_LINE_BYTES: kept in sequence (flagged), never reordered.
    let long = "םולש ".repeat(9_000);
    let pdf = rtl_pdf(&[(0.0, 700.0, 1, glyphs(long.trim_end()))]);
    let start = std::time::Instant::now();
    let e = extract(&pdf);
    assert!(start.elapsed().as_secs() < 10);
    assert!(uncertain(&e));
    assert!(e.markdown.trim_start().starts_with("םולש"));
    // A base followed by thousands of marks stays one cluster.
    let flood = format!("ם{}ש", "\u{05B8}".repeat(5_000));
    let e = extract(&lines(&[&flood]));
    let out = text_lines(&e).join("");
    assert_eq!(out.chars().filter(|c| *c == '\u{05B8}').count(), 5_000);
}

#[test]
fn output_limits_still_apply() {
    let pdf = lines(&["םלוע םולש"; 40]);
    let err = Markkit::builder()
        .max_output_size(64)
        .build()
        .extract_document_sync(&pdf, DocumentHint::content_type("application/pdf"));
    assert!(err.is_err());
}
