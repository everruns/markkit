//! Integration tests for HTML → Markdown conversion.

#![cfg(feature = "html")]

use markkit::Markkit;

fn convert(html: &str) -> String {
    let m = Markkit::builder().build();
    m.extract_html_sync(html).unwrap()
}

fn convert_with<F>(html: &str, configure: F) -> String
where
    F: FnOnce(markkit::MarkkitBuilder) -> markkit::MarkkitBuilder,
{
    let m = configure(Markkit::builder()).build();
    m.extract_html_sync(html).unwrap()
}

// ─── Headings ────────────────────────────────────────────────────────

#[test]
fn heading_h1() {
    assert_eq!(convert("<h1>Hello World</h1>"), "# Hello World\n");
}

#[test]
fn heading_h2() {
    assert_eq!(convert("<h2>Sub Heading</h2>"), "## Sub Heading\n");
}

#[test]
fn heading_h3_through_h6() {
    assert_eq!(convert("<h3>H3</h3>"), "### H3\n");
    assert_eq!(convert("<h4>H4</h4>"), "#### H4\n");
    assert_eq!(convert("<h5>H5</h5>"), "##### H5\n");
    assert_eq!(convert("<h6>H6</h6>"), "###### H6\n");
}

#[test]
fn heading_with_inline_formatting() {
    assert_eq!(
        convert("<h1>Hello <em>World</em></h1>"),
        "# Hello *World*\n"
    );
}

#[test]
fn heading_empty_is_skipped() {
    assert_eq!(convert("<h1></h1>"), "");
}

// ─── Paragraphs ──────────────────────────────────────────────────────

#[test]
fn paragraph_simple() {
    assert_eq!(convert("<p>Hello world</p>"), "Hello world\n");
}

#[test]
fn paragraph_multiple() {
    let md = convert("<p>First</p><p>Second</p>");
    assert_eq!(md, "First\n\nSecond\n");
}

#[test]
fn paragraph_with_inline_elements() {
    let md = convert("<p>This is <strong>bold</strong> and <em>italic</em></p>");
    assert_eq!(md, "This is **bold** and *italic*\n");
}

#[test]
fn paragraph_whitespace_collapse() {
    let md = convert("<p>  hello    world  </p>");
    assert_eq!(md, "hello world\n");
}

// ─── Inline Formatting ──────────────────────────────────────────────

#[test]
fn bold_strong() {
    assert_eq!(convert("<p><strong>bold</strong></p>"), "**bold**\n");
}

#[test]
fn bold_b_tag() {
    assert_eq!(convert("<p><b>bold</b></p>"), "**bold**\n");
}

#[test]
fn italic_em() {
    assert_eq!(convert("<p><em>italic</em></p>"), "*italic*\n");
}

#[test]
fn italic_i_tag() {
    assert_eq!(convert("<p><i>italic</i></p>"), "*italic*\n");
}

#[test]
fn strikethrough_del() {
    assert_eq!(convert("<p><del>removed</del></p>"), "~~removed~~\n");
}

#[test]
fn strikethrough_s() {
    assert_eq!(convert("<p><s>removed</s></p>"), "~~removed~~\n");
}

#[test]
fn inline_code() {
    assert_eq!(convert("<p><code>let x = 1</code></p>"), "`let x = 1`\n");
}

#[test]
fn nested_inline_bold_italic() {
    assert_eq!(
        convert("<p><strong><em>bold italic</em></strong></p>"),
        "***bold italic***\n"
    );
}

// ─── Links ───────────────────────────────────────────────────────────

