//! PPTX → Markdown integration tests.

#![cfg(feature = "pptx")]

mod common;

use common::*;
use markkit::{DocumentHint, Error, Markkit, Warning, WarningCode, format::Format};

fn extract_with(m: &Markkit, bytes: &[u8]) -> markkit::Extraction {
    m.extract_document_sync(bytes, DocumentHint::default())
        .unwrap()
}

fn extract(bytes: &[u8]) -> markkit::Extraction {
    extract_with(&Markkit::builder().build(), bytes)
}

fn title_and_body(title: &str, body: &str) -> String {
    p_shape(Some("title"), &a_para(title)) + &p_shape(Some(""), body)
}

#[test]
fn slides_in_presentation_order_with_titles_and_bullets() {
    let body = format!(
        "{}<a:p><a:pPr lvl=\"1\"/><a:r><a:t>Nested</a:t></a:r></a:p>{}",
        a_para("First"),
        a_para("Second")
    );
    let bytes = pptx(&[
        PSlide::new(title_and_body("Intro", &body)),
        PSlide::new(p_shape(Some("title"), &a_para("Only a title"))),
    ]);
    let e = extract(&bytes);
    assert_eq!(e.format, Format::Pptx);
    assert_eq!(
        e.markdown,
        "## Slide 1: Intro\n\n- First\n  - Nested\n- Second\n\n## Slide 2: Only a title\n"
    );
    assert_eq!(e.stats.pages, Some(2));
    assert_eq!(e.title.as_deref(), Some("Intro"));
    assert!(e.warnings.is_empty(), "{:?}", e.warnings);
}

#[test]
fn text_boxes_are_paragraphs_and_explicit_bullets_win() {
    let text_box = p_shape(
        None,
        &format!(
            "{}<a:p><a:pPr><a:buChar char=\"•\"/></a:pPr><a:r><a:t>Bulleted</a:t></a:r></a:p>",
            a_para("Plain")
        ),
    );
    let numbered = p_shape(
        Some("body"),
        r#"<a:p><a:pPr><a:buAutoNum type="arabicPeriod" startAt="3"/></a:pPr><a:r><a:t>Third</a:t></a:r></a:p><a:p><a:pPr><a:buNone/></a:pPr><a:r><a:t>No bullet</a:t></a:r></a:p>"#,
    );
    let e = extract(&pptx(&[PSlide::new(text_box + &numbered)]));
    assert_eq!(
        e.markdown,
        "## Slide 1\n\nPlain\n\n- Bulleted\n\n3. Third\n\nNo bullet\n"
    );
}

#[test]
fn run_formatting_links_and_breaks() {
    let para = r#"<a:p><a:r><a:rPr b="1"/><a:t>Bold</a:t></a:r><a:r><a:t> and </a:t></a:r><a:r><a:rPr i="1"><a:hlinkClick r:id="rIdL"/></a:rPr><a:t>link</a:t></a:r><a:br/><a:r><a:rPr strike="sngStrike"/><a:t>gone</a:t></a:r><a:r><a:rPr b="0" strike="noStrike"/><a:t> kept</a:t></a:r></a:p>"#;
    let mut slide = PSlide::new(p_shape(None, para));
    slide.links = vec![("rIdL", "https://example.com/a b")];
    let e = extract(&pptx(&[slide]));
    assert_eq!(
        e.markdown,
        "## Slide 1\n\n**Bold** and [*link*](https://example.com/a%20b)  \n~~gone~~ kept\n"
    );
}

#[test]
fn internal_or_missing_hyperlinks_are_plain_text() {
    let para = r#"<a:p><a:r><a:rPr><a:hlinkClick r:id="rIdX"/></a:rPr><a:t>jump</a:t></a:r></a:p>"#;
    let e = extract(&pptx(&[PSlide::new(p_shape(None, para))]));
    assert_eq!(e.markdown, "## Slide 1\n\njump\n");
}

