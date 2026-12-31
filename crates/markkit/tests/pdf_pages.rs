//! PDF page selection, per-page output and layout modes.
#![cfg(feature = "pdf")]
mod common;
use common::*;
use markkit::{DocumentHint, Error, Markkit, MarkkitBuilder, PageSelection, PdfLayoutMode};

fn text(y: u32, s: &str) -> String {
    format!("BT /F1 10 Tf 72 {y} Td ({s}) Tj ET\n")
}

fn three_pages() -> Vec<u8> {
    pdf_pages(&[
        &text(700, "Page one text"),
        "",
        &text(700, "Page three text"),
    ])
}

fn run(b: MarkkitBuilder, bytes: &[u8]) -> markkit::Result<markkit::Extraction> {
    b.build()
        .extract_document_sync(bytes, DocumentHint::default())
}

fn sel(s: &str) -> PageSelection {
    s.parse().unwrap()
}

#[test]
fn selection_parses_ranges_open_ends_and_order() {
    assert_eq!(sel("1,3-5").to_string(), "1,3-5");
    assert_eq!(sel(" 2- ").to_string(), "2-");
    assert_eq!(sel("3,1").to_string(), "3,1");
    for bad in [
        "",
        "0",
        "1,",
        "a",
        "-3",
        "5-2",
        "1-0",
        "4294967296",
        "1;2",
        "+1",
    ] {
        assert!(bad.parse::<PageSelection>().is_err(), "{bad:?} accepted");
    }
    let long = "1,".repeat(PageSelection::MAX_LEN / 2) + "1";
    assert!(long.parse::<PageSelection>().is_err());
}

#[test]
fn selected_pages_in_request_order_keep_original_numbers() {
    let e = run(
        Markkit::builder().pdf_pages(sel("3,1")).pdf_layout(true),
        &three_pages(),
    )
    .unwrap();
    assert_eq!(e.markdown, "Page three text\n\nPage one text\n");
    assert_eq!(e.stats.pages, Some(2));
    let layout = e.layout.unwrap();
    assert_eq!(
        layout.pages.iter().map(|p| p.page).collect::<Vec<_>>(),
        [3, 1]
    );

    let e = run(Markkit::builder().pdf_pages(sel("2-")), &three_pages()).unwrap();
    assert_eq!(e.markdown, "Page three text\n");
    assert_eq!(e.stats.pages, Some(2));
}

#[test]
fn split_pages_returns_markdown_size_and_text_flag_per_page() {
    let e = run(Markkit::builder().split_pages(true), &three_pages()).unwrap();
    let pages = e.pages.unwrap();
    assert_eq!(
        pages
            .iter()
            .map(|p| (p.page, p.markdown.as_str(), p.has_text))
            .collect::<Vec<_>>(),
        [
            (1, "Page one text\n", true),
            (2, "", false),
            (3, "Page three text\n", true)
        ]
    );
    assert_eq!((pages[0].width, pages[0].height), (612.0, 792.0));
    // Off by default, and absent from JSON.
    let e = run(Markkit::builder(), &three_pages()).unwrap();
    assert!(e.pages.is_none());
    assert!(!serde_json::to_string(&e).unwrap().contains("\"pages\":["));
}

#[test]
fn split_pages_follows_selection_order() {
    let e = run(
        Markkit::builder().split_pages(true).pdf_pages(sel("3,1")),
        &three_pages(),
    )
    .unwrap();
    let pages = e.pages.unwrap();
    assert_eq!(
        pages
            .iter()
            .map(|p| (p.page, p.markdown.as_str()))
            .collect::<Vec<_>>(),
        [(3, "Page three text\n"), (1, "Page one text\n")]
    );
}

#[test]
fn out_of_range_and_repeated_pages_are_errors() {
    for s in ["4", "2-9", "1,1", "1-2,2"] {
        let err = run(Markkit::builder().pdf_pages(sel(s)), &three_pages()).unwrap_err();
        assert!(matches!(err, Error::PdfExtract(_)), "{s}: {err:?}");
    }
}