#[test]
fn link_basic() {
    assert_eq!(
        convert(r#"<p><a href="https://example.com">Example</a></p>"#),
        "[Example](https://example.com)\n"
    );
}

#[test]
fn link_with_title() {
    assert_eq!(
        convert(r#"<p><a href="https://example.com" title="A site">Example</a></p>"#),
        "[Example](https://example.com \"A site\")\n"
    );
}

#[test]
fn link_with_inline_formatting() {
    assert_eq!(
        convert(r#"<p><a href="/url"><strong>Bold Link</strong></a></p>"#),
        "[**Bold Link**](/url)\n"
    );
}

#[test]
fn link_preservation_disabled() {
    let md = convert_with(r#"<p><a href="https://example.com">Example</a></p>"#, |b| {
        b.preserve_links(false)
    });
    assert_eq!(md, "Example\n");
}

// ─── Images ──────────────────────────────────────────────────────────

#[test]
fn image_basic() {
    assert_eq!(
        convert(r#"<img src="photo.jpg" alt="A photo">"#),
        "![A photo](photo.jpg)\n"
    );
}

#[test]
fn image_no_alt() {
    assert_eq!(convert(r#"<img src="photo.jpg">"#), "![](photo.jpg)\n");
}

#[test]
fn image_preservation_disabled() {
    let md = convert_with(r#"<img src="photo.jpg" alt="A photo">"#, |b| {
        b.preserve_images(false)
    });
    assert_eq!(md, "");
}

// ─── Lists ───────────────────────────────────────────────────────────

#[test]
fn unordered_list() {
    let md = convert("<ul><li>One</li><li>Two</li><li>Three</li></ul>");
    assert_eq!(md, "- One\n- Two\n- Three\n");
}

#[test]
fn ordered_list() {
    let md = convert("<ol><li>First</li><li>Second</li></ol>");
    assert_eq!(md, "1. First\n2. Second\n");
}

#[test]
fn ordered_list_custom_start() {
    let md = convert(r#"<ol start="5"><li>Five</li><li>Six</li></ol>"#);
    assert_eq!(md, "5. Five\n6. Six\n");
}

#[test]
fn nested_list() {
    let md =
        convert("<ul><li>Outer<ul><li>Inner A</li><li>Inner B</li></ul></li><li>Other</li></ul>");
    assert!(md.contains("- Outer"));
    assert!(md.contains("  - Inner A"));
    assert!(md.contains("  - Inner B"));
    assert!(md.contains("- Other"));
}

#[test]
fn list_with_inline_formatting() {
    let md = convert("<ul><li><strong>Bold</strong> item</li></ul>");
    assert_eq!(md, "- **Bold** item\n");
}

// ─── Blockquotes ─────────────────────────────────────────────────────

#[test]
fn blockquote_simple() {
    let md = convert("<blockquote><p>Quoted text</p></blockquote>");
    assert_eq!(md, "> Quoted text\n");
}

#[test]
fn blockquote_nested() {
    let md = convert("<blockquote><p>Outer</p><blockquote><p>Inner</p></blockquote></blockquote>");
    assert!(md.contains("> Outer"));
    assert!(md.contains("> > Inner"));
}

// ─── Code Blocks ─────────────────────────────────────────────────────

#[test]
fn code_block_plain() {
    let md = convert("<pre><code>fn main() {}</code></pre>");
    assert_eq!(md, "```\nfn main() {}\n```\n");
}

#[test]
fn code_block_with_language() {
    let md = convert(r#"<pre><code class="language-rust">fn main() {}</code></pre>"#);
    assert_eq!(md, "```rust\nfn main() {}\n```\n");
}

#[test]
fn code_block_lang_prefix() {
    let md = convert(r#"<pre><code class="lang-python">print("hi")</code></pre>"#);
    assert_eq!(md, "```python\nprint(\"hi\")\n```\n");
}

#[test]
fn code_block_pre_without_code() {
    let md = convert("<pre>preformatted text</pre>");
    assert_eq!(md, "```\npreformatted text\n```\n");
}

// ─── Tables ──────────────────────────────────────────────────────────

#[test]
fn table_basic() {
    let html = r#"
    <table>
        <thead><tr><th>Name</th><th>Value</th></tr></thead>
        <tbody>
            <tr><td>A</td><td>1</td></tr>
            <tr><td>B</td><td>2</td></tr>
        </tbody>
    </table>"#;
    let md = convert(html);
    assert!(md.contains("| Name | Value |"));
    assert!(md.contains("| --- | --- |"));
    assert!(md.contains("| A | 1 |"));
    assert!(md.contains("| B | 2 |"));
}

#[test]
fn table_th_in_body() {
    let html = r#"
    <table>
        <tr><th>Col1</th><th>Col2</th></tr>
        <tr><td>a</td><td>b</td></tr>
    </table>"#;
    let md = convert(html);
    assert!(md.contains("| Col1 | Col2 |"));
    assert!(md.contains("| a | b |"));
}

#[test]
fn table_with_inline_formatting() {
    let html = r#"
    <table>
        <thead><tr><th>Name</th></tr></thead>
        <tbody><tr><td><strong>Bold</strong></td></tr></tbody>
    </table>"#;
    let md = convert(html);
    assert!(md.contains("| **Bold** |"));
}

// ─── Thematic Break ──────────────────────────────────────────────────

#[test]
fn horizontal_rule() {
    let md = convert("<p>Above</p><hr><p>Below</p>");
    assert!(md.contains("Above"));
    assert!(md.contains("---"));
    assert!(md.contains("Below"));
}

// ─── Line Break ──────────────────────────────────────────────────────

#[test]
fn line_break_br() {
    let md = convert("<p>Line one<br>Line two</p>");
    assert!(md.contains("Line one  \nLine two"));
}

// ─── Non-Content Elements ────────────────────────────────────────────

#[test]
fn script_stripped() {
    let md = convert("<p>Hello</p><script>alert('xss')</script><p>World</p>");
    assert!(!md.contains("alert"));
    assert!(md.contains("Hello"));
    assert!(md.contains("World"));
}

#[test]
fn style_stripped() {
    let md = convert("<style>body { color: red }</style><p>Content</p>");
    assert!(!md.contains("color"));
    assert!(md.contains("Content"));
}

#[test]
fn nav_excluded_by_default() {
    let md = convert("<nav><a href='/'>Home</a></nav><p>Content</p>");
    assert!(!md.contains("Home"));
    assert!(md.contains("Content"));
}

#[test]
fn footer_excluded_by_default() {
    let md = convert("<footer>Copyright 2024</footer><p>Content</p>");
    assert!(!md.contains("Copyright"));
    assert!(md.contains("Content"));
}

#[test]
fn form_elements_stripped() {
    let md = convert("<p>Before</p><form><input type='text'></form><p>After</p>");
    assert!(!md.contains("input"));
    assert!(md.contains("Before"));
    assert!(md.contains("After"));
}

// ─── Wrappers real pages put around their content ───────────────────

const WORDS: &str = "Real pages wrap their whole article in elements that are not \
    divs, and every word of it still has to come out as Markdown with the headings and \
    paragraphs intact, because without JavaScript this markup is all the reader gets to \
    see of the page and nothing else replaces it later on.";

#[test]
fn page_wrapped_in_form_keeps_content() {
    // ASP.NET wraps the whole body in one form; forums wrap posts in moderation forms.
    let md = convert(&format!(
        r#"<form id="aspnetForm" method="post"><h1>Title</h1><p>{WORDS}</p>
        <input type="hidden" name="__VIEWSTATE" value="SECRET"><button>Go</button></form>"#
    ));
    assert!(md.starts_with("# Title\n\nReal pages"), "{md}");
    assert!(!md.contains("SECRET") && !md.contains("Go"), "{md}");
}

#[test]
fn span_wrapping_blocks_keeps_content() {
    // HubSpot: <span class="hs_cos_wrapper"> around the whole post body.
    let md = convert(&format!(
        r#"<span class="hs_cos_wrapper"><h2>Intro</h2><p>{WORDS}</p><ul><li>One</li></ul></span>"#
    ));
    assert!(md.starts_with("## Intro\n\nReal pages"), "{md}");
    assert!(md.contains("- One"), "{md}");
    assert_eq!(convert("<p>a <span>b</span> c</p>"), "a b c\n");
}

#[test]
fn custom_elements_keep_block_structure() {
    let md = convert(&format!(
        r#"<app-root><article-body><h2>Heading</h2><p>{WORDS}</p></article-body></app-root>"#
    ));
    assert!(md.starts_with("## Heading\n\nReal pages"), "{md}");
}

#[test]
fn substantial_noscript_is_content() {
    // Discourse serves the whole server-rendered thread inside <noscript>;
    // markkit runs no JavaScript, so that is what a reader of this HTML sees.
    let md = convert(&format!(
        r#"<div id="app"></div><noscript data-path="/t/1"><h1>Thread</h1><p>{WORDS}</p></noscript>"#
    ));
    assert!(md.starts_with("# Thread\n\nReal pages"), "{md}");
}

#[test]
fn card_link_wrapping_blocks_keeps_text() {
    // Listing cards: <a> around an image box and an info box with a heading.
    let md = convert(
        r#"<ul><li><a href="/x"><div><img src="i.jpg" alt="pic"></div>
        <div class="info"><h2>Card title</h2><p>Seller</p></div></a></li></ul>"#,
    );
    assert_eq!(md, "- [![pic](i.jpg) Card title Seller](/x)\n");
    assert_eq!(
        convert(r#"<a href="/x"><div>one</div><div>two</div></a>"#),
        "[one two](/x)\n"
    );
}

#[test]
fn sibling_divs_are_separate_paragraphs() {
    assert_eq!(convert("<div>w0</div><div>w1</div>"), "w0\n\nw1\n");
    assert_eq!(convert("<div>a <span>b</span></div>c"), "a b\n\nc\n");
}

#[test]
fn noscript_repeating_the_page_is_dropped() {
    // Next.js-style fallback: the rendered article again inside <noscript>.
    let md = convert(&format!(
        r#"<article><h1>Post</h1><p>{WORDS}</p></article><noscript><div><p>{WORDS}</p></div></noscript>"#
    ));
    assert_eq!(md.matches("Real pages wrap").count(), 1, "{md}");
}

#[test]
fn small_noscript_is_dropped() {
    // Tracking pixels and "enable JavaScript" banners stay out.
    let md = convert(
        r#"<p>Body</p><noscript><img src="https://t.example/p.gif"></noscript>
        <noscript><p>Please enable JavaScript.</p></noscript>"#,
    );
    assert_eq!(md, "Body\n");
}

// ─── Include/Exclude Selectors ───────────────────────────────────────

#[test]
fn include_selector() {
    let html = r#"<div id="sidebar">Sidebar</div><article>Main content</article>"#;
    let md = convert_with(html, |b| b.include_selector("article"));
    assert!(md.contains("Main content"));
    assert!(!md.contains("Sidebar"));
}

#[test]
fn exclude_selector_applies_to_list_items_and_table_parts() {
    let html = r#"<ul><li class="ad">AD</li><li>keep</li></ul>
<table><tr><th>h1</th><th>h2</th></tr><tr class="ad"><td>AD</td><td>AD</td></tr>
<tr><td class="ad">AD</td><td>cell</td></tr></table>"#;
    let md = convert_with(html, |b| b.exclude_selector(".ad"));
    assert!(!md.contains("AD"), "{md}");
    assert!(md.contains("- keep"), "{md}");
    // Excluded cell stays as an empty cell so columns keep alignment.
    assert!(md.contains("|  | cell |"), "{md}");
}

#[test]
fn exclude_selector_custom() {
    let html = r#"<p>Keep this</p><div class="ad">Buy stuff</div><p>And this</p>"#;
    let md = convert_with(html, |b| b.exclude_selector(".ad"));
    assert!(md.contains("Keep this"));
    assert!(md.contains("And this"));
    assert!(!md.contains("Buy stuff"));
}

// ─── Full Document ───────────────────────────────────────────────────

#[test]
fn full_html_document() {
    let html = r#"<!DOCTYPE html>
<html>
<head><title>Test</title></head>
<body>
    <h1>Title</h1>
    <p>First paragraph with <strong>bold</strong> and <a href="/link">a link</a>.</p>
    <h2>Section</h2>
    <ul>
        <li>Item one</li>
        <li>Item two</li>
    </ul>
    <blockquote><p>A quote</p></blockquote>
    <pre><code class="language-rust">fn main() {}</code></pre>
</body>
</html>"#;
    let md = convert(html);
    assert!(md.contains("# Title"));
    assert!(md.contains("**bold**"));
    assert!(md.contains("[a link](/link)"));
    assert!(md.contains("## Section"));
    assert!(md.contains("- Item one"));
    assert!(md.contains("- Item two"));
    assert!(md.contains("> A quote"));
    assert!(md.contains("```rust"));
    assert!(md.contains("fn main() {}"));
}

// ─── Edge Cases ──────────────────────────────────────────────────────

#[test]
fn empty_input() {
    assert_eq!(convert(""), "");
}

#[test]
fn whitespace_only() {
    assert_eq!(convert("   \n\n   "), "");
}

#[test]
fn plain_text_no_tags() {
    let md = convert("Just plain text");
    assert!(md.contains("Just plain text"));
}

#[test]
fn deeply_nested_divs() {
    let html = "<div><div><div><div><p>Deep content</p></div></div></div></div>";
    let md = convert(html);
    assert!(md.contains("Deep content"));
}

#[test]
fn mixed_block_and_inline() {
    let html = "<h1>Title</h1><p>Text with <code>code</code> inside.</p>";
    let md = convert(html);
    assert!(md.contains("# Title"));
    assert!(md.contains("Text with `code` inside."));
}

// ─── Resource Limits ─────────────────────────────────────────────────

#[test]
fn resource_limit_enforced() {
    let m = Markkit::builder().max_input_size(10).build();
    let result = m.extract_html_sync("a]".repeat(100).as_str());
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, markkit::Error::ResourceLimit(_)));
}

// ─── IR Roundtrip ────────────────────────────────────────────────────

#[test]
fn parse_then_render() {
    let m = Markkit::builder().build();
    let doc = m.parse_html("<h1>Hello</h1><p>World</p>").unwrap();
    assert!(!doc.is_empty());

    let mut renderer = markkit::MarkdownRenderer::new();
    let md = renderer.render(&doc);
    assert!(md.contains("# Hello"));
    assert!(md.contains("World"));
}

#[test]
fn ir_serialization_roundtrip() {
    let m = Markkit::builder().build();
    let doc = m
        .parse_html("<h1>Test</h1><p><strong>Bold</strong> text</p>")
        .unwrap();
    let json = serde_json::to_string(&doc).unwrap();
    let doc2: markkit::Document = serde_json::from_str(&json).unwrap();
    assert_eq!(doc, doc2);
}

// ─── Determinism ─────────────────────────────────────────────────────

#[test]
fn deterministic_output() {
    let html = r#"
    <h1>Title</h1>
    <p>Some <strong>bold</strong> and <em>italic</em> text.</p>
    <ul><li>A</li><li>B</li></ul>
    <table><thead><tr><th>X</th></tr></thead><tbody><tr><td>1</td></tr></tbody></table>
    "#;
    let md1 = convert(html);
    let md2 = convert(html);
    assert_eq!(md1, md2, "Output must be deterministic");
}

#[test]
fn idempotent_double_extract() {
    let html = "<h1>Title</h1><p>Content</p>";
    let md1 = convert(html);
    let md2 = convert(html);
    assert_eq!(md1, md2);
}

// ─── Tables Edge Cases ──────────────────────────────────────────────

#[test]
fn table_no_thead() {
    let html = r#"
    <table>
        <tbody>
            <tr><th>Name</th><th>Value</th></tr>
            <tr><td>A</td><td>1</td></tr>
        </tbody>
    </table>"#;
    let md = convert(html);
    assert!(md.contains("| Name | Value |"));
    assert!(md.contains("| --- | --- |"));
    assert!(md.contains("| A | 1 |"));
}

#[test]
fn table_headers_only() {
    let html = r#"
    <table>
        <thead><tr><th>Col1</th><th>Col2</th></tr></thead>
    </table>"#;
    let md = convert(html);
    assert!(md.contains("| Col1 | Col2 |"));
    assert!(md.contains("| --- | --- |"));
}

#[test]
fn table_mismatched_columns() {
    let html = r#"
    <table>
        <thead><tr><th>A</th><th>B</th><th>C</th></tr></thead>
        <tbody>
            <tr><td>1</td><td>2</td></tr>
        </tbody>
    </table>"#;
    let md = convert(html);
    assert!(md.contains("| A | B | C |"));
    assert!(md.contains("| --- | --- | --- |"));
    // Row with fewer cells still renders (padded with empty cells)
    assert!(md.contains("| 1 | 2 |"));
}

#[test]
fn table_empty() {
    let html = "<table></table>";
    let md = convert(html);
    assert_eq!(md, "");
}

// ─── Lists Edge Cases ───────────────────────────────────────────────

#[test]
fn nested_list_three_levels() {
    let html = "<ul><li>L1<ul><li>L2<ul><li>L3</li></ul></li></ul></li></ul>";
    let md = convert(html);
    assert!(md.contains("- L1"));
    assert!(md.contains("  - L2"));
    assert!(md.contains("    - L3"));
}

#[test]
fn ordered_list_default_start() {
    let html = "<ol><li>Alpha</li><li>Beta</li><li>Gamma</li></ol>";
    let md = convert(html);
    assert!(md.contains("1. Alpha"));
    assert!(md.contains("2. Beta"));
    assert!(md.contains("3. Gamma"));
}

// ─── Renderer Edge Cases ────────────────────────────────────────────

#[test]
fn link_empty_url() {
    let md = convert(r#"<p><a href="">text</a></p>"#);
    // Empty destination is written as `<>` so a title cannot parse as the URL.
    assert!(md.contains("[text](<>)"), "{md}");
}

#[test]
fn image_empty_src() {
    let md = convert(r#"<img src="" alt="x">"#);
    assert!(md.contains("![x](<>)"), "{md}");
}

#[test]
fn code_block_with_backticks() {
    let html = r#"<pre><code>let x = `hello`;</code></pre>"#;
    let md = convert(html);
    assert!(md.contains("```"));
    assert!(md.contains("let x = `hello`;"));
}

// ─── Config Tests ───────────────────────────────────────────────────

#[test]
fn config_max_processing_secs() {
    let m = Markkit::builder().max_processing_secs(30).build();
    assert_eq!(
        m.config().limits.timeout,
        std::time::Duration::from_secs(30)
    );
}

#[test]
fn config_multiple_include_selectors() {
    let html = r#"<div class="a">AAA</div><div class="b">BBB</div><div class="c">CCC</div>"#;
    let md = convert_with(html, |b| b.include_selector(".a").include_selector(".b"));
    assert!(md.contains("AAA"));
    assert!(md.contains("BBB"));
    assert!(!md.contains("CCC"));
}

#[test]
fn config_include_and_exclude() {
    let html = r#"<article><p>Keep</p><div class="ad">Remove</div><p>Also keep</p></article>"#;
    let md = convert_with(html, |b| {
        b.include_selector("article").exclude_selector(".ad")
    });
    assert!(md.contains("Keep"));
    assert!(md.contains("Also keep"));
    assert!(!md.contains("Remove"));
}

// ─── Format Detection ───────────────────────────────────────────────

#[test]
fn format_content_type_with_params() {
    use markkit::format::Format;
    assert_eq!(
        Format::from_content_type("text/html; charset=utf-8; boundary=foo"),
        Format::Html
    );
}

#[test]
fn format_empty_extension() {
    use markkit::format::Format;
    assert_eq!(Format::from_extension(""), Format::Unknown);
}

#[test]
fn format_mixed_case_extension() {
    use markkit::format::Format;
    assert_eq!(Format::from_extension("HtMl"), Format::Html);
}

// ─── Extract Bytes ──────────────────────────────────────────────────

#[tokio::test]
async fn extract_bytes_html() {
    let m = Markkit::builder().build();
    let html = b"<h1>Hello</h1><p>World</p>";
    let md = m.extract_bytes(html, Some("text/html")).await.unwrap();
    assert!(md.contains("# Hello"));
    assert!(md.contains("World"));
}

#[tokio::test]
async fn extract_bytes_unknown_format() {
    let m = Markkit::builder().build();
    let data = b"some random bytes";
    let result = m
        .extract_bytes(data, Some("application/octet-stream"))
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extract_bytes_no_content_type() {
    let m = Markkit::builder().build();
    let data = b"some random bytes";
    let result = m.extract_bytes(data, None).await;
    assert!(result.is_err());
}

// ─── Parser Edge Cases ──────────────────────────────────────────────

#[test]
fn html_no_body() {
    let md = convert("<h1>Title</h1><p>Content</p>");
    assert!(md.contains("# Title"));
    assert!(md.contains("Content"));
}

#[test]
fn empty_list_items_skipped() {
    let md = convert("<ul><li></li><li>text</li></ul>");
    assert!(md.contains("- text"));
    // Empty list item should be skipped
    let dash_count = md.matches("- ").count();
    assert_eq!(dash_count, 1, "Expected only one list item, got: {}", md);
}

#[test]
fn div_with_multiple_blocks() {
    let html = "<div><p>First</p><p>Second</p></div>";
    let md = convert(html);
    assert!(md.contains("First"));
    assert!(md.contains("Second"));
}

// ─── Indented source (inter-block whitespace) ────────────────────────

#[test]
fn indented_blocks_keep_blank_line_separation() {
    let html = "<body>\n  <h1>A</h1>\n  <p>B</p>\n</body>";
    assert_eq!(convert(html), "# A\n\nB\n");
}

#[test]
fn indented_blocks_never_start_with_space() {
    let html =
        "<body>\n    <h1>Title</h1>\n    <p>One</p>\n    <h2>Sub</h2>\n    <p>Two</p>\n</body>";
    let md = convert(html);
    assert_eq!(md, "# Title\n\nOne\n\n## Sub\n\nTwo\n");
    assert!(md.lines().all(|l| !l.starts_with(' ')), "{md:?}");
}

#[test]
fn adjacent_lists_separated_by_blank_line() {
    let html = "<ul>\n  <li>a</li>\n</ul>\n<ol>\n  <li>b</li>\n</ol>";
    assert_eq!(convert(html), "- a\n\n1. b\n");
}

#[test]
fn indented_blocks_inside_transparent_containers() {
    let html = "<div>\n  <section>\n    <h2>S</h2>\n    <p>P</p>\n  </section>\n</div>";
    assert_eq!(convert(html), "## S\n\nP\n");
}

#[test]
fn indented_blockquote_with_paragraphs() {
    let html = "<blockquote>\n  <p>One</p>\n  <p>Two</p>\n</blockquote>";
    assert_eq!(convert(html), "> One\n>\n> Two\n");
}

#[test]
fn loose_text_between_blocks_becomes_paragraph() {
    let html = "<div>\n  <h1>T</h1>\n  loose <b>text</b>\n  <p>P</p>\n</div>";
    assert_eq!(convert(html), "# T\n\nloose **text**\n\nP\n");
}

#[test]
fn inline_only_document_unchanged() {
    assert_eq!(convert("Hello <b>world</b>"), "Hello **world**\n");
}

// ─── IR v2: tasks, definition lists, figures, footnotes, tables ─────

#[test]
fn task_list_github_markup() {
    let html = r#"<ul class="contains-task-list">
      <li class="task-list-item"><input type="checkbox" disabled checked> Done</li>
      <li class="task-list-item"><input type="checkbox" disabled> Todo</li>
      <li>Plain</li>
    </ul>"#;
    assert_eq!(convert(html), "- [x]\n  Done\n- [ ]\n  Todo\n- Plain\n");
}

#[test]
fn task_list_checkbox_inside_paragraph() {
    let html = r#"<ol><li><p><input type="checkbox" checked> Ship it</p></li></ol>"#;
    assert_eq!(convert(html), "1. [x]\n   Ship it\n");
}

#[test]
fn checkbox_after_text_is_not_task() {
    let html = r#"<ul><li>Agree <input type="checkbox" checked></li></ul>"#;
    assert_eq!(convert(html), "- Agree\n");
}

#[test]
fn non_checkbox_input_is_not_task() {
    let html = r#"<ul><li><input type="text"> Name</li></ul>"#;
    assert!(!convert(html).contains('['));
}

#[test]
fn definition_list() {
    let html = "<dl><dt>Rust</dt><dd>A language.</dd><dd>Also a fungus.</dd>\
                <dt>Go</dt><dd><p>Another.</p><p>Second para.</p></dd></dl>";
    assert_eq!(
        convert(html),
        "Rust\n\n- A language.\n- Also a fungus.\n\nGo\n\n- Another.\n\n  Second para.\n"
    );
}

#[test]
fn definition_list_div_wrappers_and_shared_terms() {
    let html = "<dl><div><dt>A</dt><dt>B</dt><dd>Both</dd></div></dl>";
    assert_eq!(convert(html), "A  \nB\n\n- Both\n");
}

#[test]
fn empty_definition_list_elided() {
    assert_eq!(convert("<p>x</p><dl><dt> </dt><dd></dd></dl>"), "x\n");
}

#[test]
fn figure_with_caption() {
    let html =
        r#"<figure><img src="cat.png" alt="Cat"><figcaption>A <b>cat</b>.</figcaption></figure>"#;
    assert_eq!(convert(html), "![Cat](cat.png)\n\n*A **cat**.*\n");
}

#[test]
fn figure_without_caption_is_transparent() {
    let html = r#"<figure><img src="cat.png" alt="Cat"></figure>"#;
    assert_eq!(convert(html), "![Cat](cat.png)\n");
}

#[test]
fn footnotes_github_markup() {
    let html = r##"<p>Claim<sup><a href="#user-content-fn-1" id="user-content-fnref-1" data-footnote-ref>1</a></sup>.</p>
    <section data-footnotes class="footnotes"><h2 class="sr-only">Footnotes</h2>
    <ol><li id="user-content-fn-1"><p>Source. <a href="#user-content-fnref-1" data-footnote-backref class="data-footnote-backref">↩</a></p></li></ol>
    </section>"##;
    assert_eq!(convert(html), "Claim[^1].\n\n[^1]:\n\n    Source.\n");
}

#[test]
fn footnotes_pandoc_markup() {
    let html = r##"<p>Text<a href="#fn1" class="footnote-ref" id="fnref1" role="doc-noteref"><sup>a</sup></a></p>
    <section id="footnotes" class="footnotes footnotes-end-of-document" role="doc-endnotes"><hr />
    <ol><li id="fn1"><p>First.</p><p>Second.<a href="#fnref1" class="footnote-back" role="doc-backlink">↩︎</a></p></li></ol>
    </section>"##;
    assert_eq!(
        convert(html),
        "Text[^a]\n\n[^a]:\n\n    First.\n\n    Second.\n"
    );
}

#[test]
fn footnote_label_cannot_break_out() {
    let html = r##"<p>x<a href="#n" data-footnote-ref>]](javascript:alert(1))</a></p>"##;
    let md = convert(html);
    assert!(!md.contains("]("), "{md}");
    assert!(md.starts_with("x[^"), "{md}");
}

#[test]
fn table_alignment() {
    let html = r#"<table><thead><tr><th align="left">L</th><th style="text-align: center">C</th><th align="right">R</th><th>N</th></tr></thead>
    <tbody><tr><td>1</td><td>2</td><td>3</td><td>4</td></tr></tbody></table>"#;
    assert_eq!(
        convert(html),
        "| L | C | R | N |\n| :--- | :---: | ---: | --- |\n| 1 | 2 | 3 | 4 |\n"
    );
}

#[test]
fn table_colspan_and_rowspan() {
    let html = r#"<table>
      <tr><th colspan="2">AB</th><th>C</th></tr>
      <tr><td rowspan="2">x</td><td>1</td><td>2</td></tr>
      <tr><td>3</td><td>4</td></tr>
    </table>"#;
    assert_eq!(
        convert(html),
        "| AB |  | C |\n| --- | --- | --- |\n| x | 1 | 2 |\n|  | 3 | 4 |\n"
    );
}

#[test]
fn table_row_header_cells_kept() {
    let html = "<table><tr><th>K</th><th>V</th></tr><tr><th>a</th><td>1</td></tr></table>";
    assert_eq!(convert(html), "| K | V |\n| --- | --- |\n| a | 1 |\n");
}

#[test]
fn ir_v2_json_has_version() {
    let m = Markkit::builder().build();
    let doc = m
        .parse_html("<ul><li><input type=checkbox checked>x</li></ul>")
        .unwrap();
    let json = serde_json::to_value(&doc).unwrap();
    assert_eq!(json["ir_version"], markkit::ir::IR_VERSION);
    assert_eq!(json["nodes"][0]["List"]["items"][0]["checked"], true);
}

// ─── Provenance ──────────────────────────────────────────────────────

#[test]
fn sources_are_xpaths() {
    let m = Markkit::builder().track_sources(true).build();
    let doc = m
        .parse_html(
            "<body><h1>T</h1><div><p>a</p><p>b</p></div>\
             <ul><li><p>x</p><blockquote><p>q</p></blockquote></li></ul></body>",
        )
        .unwrap();
    let paths: Vec<&str> = doc
        .nodes
        .iter()
        .map(|n| n.source().and_then(|s| s.path.as_deref()).unwrap())
        .collect();
    assert_eq!(
        paths,
        vec![
            "/html[1]/body[1]/h1[1]",
            "/html[1]/body[1]/div[1]/p[1]",
            "/html[1]/body[1]/div[1]/p[2]",
            "/html[1]/body[1]/ul[1]",
        ]
    );
    let markkit::ir::Node::List { items, .. } = &doc.nodes[3] else {
        panic!("list expected");
    };
    let quote = items[0].children[1].source().unwrap();
    assert_eq!(
        quote.path.as_deref(),
        Some("/html[1]/body[1]/ul[1]/li[1]/blockquote[1]")
    );
}

#[test]
fn sources_off_by_default_and_not_in_json() {
    let m = Markkit::builder().build();
    let doc = m.parse_html("<p>a</p>").unwrap();
    assert!(doc.nodes[0].source().is_none());
    assert!(!serde_json::to_string(&doc).unwrap().contains("source"));
}

#[test]
fn sources_do_not_change_markdown() {
    let html = "<h1>A</h1><p>b <b>c</b></p><table><tr><th>x</th></tr><tr><td>1</td></tr></table>";
    let a = convert(html);
    let b = convert_with(html, |b| b.track_sources(true));
    assert_eq!(a, b);
}

// ─── Math ────────────────────────────────────────────────────────────

#[test]
fn mathml_with_tex_annotation() {
    let html = r#"<p>Area <math><semantics><mi>π</mi><annotation encoding="application/x-tex">\pi r^2</annotation></semantics></math> here.</p>"#;
    assert_eq!(convert(html), "Area $`\\pi r^2`$ here.\n");
}

#[test]
fn katex_inline_and_display() {
    let html = r#"<p>Inline <span class="katex"><span class="katex-mathml"><math><semantics><mrow><mi>x</mi></mrow><annotation encoding="application/x-tex">x^2</annotation></semantics></math></span><span class="katex-html" aria-hidden="true"><span>x2</span></span></span>.</p>
    <div class="katex-display"><span class="katex"><span class="katex-mathml"><math display="block"><semantics><annotation encoding="application/x-tex">E = mc^2</annotation></semantics></math></span><span class="katex-html">E=mc2</span></span></div>"#;
    assert_eq!(convert(html), "Inline $`x^2`$.\n\n```math\nE = mc^2\n```\n");
}

#[test]
fn mathjax_container() {
    let html = r#"<mjx-container class="MathJax" display="true"><mjx-math>visual</mjx-math><mjx-assistive-mml><math display="block"><annotation encoding="application/x-tex">\int f</annotation></math></mjx-assistive-mml></mjx-container>"#;
    assert_eq!(convert(html), "```math\n\\int f\n```\n");
}

#[test]
fn mathml_without_tex_keeps_text() {
    let html = "<p>See <math><mi>a</mi><mo>+</mo><mi>b</mi></math>.</p>";
    assert_eq!(convert(html), "See a+b.\n");
}

#[test]
fn math_dollars_cannot_break_out() {
    let html =
        r#"<p><math><annotation encoding="application/x-tex">a$ **b** $c</annotation></math></p>"#;
    assert_eq!(convert(html), "$`a$ **b** $c`$\n");
}

// ─── Transforms ──────────────────────────────────────────────────────

#[test]
fn transforms_run_in_order_for_extract_and_parse() {
    use markkit::transform::{self, NormalizeHeadings};
    let m = Markkit::builder()
        .transform(NormalizeHeadings)
        .transform(transform::from_fn("uppercase", |doc| {
            doc.visit_mut(&mut |n| {
                if let markkit::ir::Node::Text(t) = n {
                    *t = t.to_uppercase();
                }
            });
            Ok(())
        }))
        .build();
    assert_eq!(
        m.extract_html_sync("<h3>a</h3><h4>b</h4>").unwrap(),
        "# A\n\n## B\n"
    );
    let doc = m.parse_html("<h2>x</h2>").unwrap();
    assert!(matches!(
        &doc.nodes[0],
        markkit::ir::Node::Heading { level: 1, .. }
    ));
    assert_eq!(
        format!("{:?}", m.config().transforms),
        r#"["normalize-headings", "uppercase"]"#
    );
}

#[test]
fn transform_error_aborts_extraction() {
    let m = Markkit::builder()
        .transform(markkit::transform::from_fn("fail", |_| {
            Err(markkit::Error::Transform("boom".into()))
        }))
        .build();
    let err = m.extract_html_sync("<p>a</p>").unwrap_err();
    assert!(
        matches!(err, markkit::Error::Transform(ref m) if m == "boom"),
        "{err}"
    );
}

#[test]
fn drop_images_transform() {
    let m = Markkit::builder()
        .transform(markkit::transform::DropImages)
        .build();
    assert_eq!(
        m.extract_html_sync(r#"<p><img src="a.png"></p><p>t <img src="b.png"></p>"#)
            .unwrap(),
        "t\n"
    );
}

#[test]
fn transforms_apply_to_extract_document_html() {
    let m = Markkit::builder()
        .transform(markkit::transform::NormalizeHeadings)
        .build();
    let e = m
        .extract_document_sync(
            b"<h2>x</h2>",
            markkit::DocumentHint::content_type("text/html"),
        )
        .unwrap();
    assert_eq!(e.markdown, "# x\n");
}

// ─── Element rules ───────────────────────────────────────────────────

#[test]
fn element_rules_map_selectors() {
    use markkit::rules::ElementAction as A;
    let html = r#"<div class="note"><p>Read this.</p></div>
        <div class="ad">Buy now</div>
        <span class="kbd">Ctrl</span>
        <div class="title">Big title</div>
        <div class="shell">ls -la
pwd</div>
        <section class="wrap"><p>Inner</p></section>
        <p>Press <span class="key">Enter</span>, <span class="hl">wow</span>.</p>"#;
    let md = convert_with(html, |b| {
        b.html_rule(
            ".note",
            A::BlockQuote {
                title: Some("Note".into()),
            },
        )
        .html_rule(".ad", A::Skip)
        .html_rule(".title", A::Heading { level: 2 })
        .html_rule(
            ".shell",
            A::CodeBlock {
                language: Some("sh".into()),
            },
        )
        .html_rule(".wrap", A::Unwrap)
        .html_rule(".key", A::InlineCode)
        .html_rule(".hl", A::Bold)
    });
    assert_eq!(
        md,
        "> **Note**\n>\n> Read this.\n\nCtrl\n\n## Big title\n\n```sh\nls -la\npwd\n```\n\nInner\n\nPress `Enter`, **wow**.\n"
    );
}

#[test]
fn first_matching_rule_wins_and_overrides_builtin() {
    use markkit::rules::ElementAction as A;
    let md = convert_with("<h1>Title</h1><p>x</p>", |b| {
        b.html_rule("h1", A::Paragraph).html_rule("h1", A::Skip)
    });
    assert_eq!(md, "Title\n\nx\n");
}

#[test]
fn invalid_rule_selector_is_an_error() {
    let m = Markkit::builder()
        .html_rule("p[", markkit::rules::ElementAction::Skip)
        .build();
    let err = m.extract_html_sync("<p>x</p>").unwrap_err();
    assert!(matches!(err, markkit::Error::HtmlParse(_)), "{err}");
}

#[test]
fn rules_load_from_json() {
    let rules: Vec<markkit::rules::HtmlRule> = serde_json::from_str(
        r#"[{"selector": ".warn", "action": "block_quote", "title": "Warning"}]"#,
    )
    .unwrap();
    let mut b = Markkit::builder();
    b.html_rules = rules;
    let md = b
        .build()
        .extract_html_sync(r#"<div class="warn">Hot</div>"#)
        .unwrap();
    assert_eq!(md, "> **Warning**\n>\n> Hot\n");
}

#[test]
fn main_content_drops_sibling_section_default_keeps_it() {
    let page = format!(
        "<body><nav><a href=\"/n\">menu</a></nav><article><h1>T</h1>{}<p><a href=\"/a\">rel</a></p></article><section>side</section></body>",
        "<p>Long article text, with commas, and more words here.</p>".repeat(8)
    );
    let main = Markkit::builder()
        .main_content(true)
        .build()
        .extract_html_sync(&page)
        .unwrap();
    assert!(!main.contains("side"), "{main}");
    let full = Markkit::builder().build().extract_html_sync(&page).unwrap();
    assert!(full.contains("side"), "{full}");
}