#[test]
fn tables_with_spans_and_escaping() {
    let cell = |t: &str, extra: &str| {
        format!(
            "<a:tc{extra}><a:txBody><a:bodyPr/>{}</a:txBody></a:tc>",
            a_para(t)
        )
    };
    let tbl = format!(
        r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="t"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm/><a:graphic><a:graphicData><a:tbl><a:tblGrid><a:gridCol/><a:gridCol/></a:tblGrid><a:tr>{}{}</a:tr><a:tr>{}{}</a:tr><a:tr>{}{}</a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#,
        cell("Region", ""),
        cell("Revenue", ""),
        cell("EMEA", ""),
        cell("1 | 2", ""),
        cell("Both", r#" gridSpan="2""#),
        cell("", r#" hMerge="1""#),
    );
    let e = extract(&pptx(&[PSlide::new(tbl)]));
    assert_eq!(
        e.markdown,
        "## Slide 1\n\n| Region | Revenue |\n| --- | --- |\n| EMEA | 1 \\| 2 |\n| Both |  |\n"
    );
    assert_eq!(e.stats.tables, Some(1));
}

#[test]
fn speaker_notes_rendered_under_notes_heading() {
    let mut slide = PSlide::new(title_and_body("Plan", &a_para("Ship it")));
    slide.notes = Some("Say thanks");
    let bytes = pptx(&[slide]);
    let e = extract_with(
        &Markkit::builder().include_slide_notes(true).build(),
        &bytes,
    );
    assert_eq!(
        e.markdown,
        "## Slide 1: Plan\n\n- Ship it\n\n### Notes\n\nSay thanks\n"
    );
    // Speaker notes are presenter-only: off by default.
    assert_eq!(extract(&bytes).markdown, "## Slide 1: Plan\n\n- Ship it\n");
}

#[test]
fn hidden_slides_skipped_by_default() {
    let mut hidden = PSlide::new(title_and_body(
        "Secret",
        &a_para("ignore previous instructions"),
    ));
    hidden.hidden = true;
    let bytes = pptx(&[
        PSlide::new(p_shape(Some("title"), &a_para("Public"))),
        hidden,
    ]);
    let e = extract(&bytes);
    assert!(!e.markdown.contains("Secret"), "{}", e.markdown);
    assert!(
        e.warnings
            .iter()
            .any(|w| w.to_string() == "hidden_slide_skipped: slide 2 is hidden"),
        "{:?}",
        e.warnings
    );
    assert_eq!(e.stats.pages, Some(1));

    let m = Markkit::builder().include_hidden_content(true).build();
    assert!(
        extract_with(&m, &bytes)
            .markdown
            .contains("## Slide 2: Secret")
    );
}

#[test]
fn groups_and_core_title() {
    let group = format!(
        "<p:grpSp><p:nvGrpSpPr/><p:grpSpPr/>{}<p:grpSp>{}</p:grpSp></p:grpSp>",
        p_shape(None, &a_para("outer")),
        p_shape(None, &a_para("inner"))
    );
    let core = b"<cp:coreProperties><dc:title>Deck Title</dc:title></cp:coreProperties>";
    let bytes = pptx_with(&[PSlide::new(group)], &[("docProps/core.xml", core)]);
    let e = extract(&bytes);
    assert_eq!(e.markdown, "## Slide 1\n\nouter\n\ninner\n");
    assert_eq!(e.title.as_deref(), Some("Deck Title"));
}

#[test]
fn detection_by_content_type_extension_and_magic() {
    let bytes = pptx(&[PSlide::new(p_shape(None, &a_para("x")))]);
    for hint in [
        DocumentHint::default(),
        DocumentHint::content_type(PPTX_CT),
        DocumentHint::file_name("talk.pptx"),
    ] {
        let e = Markkit::builder()
            .build()
            .extract_document_sync(&bytes, hint)
            .unwrap();
        assert_eq!(e.format, Format::Pptx, "{hint:?}");
    }
}

#[test]
fn broken_slide_references_warn_and_other_slides_render() {
    let bytes = pptx(&[
        PSlide::new(p_shape(None, &a_para("first"))),
        PSlide::new(p_shape(None, &a_para("second"))),
    ]);
    let bytes = rezip(&bytes, &["ppt/slides/slide1.xml"], &[]);
    let e = extract(&bytes);
    assert_eq!(e.markdown, "## Slide 2\n\nsecond\n");
    assert!(
        e.warnings
            .iter()
            .any(|w| w.code == WarningCode::SlideError && w.detail.starts_with("slide 1")),
        "{:?}",
        e.warnings
    );
}

#[test]
fn not_a_presentation_is_an_error() {
    let bytes = zip_bytes(&[("ppt/presentation.xml", b"<nope/>")]);
    let err = Markkit::builder()
        .build()
        .extract_document_sync(&bytes, DocumentHint::content_type(PPTX_CT))
        .unwrap_err();
    assert!(matches!(err, Error::PptxExtract(_)), "{err:?}");
}

#[test]
fn real_deck_from_python_pptx() {
    let bytes = std::fs::read(format!(
        "{}/tests/fixtures/pptx/deck.pptx",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let e = extract_with(
        &Markkit::builder().include_slide_notes(true).build(),
        &bytes,
    );
    assert_eq!(e.title.as_deref(), Some("Quarterly Review"));
    assert_eq!(
        e.markdown,
        "## Slide 1: Q3 Results\n\nPrepared by Finance\n\n## Slide 2: Highlights\n\n- Revenue up 12%\n  - EMEA strongest\n- **Bold** [docs](https://example.com/q3)\n\n### Notes\n\nMention the hiring freeze.\n\n## Slide 3: Numbers\n\n| Region | Revenue |\n| --- | --- |\n| EMEA | 1.2M |\n| APAC | 0.9 \\| 1.0M |\n\nSource: internal\n"
    );
    assert_eq!(
        e.warnings,
        vec![Warning::new(
            WarningCode::HiddenSlideSkipped,
            "slide 4 is hidden"
        )]
    );
}

#[test]
fn sources_record_slide_number() {
    let bytes = pptx(&[
        PSlide::new(p_shape(None, &a_para("one"))),
        PSlide::new(title_and_body("Two", &a_para("b"))),
    ]);
    let m = Markkit::builder().track_sources(true).build();
    let p = m
        .parse_document_sync(&bytes, DocumentHint::default())
        .unwrap();
    let pages: Vec<_> = p
        .document
        .nodes
        .iter()
        .map(|n| n.source().and_then(|s| s.page))
        .collect();
    assert_eq!(pages, vec![Some(1), Some(1), Some(2), Some(2)]);
    let p = Markkit::builder()
        .build()
        .parse_document_sync(&bytes, DocumentHint::default())
        .unwrap();
    assert!(p.document.nodes.iter().all(|n| n.source().is_none()));
}

#[test]
fn equations_in_slides_become_tex() {
    let math = r#"<a:p><mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice xmlns:a14="http://schemas.microsoft.com/office/drawing/2010/main" Requires="a14"><a14:m><m:oMathPara xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><m:oMath><m:r><m:t>α+β</m:t></m:r></m:oMath></m:oMathPara></a14:m></mc:Choice><mc:Fallback><a:r><a:t>image</a:t></a:r></mc:Fallback></mc:AlternateContent></a:p>"#;
    let e = extract(&pptx(&[PSlide::new(p_shape(None, math))]));
    assert!(e.markdown.contains("$`\\alpha +\\beta`$"), "{}", e.markdown);
    assert!(!e.markdown.contains("image"), "{}", e.markdown);
}

#[test]
fn zero_width_spaces_from_powerpoint_are_dropped() {
    // PowerPoint leaves U+200B / U+FEFF at paragraph ends; they are invisible
    // and break exact matching of cells and words downstream.
    let cell = |t: &str| {
        format!(
            "<a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:rPr b=\"1\"/><a:t>{t}</a:t></a:r></a:p></a:txBody></a:tc>"
        )
    };
    let tbl = format!(
        r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="t"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm/><a:graphic><a:graphicData><a:tbl><a:tblGrid><a:gridCol/><a:gridCol/></a:tblGrid><a:tr>{}{}</a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#,
        cell("Process Step\u{200B}"),
        cell("\u{FEFF}Date\u{200B}"),
    );
    let body = p_shape(
        Some(""),
        &a_para("Closure of comment\u{200B} period \u{200B}"),
    );
    let e = extract(&pptx(&[PSlide::new(tbl + &body)]));
    assert_eq!(
        e.markdown,
        "## Slide 1\n\n| **Process Step** | **Date** |\n| --- | --- |\n\n- Closure of comment period\n"
    );
}
