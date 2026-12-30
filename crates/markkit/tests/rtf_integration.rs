//! RTF → Markdown integration tests (fixtures written inline).

#![cfg(feature = "rtf")]

use markkit::{DocumentHint, Error, Markkit, WarningCode, format::Format};

fn extract(rtf: &str) -> markkit::Extraction {
    Markkit::builder()
        .build()
        .extract_document_sync(rtf.as_bytes(), DocumentHint::default())
        .unwrap()
}

fn md(rtf: &str) -> String {
    extract(rtf).markdown
}

#[test]
fn paragraphs_formatting_and_detection() {
    let e = extract(
        r"{\rtf1\ansi\deff0{\fonttbl{\f0 Times New Roman;}}{\colortbl;\red0\green0\blue0;}
{\info{\title Quarterly Report}{\author Someone}}
\pard Plain \b bold\b0 , \i italic\i0  and \strike gone\strike0 .\par
Second\line line.\par}",
    );
    assert_eq!(e.format, Format::Rtf);
    assert_eq!(e.title.as_deref(), Some("Quarterly Report"));
    assert_eq!(
        e.markdown,
        "Plain **bold**, *italic* and ~~gone~~.\n\nSecond  \nline.\n"
    );
    assert_eq!(e.stats.paragraphs, Some(2));
}

#[test]
fn detection_by_name_and_type() {
    assert_eq!(Format::from_extension("rtf"), Format::Rtf);
    assert_eq!(Format::from_content_type("application/rtf"), Format::Rtf);
    assert_eq!(
        Format::from_content_type("text/rtf; charset=x"),
        Format::Rtf
    );
}

#[test]
fn code_pages_and_unicode() {
    // windows-1251 via \ansicpg, \fcharset204 font, and \u with \uc fallback skipping.
    let out = md(r"{\rtf1\ansi\ansicpg1251 \'cf\'f0\'e8\'e2\'b3\'f2\par}");
    assert_eq!(out, "Привіт\n");
    let out = md(
        r"{\rtf1\ansi{\fonttbl{\f0\fcharset0 Arial;}{\f1\fcharset204 Arial Cyr;}}\f1 \'ca\'e8\'df\'e2\f0  caf\'e9\par}",
    );
    assert_eq!(out, "КиЯв café\n");
    let out = md(r"{\rtf1\ansi\uc1 \u21644?\u24179?\uc2 \u12354??\par}");
    assert_eq!(out, "和平あ\n");
    // Negative \u values are UTF-16 code units above 0x7FFF.
    assert_eq!(md(r"{\rtf1 \u-1793?\par}"), "\u{f8ff}\n");
}

#[test]
fn headings_lists_and_links() {
    let out = md(
        r#"{\rtf1\ansi{\stylesheet{\s0 Normal;}{\s1 heading 1;}{\s2 Heading 2;}}
\pard\s1 Intro\par
\pard\s2 Details\par
\pard\outlinelevel2 Deeper\par
\pard{\listtext\'95\tab}\ls1\ilvl0 Apple\par
\pard{\listtext\'95\tab}\ls1\ilvl1 Seed\par
\pard{\listtext 1.\tab}\ls2\ilvl0 One\par
\pard{\listtext 2.\tab}\ls2\ilvl0 Two\par
\pard See {\field{\*\fldinst{HYPERLINK "https://example.com/a b"}}{\fldrslt{docs}}} now.\par}"#,
    );
    assert_eq!(
        out,
        "# Intro\n\n## Details\n\n### Deeper\n\n- Apple\n  - Seed\n\n1. One\n2. Two\n\nSee [docs](https://example.com/a%20b) now.\n"
    );
}

#[test]
fn tables() {
    let out = md(r"{\rtf1\ansi
\trowd\cellx1000\cellx2000\pard\intbl Name\cell\pard\intbl Qty\cell\row
\trowd\cellx1000\cellx2000\pard\intbl Apple\cell\pard\intbl 3|4\cell\row
\pard After.\par}");
    assert_eq!(
        out,
        "| Name | Qty |\n| --- | --- |\n| Apple | 3\\|4 |\n\nAfter.\n"
    );
}

#[test]
fn skipped_destinations_and_hidden_text() {
    let e = extract(
        r"{\rtf1\ansi{\header Page header}{\footer Footer}{\*\generator Word;}{\*\unknownthing secret}
{\pict\pngblip 89504e47}Body {\v hidden}text{\footnote note}.\par}",
    );
    assert_eq!(e.markdown, "Body text.\n");
    assert!(
        e.warnings
            .iter()
            .any(|w| w.code == WarningCode::HiddenContentSkipped)
    );
}

#[test]
fn hostile_input_is_bounded() {
    // Group bomb: nesting past the limit is a resource error, not a stack overflow.
    let deep = format!("{{\\rtf1 {}x{}}}", "{".repeat(100_000), "}".repeat(100_000));
    let err = Markkit::builder()
        .build()
        .extract_document_sync(deep.as_bytes(), DocumentHint::default())
        .unwrap_err();
    assert!(matches!(err, Error::ResourceLimit(_)), "{err}");

    // Truncated and junk input never panics.
    for junk in [
        r"{\rtf1",
        r"{\rtf1 \'",
        r"{\rtf1 \'zz \u \u-99999999999 \uc999 \ls\ilvl-5 }}}}",
        r"{\rtf1 \cell\row\row\cell\par}",
        r"{\rtf1{\field{\*\fldinst HYPERLINK}{\fldrslt x}}}",
    ] {
        let _ = Markkit::builder()
            .build()
            .extract_document_sync(junk.as_bytes(), DocumentHint::default());
    }

    // Terminal escapes and other controls are dropped.
    let out = md(r"{\rtf1 a\'1b[31mb\u7?c\u155?d\par}");
    assert_eq!(out, "a\\[31mbcd\n");

    // A huge table row is capped in width.
    let wide = format!(
        "{{\\rtf1 \\trowd\\pard\\intbl {}\\row}}",
        "x\\cell ".repeat(2000)
    );
    let out = md(&wide);
    assert!(out.lines().next().unwrap().matches('|').count() <= 258);
}