#[test]
fn security_selection_is_bounded_by_max_pdf_pages() {
    // A huge open range never expands past the page cap or the document.
    let e = run(
        Markkit::builder().pdf_pages(sel("1-")).max_pdf_pages(2),
        &three_pages(),
    )
    .unwrap();
    assert_eq!(e.stats.pages, Some(2));
    assert!(
        e.warnings
            .iter()
            .any(|w| w.code.as_str() == "truncated_pdf")
    );
    let err = run(
        Markkit::builder().pdf_pages(sel("1-4000000000")),
        &three_pages(),
    )
    .unwrap_err();
    assert!(matches!(err, Error::PdfExtract(_)));
}

#[test]
fn security_page_markdown_shares_the_output_limit() {
    let body = (0..20)
        .map(|i| text(700 - i * 14, "Some words on a line"))
        .collect::<String>();
    let bytes = pdf_pages(&[&body]);
    let whole = run(Markkit::builder(), &bytes).unwrap().markdown.len();
    // Enough for the document, not for the document plus its page copy.
    assert!(run(Markkit::builder().max_output_size(whole + 8), &bytes).is_ok());
    let err = run(
        Markkit::builder()
            .split_pages(true)
            .max_output_size(whole + 8),
        &bytes,
    )
    .unwrap_err();
    assert!(matches!(err, Error::ResourceLimit(_)), "{err:?}");
}

fn row(y: u32, left: &str, right: &str) -> String {
    format!("BT /F1 10 Tf 72 {y} Td ({left}) Tj ET\nBT /F1 10 Tf 300 {y} Td ({right}) Tj ET\n")
}

fn mode(m: PdfLayoutMode, content: &str) -> String {
    run(
        Markkit::builder().pdf_layout_mode(m),
        &pdf_pages(&[content]),
    )
    .unwrap()
    .markdown
}

#[test]
fn layout_modes_switch_column_and_table_inference() {
    let columns = row(700, "Left first", "Right first") + &row(686, "Left second", "Right second");
    assert_eq!(
        mode(PdfLayoutMode::Auto, &columns),
        "Left first Left second\n\nRight first Right second\n"
    );
    // Raw reads whole baselines across the gutter.
    assert_eq!(
        mode(PdfLayoutMode::Raw, &columns),
        "Left first Right first Left second Right second\n"
    );

    let numeric = row(700, "Item", "Qty") + &row(684, "Apples", "3") + &row(668, "Pears", "2");
    let table = "| Item | Qty |\n| --- | --- |\n| Apples | 3 |\n| Pears | 2 |\n";
    assert_eq!(mode(PdfLayoutMode::Auto, &numeric), table);
    assert_eq!(mode(PdfLayoutMode::Tables, &numeric), table);
    assert!(!mode(PdfLayoutMode::Columns, &numeric).contains('|'));
    assert!(!mode(PdfLayoutMode::Raw, &numeric).contains('|'));

    // Aligned short words without numbers: a table only when asked for.
    let words = row(700, "Name", "Role") + &row(684, "Ann", "Lead") + &row(668, "Bob", "Dev");
    assert!(!mode(PdfLayoutMode::Auto, &words).contains('|'));
    assert_eq!(
        mode(PdfLayoutMode::Tables, &words),
        "| Name | Role |\n| --- | --- |\n| Ann | Lead |\n| Bob | Dev |\n"
    );
}

#[test]
fn layout_mode_parses_from_text() {
    for (s, m) in [
        ("auto", PdfLayoutMode::Auto),
        ("raw", PdfLayoutMode::Raw),
        ("columns", PdfLayoutMode::Columns),
        ("tables", PdfLayoutMode::Tables),
    ] {
        assert_eq!(s.parse::<PdfLayoutMode>().unwrap(), m);
    }
    assert!("grid".parse::<PdfLayoutMode>().is_err());
}
