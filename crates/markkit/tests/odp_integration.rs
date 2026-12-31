//! ODP (OpenDocument presentation) → Markdown integration tests.

#![cfg(feature = "odt")]

mod common;

use common::*;
use markkit::{DocumentHint, Error, Markkit, WarningCode, format::Format};

fn try_extract_with(m: &Markkit, bytes: &[u8]) -> markkit::Result<markkit::Extraction> {
    m.extract_document_sync(bytes, DocumentHint::default())
}

fn extract(bytes: &[u8]) -> markkit::Extraction {
    try_extract_with(&Markkit::builder().build(), bytes).unwrap()
}

fn title(t: &str) -> String {
    format!(
        r#"<draw:frame presentation:class="title"><draw:text-box><text:p>{t}</text:p></draw:text-box></draw:frame>"#
    )
}

fn outline(items: &[&str]) -> String {
    let items: String = items
        .iter()
        .map(|i| format!("<text:list-item><text:p>{i}</text:p></text:list-item>"))
        .collect();
    format!(
        r#"<draw:frame presentation:class="outline"><draw:text-box><text:list text:style-name="L1">{items}</text:list></draw:text-box></draw:frame>"#
    )
}

fn page(name: &str, inner: &str) -> String {
    format!(r#"<draw:page draw:name="{name}" draw:style-name="dp1">{inner}</draw:page>"#)
}

const AUTO: &str = r#"<style:style style:name="dp1" style:family="drawing-page"/><style:style style:name="dpHidden" style:family="drawing-page"><style:drawing-page-properties presentation:visibility="hidden"/></style:style><text:list-style style:name="L1"><text:list-level-style-bullet text:level="1" text:bullet-char="●"/><text:list-level-style-bullet text:level="2" text:bullet-char="–"/></text:list-style><text:list-style style:name="N1"><text:list-level-style-number text:level="1" style:num-format="1"/></text:list-style><style:style style:name="T1" style:family="text"><style:text-properties fo:font-weight="bold"/></style:style>"#;

#[test]
fn slides_titles_bullets_and_notes() {
    let body = format!(
        "{}{}",
        page(
            "page1",
            &format!(
                "{}{}<presentation:notes><draw:page-thumbnail/><draw:frame presentation:class=\"notes\"><draw:text-box><text:p>Say hello.</text:p></draw:text-box></draw:frame></presentation:notes>",
                title("Intro"),
                outline(&[
                    "First",
                    "Second <text:span text:style-name=\"T1\">bold</text:span>"
                ])
            )
        ),
        page("page2", &title("Only a title"))
    );
    let bytes = odp_with(AUTO, &body, None);
    let e = try_extract_with(
        &Markkit::builder().include_slide_notes(true).build(),
        &bytes,
    )
    .unwrap();
    assert_eq!(e.format, Format::Odp);
    assert_eq!(
        e.markdown,
        "## Slide 1: Intro\n\n- First\n- Second **bold**\n\n### Notes\n\nSay hello.\n\n## Slide 2: Only a title\n"
    );
    // Speaker notes are presenter-only: off by default.
    assert_eq!(
        extract(&bytes).markdown,
        "## Slide 1: Intro\n\n- First\n- Second **bold**\n\n## Slide 2: Only a title\n"
    );
    assert_eq!(e.stats.pages, Some(2));
    assert_eq!(e.title.as_deref(), Some("Intro"));
    assert!(e.warnings.is_empty(), "{:?}", e.warnings);
}

#[test]
fn nested_and_numbered_lists_text_boxes_shapes_groups_tables() {
    let nested = r#"<draw:frame presentation:class="outline"><draw:text-box><text:list text:style-name="L1"><text:list-item><text:p>Top</text:p><text:list><text:list-item><text:p>Child</text:p></text:list-item></text:list></text:list-item></text:list></draw:text-box></draw:frame>"#;
    let numbered = r#"<draw:frame><draw:text-box><text:list text:style-name="N1"><text:list-item><text:p>One</text:p></text:list-item><text:list-item><text:p>Two</text:p></text:list-item></text:list></draw:text-box></draw:frame>"#;
    let text_box = r#"<draw:frame><draw:text-box><text:p>Free <text:a xlink:href="https://example.com">link</text:a></text:p></draw:text-box></draw:frame>"#;
    let group =
        r#"<draw:g><draw:custom-shape><text:p>In a shape</text:p></draw:custom-shape></draw:g>"#;
    let table = r#"<draw:frame><table:table><table:table-row><table:table-cell><text:p>A</text:p></table:table-cell><table:table-cell><text:p>B</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell><text:p>1|2</text:p></table:table-cell><table:table-cell><text:p>3</text:p></table:table-cell></table:table-row></table:table></draw:frame>"#;
    let footer = r#"<draw:frame presentation:class="footer"><draw:text-box><text:p>Footer</text:p></draw:text-box></draw:frame><draw:frame presentation:class="page-number"><draw:text-box><text:p>7</text:p></draw:text-box></draw:frame>"#;
    let body = page(
        "p",
        &format!("{nested}{numbered}{text_box}{group}{table}{footer}"),
    );
    let e = extract(&odp_with(AUTO, &body, Some("Deck title")));
    assert_eq!(
        e.markdown,
        "## Slide 1\n\n- Top\n  - Child\n\n1. One\n2. Two\n\nFree [link](https://example.com)\n\nIn a shape\n\n| A | B |\n| --- | --- |\n| 1\\|2 | 3 |\n"
    );
    assert_eq!(e.title.as_deref(), Some("Deck title"));
    assert_eq!(e.stats.tables, Some(1));
}

#[test]
fn hidden_slides_skipped_by_default() {
    let body = format!(
        "{}<draw:page draw:name=\"h\" draw:style-name=\"dpHidden\">{}</draw:page>{}",
        page("a", &title("Shown")),
        title("Secret"),
        page("c", &title("Last"))
    );
    let bytes = odp_with(AUTO, &body, None);
    let e = extract(&bytes);
    assert_eq!(e.markdown, "## Slide 1: Shown\n\n## Slide 3: Last\n");
    assert_eq!(e.stats.pages, Some(2));
    assert!(
        e.warnings
            .iter()
            .any(|w| w.code == WarningCode::HiddenSlideSkipped),
        "{:?}",
        e.warnings
    );
    let all = try_extract_with(
        &Markkit::builder().include_hidden_content(true).build(),
        &bytes,
    )
    .unwrap();
    assert!(
        all.markdown.contains("## Slide 2: Secret"),
        "{}",
        all.markdown
    );
}

#[test]
fn detected_by_extension_content_type_and_mimetype() {
    assert_eq!(Format::from_extension("odp"), Format::Odp);
    assert_eq!(Format::from_extension("otp"), Format::Odp);
    assert_eq!(
        Format::from_content_type("application/vnd.oasis.opendocument.presentation"),
        Format::Odp
    );
    let bytes = odp_with(AUTO, &page("p", &title("T")), None);
    let e = Markkit::builder()
        .build()
        .extract_document_sync(&bytes, DocumentHint::file_name("deck.odp"))
        .unwrap();
    assert_eq!(e.format, Format::Odp);
}

#[test]
fn security_malformed_and_mislabelled_inputs_fail_cleanly() {
    let m = Markkit::builder().build();
    // A text document handed to the presentation reader.
    let odt_bytes = odt("<text:p>x</text:p>");
    assert!(matches!(
        m.extract_document_sync(&odt_bytes, DocumentHint::file_name("x.odp")),
        Err(Error::OdpExtract(_))
    ));
    // Presentation mimetype, no presentation body.
    let no_body = zip_bytes(&[
        ("mimetype", b"application/vnd.oasis.opendocument.presentation"),
        (
            "content.xml",
            br#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"><office:body/></office:document-content>"#,
        ),
    ]);
    assert!(matches!(
        m.extract_document_sync(&no_body, DocumentHint::default()),
        Err(Error::OdpExtract(_))
    ));
    // Truncated archives never panic.
    let bytes = odp_with(AUTO, &page("p", &title("T")), None);
    for cut in (0..bytes.len()).step_by(7) {
        let _ = m.extract_document_sync(&bytes[..cut], DocumentHint::file_name("x.odp"));
    }
}

#[test]
fn security_deeply_nested_groups_are_bounded() {
    let mut inner = r#"<draw:custom-shape><text:p>deep</text:p></draw:custom-shape>"#.to_string();
    for _ in 0..600 {
        inner = format!("<draw:g>{inner}</draw:g>");
    }
    let r = Markkit::builder().build().extract_document_sync(
        &odp_with(AUTO, &page("p", &inner), None),
        DocumentHint::default(),
    );
    // Past the XML depth cap the document is rejected, never a stack overflow.
    assert!(matches!(r, Err(Error::ResourceLimit(_))), "{r:?}");
}

#[test]
fn real_deck_converted_by_libreoffice() {
    // tests/fixtures/pptx/deck.pptx saved as ODP by LibreOffice: same Markdown
    // as the PPTX reader (LibreOffice splits the outline into one `text:list`
    // per paragraph and nests level 2 in an item holding only a list).
    let bytes = std::fs::read(format!(
        "{}/tests/fixtures/odp/deck.odp",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let e = try_extract_with(
        &Markkit::builder().include_slide_notes(true).build(),
        &bytes,
    )
    .unwrap();
    assert_eq!(e.title.as_deref(), Some("Quarterly Review"));
    assert_eq!(
        e.markdown,
        "## Slide 1: Q3 Results\n\nPrepared by Finance\n\n## Slide 2: Highlights\n\n- Revenue up 12%\n  - EMEA strongest\n- **Bold** [docs](https://example.com/q3)\n\n### Notes\n\nMention the hiring freeze.\n\n## Slide 3: Numbers\n\n| Region | Revenue |\n| --- | --- |\n| EMEA | 1.2M |\n| APAC | 0.9 \\| 1.0M |\n\nSource: internal\n"
    );
    assert_eq!(
        e.warnings.iter().map(|w| w.code).collect::<Vec<_>>(),
        vec![WarningCode::HiddenSlideSkipped]
    );
}

#[test]
fn zero_width_spaces_are_dropped() {
    let body = page(
        "page1",
        &format!(
            "{}{}",
            title("Plan\u{200B}"),
            outline(&["Step\u{200B}", "\u{FEFF}Done \u{200B}"])
        ),
    );
    let e = extract(&odp_with(AUTO, &body, None));
    assert_eq!(e.markdown, "## Slide 1: Plan\n\n- Step\n- Done\n");
}

#[test]
fn frame_text_box_wins_over_earlier_table() {
    // A frame's first text box is used even when a table precedes it; the
    // table must leave no output, count or warning behind.
    let frame = r#"<draw:frame><table:table><table:table-row><table:table-cell><text:p>TBL</text:p></table:table-cell></table:table-row></table:table><draw:text-box><text:p>Box</text:p></draw:text-box></draw:frame>"#;
    let e = extract(&odp_with(
        "",
        &format!("<draw:page>{frame}</draw:page>"),
        None,
    ));
    assert!(e.markdown.contains("Box"), "{}", e.markdown);
    assert!(!e.markdown.contains("TBL"), "{}", e.markdown);
}

#[test]
fn security_deep_groups_fit_small_stack_at_max_depth() {
    let k = 490;
    let body = format!(
        "<draw:page>{}<draw:frame><draw:text-box><text:p>deep</text:p></draw:text-box></draw:frame>{}</draw:page>",
        "<draw:g>".repeat(k),
        "</draw:g>".repeat(k)
    );
    let bytes = odp_with("", &body, None);
    let md = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            let m = Markkit::builder().max_nesting_depth(512).build();
            try_extract_with(&m, &bytes).map(|e| e.markdown)
        })
        .unwrap()
        .join()
        .expect("no stack overflow")
        .unwrap();
    assert!(md.contains("deep"), "{md}");
}
