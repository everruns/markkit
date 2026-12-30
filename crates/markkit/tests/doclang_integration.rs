//! DocLang (`.dclg`) → Markdown integration and security tests.

#![cfg(feature = "doclang")]

use markkit::ir::Node;
use markkit::{DocumentHint, Error, Markkit, MarkkitBuilder, WarningCode, format::Format};

const NS: &str = r#"xmlns="https://www.doclang.ai/ns/v0" version="0.12""#;

fn doc(body: &str) -> String {
    format!(r#"<?xml version="1.0" encoding="UTF-8"?><doclang {NS}>{body}</doclang>"#)
}

fn try_with(b: MarkkitBuilder, xml: &str) -> markkit::Result<markkit::Extraction> {
    b.build()
        .extract_document_sync(xml.as_bytes(), DocumentHint::file_name("doc.dclg"))
}

fn extract(xml: &str) -> markkit::Extraction {
    try_with(Markkit::builder(), xml).unwrap()
}

fn md(body: &str) -> String {
    extract(&doc(body)).markdown
}

#[test]
fn headings_text_and_whitespace_rules() {
    // Spec example "Content encoding and whitespace handling".
    let e = extract(&doc(r#"
        <heading>Research Paper Title</heading>
        <heading level="2">Abstract</heading>
        <text>
          Water (H<subscript>2</subscript>O) is <bold>clear </bold>
          <italic> and odorless</italic>.
          This keeps <content>two  spaces</content> as written.
        </text>"#));
    assert_eq!(e.format, Format::Doclang);
    assert_eq!(e.title.as_deref(), Some("Research Paper Title"));
    assert_eq!(
        e.markdown,
        "# Research Paper Title\n\n## Abstract\n\n\
         Water (H2O) is **clear** *and odorless*. This keeps two  spaces as written.\n"
    );
    assert_eq!(e.stats.paragraphs, Some(3));
}

#[test]
fn inline_links_code_math_and_redaction() {
    let body = r#"<text>Visit <text><href uri="https://example.com"/>our site</text>, run
        <code>python --version</code>, see <formula>E = mc^2</formula>, signed by <redaction/>.</text>"#;
    let out = md(body);
    assert!(
        out.contains("Visit [our site](https://example.com), run `python --version`"),
        "{out}"
    );
    assert!(out.contains("E = mc^2"), "{out}");
    assert!(out.contains("signed by (redacted)."), "{out}");
    // Links are dropped without preserve_links; the text stays.
    let plain = try_with(Markkit::builder().preserve_links(false), &doc(body)).unwrap();
    assert!(
        plain.markdown.contains("Visit our site, run"),
        "{}",
        plain.markdown
    );
}

#[test]
fn lists_ordered_nested_and_tasks() {
    let out = md(r#"
        <list class="ordered">
          <ldiv><marker>3.</marker></ldiv><text>Install</text>
          <ldiv/>Run <bold>tests</bold>
          <list><ldiv/>nested a<ldiv/>nested b</list>
        </list>
        <list>
          <ldiv><marker><checkbox class="selected"/></marker></ldiv><text>Done</text>
          <ldiv><marker><checkbox class="unselected"/></marker></ldiv><text>Pending</text>
        </list>"#);
    assert!(
        out.contains("3. Install\n4. Run **tests**\n   - nested a\n   - nested b\n"),
        "{out}"
    );
    assert!(out.contains("- [x]\n  Done\n- [ ]\n  Pending\n"), "{out}");
}

#[test]
fn tables_otsl_spans_headers_and_captions() {
    let e = extract(&doc(r#"
        <table>
          <caption>Table 1: Results</caption>
          <ched/>Method<ched/>Accuracy<lcel/><nl/>
          <fcel/>Baseline<fcel/>0.8<fcel/>0.1<nl/>
          <fcel/>Proposed<ucel/><fcel/>0.2<nl/>
        </table>"#));
    let out = &e.markdown;
    assert!(out.contains("| Method | Accuracy |"), "{out}");
    assert!(out.contains("| Baseline | 0.8 | 0.1 |"), "{out}");
    assert!(out.contains("*Table 1: Results*"), "{out}");
    assert_eq!(e.stats.tables, Some(1));
    let parsed = Markkit::builder()
        .build()
        .parse_document_sync(
            doc(r#"<table><ched/>A<lcel/><nl/><fcel/>x<fcel/>y<nl/><fcel/>z<ucel/><nl/></table>"#)
                .as_bytes(),
            DocumentHint::file_name("t.dclg"),
        )
        .unwrap();
    let Node::Table { headers, rows, .. } = &parsed.document.nodes[0] else {
        panic!("{:?}", parsed.document.nodes)
    };
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0].colspan, 2);
    assert_eq!(rows[0].len(), 2);
    assert_eq!(rows[0][1].rowspan, 2);
    assert_eq!(rows[0][0].rowspan, 1);
    assert_eq!(rows[1].len(), 1);
}

#[test]
fn code_formula_and_pictures() {
    let out = md(r#"
        <code><label value="Python"/><caption>Listing 1</caption><content>def add(a, b):
    return a + b</content></code>
        <formula>\int_0^1 x\,dx</formula>
        <picture class="chart"><caption>FIG. 2</caption><description>A diagram</description>
          <src uri="fig2.png"/><tabular><ched/>A<ched/>B<nl/><fcel/>1<fcel/>2<nl/></tabular></picture>"#);
    assert!(
        out.contains("```python\ndef add(a, b):\n    return a + b\n```\n\n*Listing 1*"),
        "{out}"
    );
    assert!(out.contains("```math\n\\int_0^1 x\\,dx\n```"), "{out}");
    assert!(out.contains("![A diagram](fig2.png)"), "{out}");
    assert!(out.contains("| A | B |\n| --- | --- |\n| 1 | 2 |"), "{out}");
    assert!(out.contains("*FIG. 2*"), "{out}");
}

#[test]
fn fields_tracks_and_unknown_elements() {
    let out = md(r#"
        <field_region><field_heading level="3">Applicant</field_heading>
          <field_item><key>Name:</key><value>John Smith</value></field_item>
          <field_item><key>Date:</key><value class="fillable"/><hint>YYYY-MM-DD</hint></field_item>
        </field_region>
        <track><bdiv/><minutes value="0"/><seconds value="0"/><minutes value="0"/><seconds value="1"/>
          <msecs value="262"/><voice>Narrator</voice>Hello there.
          <bdiv/><voice>A</voice>Hi<voice>B</voice>Hey</track>
        <future_element>still read</future_element>"#);
    assert!(
        out.contains("### Applicant\n\n**Name:** John Smith\n\n**Date:** (YYYY-MM-DD)"),
        "{out}"
    );
    assert!(out.contains("00:01.262"), "{out}");
    assert!(out.contains("**Narrator**: Hello there."), "{out}");
    assert!(out.contains("**A**: Hi\n\n**B**: Hey"), "{out}");
    assert!(out.ends_with("still read\n"), "{out}");
}

#[test]
fn furniture_head_and_custom_metadata_skipped() {
    let out = md(r#"
        <head><meta><title>META</title></meta></head>
        <page_header>Running header</page_header>
        <text><layer value="background"/>WATERMARK</text>
        <text>Body</text>
        <picture><custom xmlns:acme="https://x"><acme:smiles>C1=CC</acme:smiles></custom></picture>
        <text><summary>SUMMARY</summary><description>DESC</description>Visible</text>
        <page_footer>Page 1</page_footer>"#);
    assert_eq!(out, "Body\n\nVisible\n");
}

#[test]
fn threads_merge_across_page_breaks_and_provenance() {
    let xml = doc(r#"
        <text><thread thread_id="1"/>This paragraph spans</text>
        <page_footer>1</page_footer><page_break/>
        <text><thread thread_id="1"/>two pages.</text>
        <table><thread thread_id="t"/><ched/>H<nl/><fcel/>a<nl/></table>
        <page_break/>
        <table><thread thread_id="t"/><ched/>H<nl/><fcel/>b<nl/></table>"#);
    let e = extract(&xml);
    assert!(
        e.markdown.starts_with("This paragraph spans two pages.\n"),
        "{}",
        e.markdown
    );
    assert!(
        e.markdown.contains("| H |\n| --- |\n| a |\n| b |"),
        "{}",
        e.markdown
    );
    assert_eq!(e.stats.pages, Some(3));
    let parsed = Markkit::builder()
        .track_sources(true)
        .build()
        .parse_document_sync(xml.as_bytes(), DocumentHint::file_name("d.dclg"))
        .unwrap();
    let pages: Vec<_> = parsed
        .document
        .nodes
        .iter()
        .map(|n| n.source().and_then(|s| s.page))
        .collect();
    assert_eq!(pages, [Some(1), Some(2)]);
}

#[test]
fn detection_by_extension_content_type_and_sniff() {
    assert_eq!(Format::from_extension("DCLG"), Format::Doclang);
    assert_eq!(Format::from_file_name("a/b.dclg.xml"), Format::Doclang);
    assert_eq!(
        Format::from_content_type("application/vnd.doclang.document+xml"),
        Format::Doclang
    );
    let xml = doc("<text>x</text>");
    assert_eq!(Format::sniff(xml.as_bytes()), Format::Doclang);
    assert_eq!(
        Format::sniff(b"\xEF\xBB\xBF <!-- c --><doclang><text>x</text></doclang>"),
        Format::Doclang
    );
    assert_eq!(Format::sniff(b"<doclanguage/>"), Format::Unknown);
    let e = Markkit::builder()
        .build()
        .extract_document_sync(xml.as_bytes(), DocumentHint::default())
        .unwrap();
    assert_eq!(e.markdown, "x\n");
}

#[test]
fn newer_major_version_warns() {
    let e = extract(r#"<doclang version="1.0"><text>x</text></doclang>"#);
    assert_eq!(e.markdown, "x\n");
    assert!(e.warnings.iter().any(|w| w.code == WarningCode::Other));
    assert!(extract(&doc("<text>x</text>")).warnings.is_empty());
}

#[test]
fn negative_wrong_root_and_malformed() {
    for bad in [
        "<html><p>x</p></html>",
        "",
        "not xml",
        "<doclang><text>x</t></doclang",
    ] {
        match try_with(Markkit::builder(), bad) {
            Err(Error::DoclangExtract(_)) => {}
            other => panic!("{bad:?}: {other:?}"),
        }
    }
}

#[test]
fn security_entities_and_dtd_not_expanded() {
    let xml = r#"<?xml version="1.0"?><!DOCTYPE d [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;"><!ENTITY xxe SYSTEM "file:///etc/passwd">]><doclang><text>x&b;&xxe;y &amp; &#65;</text></doclang>"#;
    let out = extract(xml).markdown;
    assert_eq!(out, "xy & A\n");
}

#[test]
fn security_deep_nesting_is_limited() {
    let depth = 10_000;
    let xml = format!(
        "<doclang>{}x{}</doclang>",
        "<group>".repeat(depth),
        "</group>".repeat(depth)
    );
    match try_with(Markkit::builder(), &xml) {
        Err(Error::ResourceLimit(_)) => {}
        other => panic!("{other:?}"),
    }
    // Inline nesting too.
    let xml = format!(
        "<doclang><text>{}x{}</text></doclang>",
        "<bold>".repeat(depth),
        "</bold>".repeat(depth)
    );
    assert!(matches!(
        try_with(Markkit::builder(), &xml),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn security_node_budget_and_table_caps() {
    let cells = "<fcel/>x".repeat(50);
    let rows = format!("{cells}<nl/>").repeat(50);
    let xml = doc(&format!("<table>{rows}</table>"));
    let e = try_with(Markkit::builder().max_sheet_rows(5).max_sheet_cols(3), &xml).unwrap();
    assert!(
        e.warnings
            .iter()
            .any(|w| w.code == WarningCode::TruncatedTable)
    );
    let body_rows = e.markdown.lines().filter(|l| l.starts_with('|')).count();
    assert!(body_rows <= 8, "{}", e.markdown);
    assert!(
        e.markdown.lines().all(|l| l.matches('|').count() <= 4),
        "{}",
        e.markdown
    );
    assert!(matches!(
        try_with(Markkit::builder().max_nodes(100), &xml),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn security_spans_never_allocate_dense_grid() {
    // Thousands of continuation tokens: spans grow, no quadratic grid.
    let xml = doc(&format!(
        "<table><fcel/>a{}<nl/>{}</table>",
        "<lcel/>".repeat(200),
        format!("<ucel/>{}<nl/>", "<xcel/>".repeat(200)).repeat(200)
    ));
    let e = extract(&xml);
    assert!(e.markdown.contains('a'), "{}", e.markdown);
}

#[test]
fn security_unsafe_urls_and_markup_neutralized() {
    let out = md(r#"
        <text><text><href uri="javascript:alert(1)"/>click</text></text>
        <picture><src uri="data:text/html,&lt;script&gt;"/></picture>
        <picture><src uri="file:///etc/passwd"/></picture>
        <text>&lt;script&gt;alert(1)&lt;/script&gt; <![CDATA[<img src=x onerror=alert(1)>]]></text>
        <text>&#x1b;[31mred&#x7;</text>"#);
    assert!(!out.contains("javascript:"), "{out}");
    assert!(!out.contains("file:"), "{out}");
    assert!(!out.contains("data:text/html"), "{out}");
    // Markup in text is escaped, never live HTML.
    assert!(out.contains("\\<script>"), "{out}");
    assert!(out.contains("\\<img"), "{out}");
    assert!(
        !out.chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t'),
        "{out:?}"
    );
}
