//! Output-safety tests (threat model T1): the Markdown markkit emits must not
//! smuggle raw HTML, script-scheme links, spoofed structure or fence breakouts
//! when a downstream consumer renders it.
//!
//! Each case is checked two ways: string assertions on the output, and an
//! oracle that parses the output with pulldown-cmark (GFM extensions on) and
//! inspects the resulting events.

use markkit::MarkdownRenderer;
use markkit::ir::{DefinitionItem, Document, ListItem, Node, TableCell};
use proptest::prelude::*;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

fn render(nodes: Vec<Node>) -> String {
    MarkdownRenderer::new().render(&Document::new(nodes))
}

fn text(s: &str) -> Node {
    Node::Text(s.to_string())
}

fn para(children: Vec<Node>) -> Node {
    Node::paragraph(children)
}

fn events(md: &str) -> Vec<Event<'_>> {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    Parser::new_ext(md, opts).collect()
}

/// Oracle: no raw HTML and every link/image destination uses a safe scheme.
/// A lone CR is a line ending in CommonMark, but pulldown-cmark ignores it
/// inside code blocks, so output with a CR is also checked with LF.
fn assert_safe(md: &str) {
    assert_safe_events(md);
    if md.contains('\r') {
        assert_safe_events(&md.replace('\r', "\n"));
    }
}

fn assert_safe_events(md: &str) {
    for ev in events(md) {
        match ev {
            Event::Html(h) | Event::InlineHtml(h) => panic!("raw HTML {h:?} in {md:?}"),
            Event::Start(Tag::Link { dest_url, .. }) => assert_safe_url(&dest_url, false, md),
            Event::Start(Tag::Image { dest_url, .. }) => assert_safe_url(&dest_url, true, md),
            _ => {}
        }
    }
}

fn assert_safe_url(url: &str, image: bool, md: &str) {
    let probe: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !c.is_ascii_control())
        .collect::<String>()
        .to_ascii_lowercase();
    let Some(i) = probe.find([':', '/', '?', '#']) else {
        return;
    };
    let scheme = &probe[..i];
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if probe.as_bytes()[i] != b':' || !valid {
        return;
    }
    let allowed = if image {
        matches!(scheme, "http" | "https") || probe.starts_with("data:image/")
    } else {
        matches!(scheme, "http" | "https" | "mailto" | "tel" | "ftp")
    };
    assert!(
        allowed && !probe.starts_with("data:image/svg"),
        "unsafe url {url:?} in {md:?}"
    );
}

/// Concatenated text events of the rendered Markdown, as a reader would see it.
fn visible_text(md: &str) -> String {
    let mut out = String::new();
    for ev in events(md) {
        match ev {
            Event::Text(t) | Event::Code(t) => out.push_str(&t),
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            _ => {}
        }
    }
    out
}

fn block_tags(md: &str) -> Vec<String> {
    events(md)
        .into_iter()
        .filter_map(|ev| match ev {
            Event::Start(t) => match t {
                Tag::Paragraph
                | Tag::Heading { .. }
                | Tag::BlockQuote(_)
                | Tag::CodeBlock(_)
                | Tag::List(_)
                | Tag::Item
                | Tag::Table(_) => Some(format!("{t:?}")),
                _ => None,
            },
            Event::Rule => Some("Rule".into()),
            _ => None,
        })
        .collect()
}

// ─── Text escaping ───────────────────────────────────────────────────

#[test]
fn footnote_body_cannot_become_reference_link_destination() {
    for body in ["javascript:alert(1)", "vbscript:run", "file:///etc/passwd"] {
        let md = render(vec![
            Node::paragraph(vec![Node::FootnoteReference {
                label: "note".into(),
            }]),
            Node::FootnoteDefinition {
                label: "note".into(),
                children: vec![para(vec![text(body)])],
                source: None,
            },
        ]);
        assert_safe(&md);
        assert!(
            events(&md)
                .iter()
                .all(|event| !matches!(event, Event::Start(Tag::Link { .. })))
        );
        let footnotes = Options::ENABLE_FOOTNOTES;
        let enabled: Vec<_> = Parser::new_ext(&md, footnotes).collect();
        assert!(
            enabled
                .iter()
                .any(|event| matches!(event, Event::Start(Tag::FootnoteDefinition(_))))
        );
        assert!(
            enabled
                .iter()
                .any(|event| matches!(event, Event::Text(value) if value.contains(body)))
        );
    }
}

#[test]
fn text_with_markdown_syntax_stays_text() {
    let s = "# not heading *x* _y_ `z` ~~w~~ [t](u) ![i](j) <b>";
    let md = render(vec![para(vec![text(s)])]);
    assert_safe(&md);
    assert_eq!(block_tags(&md), vec!["Paragraph"], "{md}");
    assert_eq!(visible_text(&md), s, "{md}");
}

#[test]
fn raw_html_in_text_is_not_emitted() {
    let md = render(vec![para(vec![text("<img src=x onerror=alert(1)>")])]);
    assert!(md.contains("\\<img"), "{md}");
    assert_safe(&md);
    assert_eq!(visible_text(&md), "<img src=x onerror=alert(1)>");
}

#[test]
fn html_entity_text_does_not_decode_to_markup() {
    let md = render(vec![para(vec![text("&lt;script&gt; &amp; &#60;")])]);
    assert_eq!(visible_text(&md), "&lt;script&gt; &amp; &#60;", "{md}");
}

#[test]
fn line_start_block_markers_are_escaped() {
    for s in [
        "# h",
        "> q",
        "- li",
        "+ li",
        "1. li",
        "12) li",
        "=== ",
        "---",
        "| a | b |",
        "```js",
        "~~~",
    ] {
        let md = render(vec![para(vec![text(s)])]);
        assert_eq!(block_tags(&md), vec!["Paragraph"], "{s:?} -> {md:?}");
        assert_eq!(visible_text(&md), s.trim_end(), "{s:?} -> {md:?}");
    }
}

#[test]
fn line_start_marker_lookalikes_render_verbatim() {
    // Not block markers: no whitespace after `#`, `+`, or the ordered `.`/`)`.
    for s in [
        "4.6 out of 5 stars",
        "3.14 is pi",
        "1)x",
        "#hashtag",
        "##tag",
        "+1 for this",
        "2024.10.27 release",
    ] {
        let md = render(vec![para(vec![text(s)])]);
        assert_eq!(md, format!("{s}\n"), "{s:?} over-escaped");
        assert_eq!(block_tags(&md), vec!["Paragraph"], "{s:?} -> {md:?}");
    }
}

#[test]
fn line_start_marker_at_run_end_stays_escaped() {
    // The next inline node may start with whitespace and complete the marker.
    for (a, b) in [
        ("1.", " x"),
        ("#", " h"),
        ("##", " h"),
        ("+", " li"),
        ("7)", "\tx"),
    ] {
        let md = render(vec![para(vec![text(a), text(b)])]);
        assert_eq!(block_tags(&md), vec!["Paragraph"], "{a:?}+{b:?} -> {md:?}");
        let md = render(vec![para(vec![text(a)])]);
        assert_eq!(block_tags(&md), vec!["Paragraph"], "{a:?} -> {md:?}");
        assert_eq!(visible_text(&md), a, "{a:?} -> {md:?}");
    }
}

#[test]
fn line_start_after_hard_break_is_escaped() {
    let md = render(vec![para(vec![
        text("a"),
        Node::LineBreak,
        text("# b"),
        Node::LineBreak,
        text("==="),
    ])]);
    assert_eq!(block_tags(&md), vec!["Paragraph"], "{md}");
    assert_eq!(visible_text(&md), "a\n# b\n===", "{md}");
}

#[test]
fn list_item_text_cannot_become_task_or_heading() {
    let md = render(vec![Node::List {
        source: None,
        ordered: false,
        start: None,
        items: vec![
            ListItem::new(vec![text("[ ] not a task")]),
            ListItem::new(vec![text("# no")]),
        ],
    }]);
    assert!(
        !events(&md)
            .iter()
            .any(|e| matches!(e, Event::TaskListMarker(_))),
        "{md}"
    );
    assert!(
        !block_tags(&md).iter().any(|t| t.starts_with("Heading")),
        "{md}"
    );
}

#[test]
fn newline_in_text_cannot_start_a_block() {
    let md = render(vec![para(vec![text("a\n# b\n<script>")])]);
    assert_eq!(block_tags(&md), vec!["Paragraph"], "{md}");
    assert_safe(&md);
}

#[test]
fn text_bang_before_link_does_not_make_image() {
    let md = render(vec![para(vec![
        text("Wow!"),
        Node::Link {
            url: "https://e.com/x.png".into(),
            title: None,
            children: vec![text("x")],
        },
    ])]);
    assert!(
        !events(&md)
            .iter()
            .any(|e| matches!(e, Event::Start(Tag::Image { .. }))),
        "{md}"
    );
}

#[test]
fn trailing_backslash_does_not_escape_next_node() {
    let md = render(vec![para(vec![
        text("dir\\"),
        Node::Bold {
            children: vec![text("b")],
        },
    ])]);
    assert!(
        events(&md)
            .iter()
            .any(|e| matches!(e, Event::Start(Tag::Strong))),
        "{md}"
    );
    assert_eq!(visible_text(&md), "dir\\b");
}

#[test]
fn snake_case_and_paths_stay_readable() {
    let md = render(vec![para(vec![text("call my_func_name in C:\\dir\\file")])]);
    assert_eq!(md, "call my_func_name in C:\\dir\\file\n");
}

// ─── Links and images ────────────────────────────────────────────────

fn link(url: &str) -> Node {
    Node::Link {
        url: url.into(),
        title: None,
        children: vec![text("click")],
    }
}

#[test]
fn script_scheme_links_are_dropped_text_kept() {
    for url in [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        " javascript:alert(1)",
        "java\tscript:alert(1)",
        "java\nscript:alert(1)",
        "\u{1}javascript:alert(1)",
        "vbscript:msgbox(1)",
        "data:text/html,<script>alert(1)</script>",
        "file:///etc/passwd",
    ] {
        let md = render(vec![para(vec![link(url)])]);
        assert_safe(&md);
        assert!(md.contains("click"), "{url:?} -> {md:?}");
        assert!(
            !md.to_ascii_lowercase().contains("script:"),
            "{url:?} -> {md:?}"
        );
    }
}

#[test]
fn long_scheme_is_not_treated_as_relative() {
    // Found by fuzzing: scheme detection used to stop after 64 characters.
    let url = format!("{}javascript:alert(1)", "a".repeat(80));
    let md = render(vec![para(vec![link(&url)])]);
    assert_safe(&md);
    assert_eq!(md, "click\n");
}

#[test]
fn entity_encoded_scheme_does_not_decode_into_link() {
    let md = render(vec![para(vec![link("javascript&colon;alert(1)")])]);
    assert_safe(&md);
}

#[test]
fn safe_links_are_kept() {
    for url in [
        "https://e.com/a?b=1&c=2#f",
        "http://e.com",
        "mailto:a@e.com",
        "/rel/path",
        "../x",
        "#anchor",
        "page.html",
    ] {
        let md = render(vec![para(vec![link(url)])]);
        let dest = events(&md).into_iter().find_map(|e| match e {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.to_string()),
            _ => None,
        });
        assert_eq!(dest.as_deref(), Some(url), "{md}");
    }
}

#[test]
fn url_with_parens_spaces_and_brackets_stays_one_link() {
    let md = render(vec![para(vec![link("http://e.com/a)b (c)<d>\\e")])]);
    let dests: Vec<String> = events(&md)
        .into_iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        dests,
        vec!["http://e.com/a%29b%20%28c%29%3Cd%3E%5Ce"],
        "{md}"
    );
    assert_eq!(visible_text(&md), "click");
}

#[test]
fn link_text_with_bracket_does_not_break_link() {
    let md = render(vec![para(vec![Node::Link {
        url: "https://e.com".into(),
        title: Some("say \"hi\"".into()),
        children: vec![text("a]b")],
    }])]);
    let titles: Vec<String> = events(&md)
        .into_iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link { title, .. }) => Some(title.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(titles, vec!["say \"hi\""], "{md}");
    assert_eq!(visible_text(&md), "a]b");
}

#[test]
fn unsafe_image_becomes_alt_text() {
    let md = render(vec![para(vec![Node::Image {
        src: "javascript:alert(1)".into(),
        alt: "pic".into(),
    }])]);
    assert_safe(&md);
    assert_eq!(visible_text(&md), "pic");
    let md = render(vec![para(vec![Node::Image {
        src: "data:image/svg+xml,<svg onload=alert(1)>".into(),
        alt: "svg".into(),
    }])]);
    assert_safe(&md);
    assert!(!md.contains("onload"), "{md}");
}

#[test]
fn raster_data_and_http_images_are_kept() {
    for src in ["https://e.com/a.png", "data:image/png;base64,iVBORw0KGgo="] {
        let md = render(vec![para(vec![Node::Image {
            src: src.into(),
            alt: "a]b".into(),
        }])]);
        let got = events(&md).into_iter().find_map(|e| match e {
            Event::Start(Tag::Image { dest_url, .. }) => Some(dest_url.to_string()),
            _ => None,
        });
        assert_eq!(got.as_deref(), Some(src), "{md}");
        assert_eq!(visible_text(&md), "a]b");
    }
}

// ─── Code ────────────────────────────────────────────────────────────

#[test]
fn code_block_cannot_close_its_fence_early() {
    let code = "before\n```\n# escaped\n<script>x</script>\n````\nafter";
    let md = render(vec![
        Node::CodeBlock {
            source: None,
            language: Some("js".into()),
            code: code.into(),
        },
        para(vec![text("tail")]),
    ]);
    assert_eq!(
        block_tags(&md),
        vec!["CodeBlock(Fenced(Borrowed(\"js\")))", "Paragraph"],
        "{md}"
    );
    assert_safe(&md);
    let body: String = events(&md)
        .into_iter()
        .skip_while(|e| !matches!(e, Event::Start(Tag::CodeBlock(_))))
        .take_while(|e| !matches!(e, Event::End(TagEnd::CodeBlock)))
        .filter_map(|e| match e {
            Event::Text(t) => Some(t.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(body, format!("{code}\n"));
}

#[test]
fn code_block_language_cannot_inject() {
    let md = render(vec![Node::CodeBlock {
        source: None,
        language: Some("js```\n# x".into()),
        code: "a".into(),
    }]);
    assert_eq!(block_tags(&md).len(), 1, "{md}");
}

#[test]
fn inline_code_with_backticks_round_trips() {
    for code in ["a`b", "``x``", "`", "a ``` b"] {
        let md = render(vec![para(vec![Node::InlineCode(code.into())])]);
        assert_eq!(visible_text(&md), code, "{code:?} -> {md:?}");
    }
}

#[test]
fn adjacent_code_spans_do_not_merge_fences() {
    // Found by fuzzing: the closing fence of one span ran into the opening
    // fence of the next, so neither closed and `<title>` leaked as HTML.
    let md = render(vec![para(vec![
        Node::InlineCode("a``b".into()),
        Node::InlineCode("<title>`x".into()),
    ])]);
    assert_safe(&md);
    let codes: Vec<String> = events(&md)
        .into_iter()
        .filter_map(|e| match e {
            Event::Code(c) => Some(c.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(codes, vec!["a``b", "<title>`x"], "{md}");
}

// ─── Tables ──────────────────────────────────────────────────────────

#[test]
fn table_cell_pipes_and_breaks_do_not_split_cells() {
    let md = render(vec![Node::Table {
        source: None,
        alignments: vec![],
        headers: vec![
            TableCell::new(vec![text("h|1")]),
            TableCell::new(vec![text("h2")]),
        ],
        rows: vec![vec![
            TableCell::new(vec![text("a|b"), Node::LineBreak, text("c")]),
            TableCell::new(vec![Node::InlineCode("x|y".into())]),
        ]],
    }]);
    let cells: Vec<String> = {
        let mut out = Vec::new();
        let mut cur: Option<String> = None;
        for e in events(&md) {
            match e {
                Event::Start(Tag::TableCell) => cur = Some(String::new()),
                Event::End(TagEnd::TableCell) => out.push(cur.take().unwrap()),
                Event::Text(t) | Event::Code(t) => {
                    if let Some(c) = cur.as_mut() {
                        c.push_str(&t)
                    }
                }
                _ => {}
            }
        }
        out
    };
    assert_eq!(cells, vec!["h|1", "h2", "a|b c", "x|y"], "{md}");
}

// ─── Block nodes in inline context (found by fuzzing) ───────────────

#[test]
fn code_block_in_table_cell_stays_in_cell() {
    let md = render(vec![Node::Table {
        source: None,
        alignments: vec![],
        headers: vec![TableCell::new(vec![text("h")])],
        rows: vec![vec![TableCell::new(vec![Node::CodeBlock {
            source: None,
            language: None,
            code: "a\n<script>\n```".into(),
        }])]],
    }]);
    assert_safe(&md);
    assert_eq!(block_tags(&md), vec!["Table([None])"], "{md}");
}

#[test]
fn blocks_inside_heading_stay_on_one_line() {
    let md = render(vec![Node::Heading {
        source: None,
        level: 2,
        children: vec![
            text("a"),
            para(vec![text("b")]),
            Node::List {
                source: None,
                ordered: false,
                start: None,
                items: vec![ListItem::new(vec![text("c")])],
            },
            Node::CodeBlock {
                source: None,
                language: None,
                code: "<x>".into(),
            },
        ],
    }]);
    assert_safe(&md);
    assert_eq!(
        block_tags(&md),
        vec!["Heading { level: H2, id: None, classes: [], attrs: [] }"],
        "{md}"
    );
    assert_eq!(visible_text(&md), "a b c <x>", "{md}");
}

#[test]
fn blockquote_heading_inline_blocks_cannot_expose_html() {
    let md = render(vec![Node::BlockQuote {
        source: None,
        children: vec![Node::Heading {
            source: None,
            level: 6,
            children: vec![
                Node::Link {
                    url: "<!t&```".into(),
                    title: Some("\u{1f}".into()),
                    children: vec![
                        Node::CodeBlock {
                            language: None,
                            code: String::new(),
                            source: None,
                        },
                        Node::Image {
                            src: String::new(),
                            alt: String::new(),
                        },
                        Node::FootnoteReference {
                            label: String::new(),
                        },
                        Node::LineBreak,
                    ],
                },
                Node::FootnoteReference {
                    label: String::new(),
                },
                Node::CodeBlock {
                    language: None,
                    code: "<<<!t``".into(),
                    source: None,
                },
                Node::Link {
                    url: String::new(),
                    title: Some(String::new()),
                    children: vec![Node::Heading {
                        level: 1,
                        children: vec![],
                        source: None,
                    }],
                },
            ],
        }],
    }]);
    assert_safe(&md);
    assert!(visible_text(&md).contains("<<<!t``"), "{md}");
}

#[test]
fn repeated_emphasis_wrappers_cannot_expose_inline_blocks() {
    let md = render(vec![Node::Heading {
        source: None,
        level: 4,
        children: vec![Node::Bold {
            children: vec![
                Node::Heading {
                    source: None,
                    level: 6,
                    children: vec![
                        text("  "),
                        Node::FootnoteReference {
                            label: "\u{1f}".into(),
                        },
                        text("(<<0<w"),
                        Node::Bold {
                            children: vec![Node::CodeBlock {
                                language: None,
                                code: ")<<!E<<<<".into(),
                                source: None,
                            }],
                        },
                    ],
                },
                Node::Image {
                    src: String::new(),
                    alt: String::new(),
                },
                Node::Heading {
                    source: None,
                    level: 1,
                    children: vec![],
                },
            ],
        }],
    }]);
    assert_safe(&md);
    assert!(visible_text(&md).contains(")<<!E<<<<"), "{md}");
}

#[test]
fn footnote_reference_cannot_become_inline_link() {
    let md = render(vec![para(vec![
        Node::FootnoteReference { label: "x".into() },
        text("(<<0<w"),
        Node::Bold {
            children: vec![
                Node::CodeBlock {
                    language: None,
                    code: ")\u{7f}\0\0\0\0\0\0\u{13}<!t".into(),
                    source: None,
                },
                Node::FootnoteReference {
                    label: String::new(),
                },
                Node::Image {
                    src: String::new(),
                    alt: String::new(),
                },
            ],
        },
    ])]);
    assert_safe(&md);
    assert!(visible_text(&md).contains("<!t"), "{md}");
}

#[test]
fn empty_destination_cannot_swallow_title() {
    let md = render(vec![para(vec![Node::Link {
        url: String::new(),
        title: Some("javascript:alert(1)".into()),
        children: vec![text("x")],
    }])]);
    assert_safe(&md);
    let md = render(vec![para(vec![Node::Image {
        src: " ".into(),
        alt: "a".into(),
    }])]);
    assert_safe(&md);
}

#[test]
fn inline_run_next_to_block_at_top_level() {
    // Found by fuzzing: a block right after loose inline text started mid-line,
    // so its fence did not open and the code became raw HTML.
    let md = render(vec![
        text("lead"),
        Node::CodeBlock {
            source: None,
            language: None,
            code: "<?x\n<script>".into(),
        },
        text("# tail"),
        Node::BlockQuote {
            source: None,
            children: vec![para(vec![text("q")])],
        },
        text("after"),
    ]);
    assert_safe(&md);
    assert_eq!(
        block_tags(&md),
        vec![
            "Paragraph",
            "CodeBlock(Fenced(Borrowed(\"\")))",
            "Paragraph",
            "BlockQuote(None)",
            "Paragraph",
            "Paragraph"
        ],
        "{md}"
    );
    assert!(visible_text(&md).contains("# tail"), "{md}");
}

#[test]
fn task_list_starting_with_code_preserves_block_and_checkbox() {
    for checked in [true, false] {
        for ordered in [true, false] {
            let code = "<script>alert(1)</script>\n";
            let md = render(vec![Node::List {
                ordered,
                start: Some(10),
                items: vec![ListItem::task(
                    vec![
                        para(vec![]),
                        Node::CodeBlock {
                            language: Some("html".into()),
                            code: code.into(),
                            source: None,
                        },
                    ],
                    checked,
                )],
                source: None,
            }]);
            assert_safe(&md);
            assert!(
                events(&md)
                    .iter()
                    .any(|e| matches!(e, Event::TaskListMarker(value) if *value == checked)),
                "{md}"
            );
            assert!(
                events(&md)
                    .iter()
                    .any(|e| matches!(e, Event::Start(Tag::CodeBlock(_)))),
                "{md}"
            );
            assert_eq!(visible_text(&md), code, "{md} {:?}", events(&md));
        }
    }
}

#[test]
fn task_list_leading_nested_blocks_keep_code_safe() {
    let code = || Node::CodeBlock {
        language: Some("<label>".into()),
        code: "<script>bad</script>".into(),
        source: None,
    };
    let blocks = vec![
        Node::List {
            ordered: true,
            start: Some(10),
            items: vec![ListItem::new(vec![code()])],
            source: None,
        },
        Node::BlockQuote {
            children: vec![code()],
            source: None,
        },
        Node::DefinitionList {
            items: vec![DefinitionItem::new(vec![text("term")], vec![vec![code()]])],
            source: None,
        },
    ];
    for block in blocks {
        let md = render(vec![Node::List {
            ordered: false,
            start: None,
            items: vec![ListItem::task(vec![block], true)],
            source: None,
        }]);
        assert_safe(&md);
    }
}

#[test]
fn definition_starting_with_code_is_safe_with_or_without_extension() {
    for term in ["term", ""] {
        let code = "<script>alert(1)</script>\n";
        let md = render(vec![Node::DefinitionList {
            items: vec![DefinitionItem::new(
                vec![text(term)],
                vec![vec![Node::CodeBlock {
                    language: Some("<label>".into()),
                    code: code.into(),
                    source: None,
                }]],
            )],
            source: None,
        }]);
        assert_safe(&md);
        for event in Parser::new_ext(&md, Options::ENABLE_DEFINITION_LIST) {
            assert!(
                !matches!(event, Event::Html(_) | Event::InlineHtml(_)),
                "{md}"
            );
        }
        let parsed: Vec<_> = Parser::new_ext(&md, Options::ENABLE_DEFINITION_LIST).collect();
        assert!(
            parsed
                .iter()
                .any(|e| matches!(e, Event::Start(Tag::CodeBlock(_)))),
            "{md}"
        );
        assert!(visible_text(&md).ends_with(code), "{md}");
    }
}

#[test]
fn container_markers_preserve_plain_text_and_definition_grouping() {
    let md = render(vec![Node::List {
        ordered: false,
        start: None,
        items: vec![ListItem::task(vec![para(vec![text("done")])], true)],
        source: None,
    }]);
    assert_eq!(visible_text(&md), "done");
    assert!(
        events(&md)
            .iter()
            .any(|e| matches!(e, Event::TaskListMarker(true)))
    );
    let md = render(vec![Node::DefinitionList {
        items: vec![DefinitionItem::new(
            vec![text("term")],
            vec![
                vec![para(vec![text("first")])],
                vec![para(vec![text("second")])],
            ],
        )],
        source: None,
    }]);
    let parsed: Vec<_> = Parser::new_ext(&md, Options::ENABLE_DEFINITION_LIST).collect();
    assert_eq!(
        parsed
            .iter()
            .filter(|e| matches!(e, Event::Start(Tag::Item)))
            .count(),
        2,
        "{md} {parsed:?}"
    );
    let text: String = parsed
        .iter()
        .filter_map(|e| match e {
            Event::Text(t) => Some(t.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "termfirstsecond");
}

#[cfg(feature = "markdown")]
#[test]
fn markdown_fuzz_definition_code_regression() {
    let input = include_bytes!("../fuzz/seeds/markdown/nested-definition-code.md");
    let result = markkit::Markkit::builder()
        .build()
        .extract_document_sync(input, markkit::DocumentHint::file_name("fuzz.md"))
        .unwrap();
    assert_safe(&result.markdown);
}

#[test]
fn code_block_in_nested_ordered_list_stays_fenced() {
    // Found by fuzzing: sub-blocks were indented 2 spaces per level, less than
    // an ordered marker's width, so the fence fell out of the item.
    let inner = Node::List {
        source: None,
        ordered: true,
        start: Some(10),
        items: vec![ListItem::new(vec![
            para(vec![text("item")]),
            Node::CodeBlock {
                source: None,
                language: None,
                code: "<title>x</title>".into(),
            },
        ])],
    };
    let md = render(vec![Node::List {
        source: None,
        ordered: true,
        start: None,
        items: vec![ListItem::new(vec![para(vec![text("outer")]), inner])],
    }]);
    assert_safe(&md);
    let tags = block_tags(&md);
    assert_eq!(
        tags.iter().filter(|t| t.starts_with("List")).count(),
        2,
        "{md}"
    );
    assert_eq!(
        tags.iter().filter(|t| t.starts_with("CodeBlock")).count(),
        1,
        "{md}"
    );
    // The code block is inside the inner item: nothing follows the outer list.
    assert!(md.trim_end().ends_with("```"), "{md}");
}

#[test]
fn nested_list_with_empty_first_item_cannot_swallow_code_fence() {
    for ordered in [false, true] {
        for empty in [vec![], vec![para(vec![])], vec![para(vec![text(" ")])]] {
            let md = render(vec![Node::List {
                ordered: false,
                start: None,
                source: None,
                items: vec![ListItem::new(vec![
                    para(vec![text("parent")]),
                    Node::List {
                        ordered,
                        start: Some(1),
                        source: None,
                        items: vec![
                            ListItem::new(empty),
                            ListItem::new(vec![Node::CodeBlock {
                                language: Some("<label>".into()),
                                code: "<script>bad</script>\n".into(),
                                source: None,
                            }]),
                        ],
                    },
                ])],
            }]);
            assert_safe(&md);
            assert_eq!(
                events(&md)
                    .iter()
                    .filter(|e| matches!(e, Event::Start(Tag::List(_))))
                    .count(),
                2,
                "{md}"
            );
            assert!(
                visible_text(&md).ends_with("<script>bad</script>\n"),
                "{md}"
            );
        }
    }
}

#[test]
fn nested_list_under_ordered_item_is_nested() {
    let md = render(vec![Node::List {
        source: None,
        ordered: true,
        start: None,
        items: vec![ListItem::new(vec![
            para(vec![text("a")]),
            Node::List {
                source: None,
                ordered: false,
                start: None,
                items: vec![ListItem::new(vec![text("b")])],
            },
        ])],
    }]);
    assert_eq!(md, "1. a\n   - b\n");
    let starts = block_tags(&md)
        .iter()
        .filter(|t| t.starts_with("List"))
        .count();
    assert_eq!(starts, 2, "{md}");
}

#[test]
fn repeated_hard_breaks_do_not_end_link_or_paragraph() {
    // Found by fuzzing: two hard breaks made a blank line, ending the link early
    // and leaking its title as raw text.
    let md = render(vec![para(vec![Node::Link {
        url: "https://e.com".into(),
        title: Some("<b>".into()),
        children: vec![
            text("a"),
            Node::LineBreak,
            Node::LineBreak,
            text(" "),
            Node::LineBreak,
            text("b"),
        ],
    }])]);
    assert_safe(&md);
    assert_eq!(block_tags(&md), vec!["Paragraph"], "{md}");
    assert!(
        events(&md)
            .iter()
            .any(|e| matches!(e, Event::Start(Tag::Link { .. }))),
        "{md}"
    );
}

#[test]
fn nested_links_keep_outer_link_intact() {
    // Found by fuzzing: a link inside link text cancels the outer link in
    // CommonMark, leaking the outer title (`<m>`) as raw text.
    let inner = Node::Link {
        url: "https://in.example".into(),
        title: None,
        children: vec![text("in")],
    };
    let md = render(vec![para(vec![Node::Link {
        url: "https://out.example".into(),
        title: Some("<m> \"q\"".into()),
        children: vec![text("a "), inner],
    }])]);
    assert_safe(&md);
    let links: Vec<String> = events(&md)
        .into_iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link {
                dest_url, title, ..
            }) => Some(format!("{dest_url} {title}")),
            _ => None,
        })
        .collect();
    assert_eq!(links, vec!["https://out.example <m> \"q\""], "{md}");
    assert_eq!(visible_text(&md), "a in");
}

// ─── End to end through the HTML parser ──────────────────────────────

#[cfg(feature = "html")]
#[test]
fn html_payload_page_is_safe() {
    let html = r#"<p># not heading *x* &lt;img src=x onerror=1&gt;</p>
<a href="javascript:alert(1)">click</a> <a href="http://x/a)b">p</a>
<pre><code>```
evil
```</code></pre><p>after</p>"#;
    let md = markkit::Markkit::builder()
        .build()
        .extract_html_sync(html)
        .unwrap();
    assert_safe(&md);
    assert!(md.contains("\\<img"), "{md}");
    assert!(!md.contains("javascript"), "{md}");
    assert!(
        block_tags(&md).iter().all(|t| !t.starts_with("Heading")),
        "{md}"
    );
    assert!(visible_text(&md).contains("after"), "{md}");
    assert!(block_tags(&md).last().unwrap() == "Paragraph", "{md}");
}

// ─── Properties ──────────────────────────────────────────────────────

proptest! {
    /// Any printable text in a paragraph reads back verbatim (modulo whitespace
    /// collapse) as a single paragraph with no markup.
    #[test]
    fn paragraph_text_round_trips(s in "[ -~]{1,80}") {
        let md = render(vec![para(vec![text(&s)])]);
        let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
        prop_assume!(!collapsed.is_empty());
        assert_safe(&md);
        prop_assert_eq!(block_tags(&md), vec!["Paragraph".to_string()], "{:?}", md);
        prop_assert_eq!(visible_text(&md).split_whitespace().collect::<Vec<_>>().join(" "), collapsed, "{:?}", md);
    }

    /// Arbitrary link URLs never yield an unsafe destination or raw HTML.
    #[test]
    fn arbitrary_link_urls_are_safe(url in "\\PC{0,40}", t in "[a-z]{1,5}") {
        let md = render(vec![para(vec![Node::Link { url, title: None, children: vec![text(&t)] }])]);
        assert_safe(&md);
        prop_assert!(visible_text(&md).contains(&t));
    }

    /// Arbitrary code never escapes its fenced block.
    #[test]
    fn arbitrary_code_stays_fenced(code in "[`~a \n]{0,40}") {
        let md = render(vec![Node::CodeBlock { source: None, language: None, code }, para(vec![text("tail")])]);
        let tags = block_tags(&md);
        prop_assert_eq!(tags.len(), 2, "{:?}", md);
        prop_assert!(tags[0].starts_with("CodeBlock"), "{:?}", md);
    }
}

// ─── Math ────────────────────────────────────────────────────────────

/// TeX comes straight from page markup (`<annotation>`), so it is as untrusted
/// as text. Plain GFM has no math syntax: `$...$` content is parsed as
/// Markdown, so math must be inert there.
#[test]
fn inline_math_cannot_emit_html_or_links() {
    for tex in [
        "<img src=x onerror=alert(1)>",
        "[x](javascript:alert(1))",
        "a ** b ** c",
        "`` x ``",
    ] {
        let md = render(vec![para(vec![
            text("see "),
            Node::Math { tex: tex.into() },
        ])]);
        assert_safe(&md);
        assert!(
            visible_text(&md).contains(tex.trim_matches('`').trim()),
            "{tex}: {md}"
        );
        assert_eq!(block_tags(&md), ["Paragraph"], "{tex}: {md}");
    }
}

#[test]
fn display_math_stays_in_its_block() {
    let tex = "a\n```\n<script>alert(1)</script>\n# h\n$$\n- b";
    let md = render(vec![
        Node::MathBlock {
            tex: tex.into(),
            source: None,
        },
        para(vec![text("after")]),
    ]);
    assert_safe(&md);
    let tags = block_tags(&md);
    assert_eq!(tags.len(), 2, "{md}");
    assert!(
        tags[0].starts_with("CodeBlock") && tags[1] == "Paragraph",
        "{md}"
    );
}

#[test]
fn math_in_table_cell_stays_in_cell() {
    let md = render(vec![Node::Table {
        alignments: vec![],
        headers: vec![TableCell::new(vec![Node::Math {
            tex: "a | b".into(),
        }])],
        rows: vec![],
        source: None,
    }]);
    assert_safe(&md);
    assert!(md.starts_with("| $`a \\| b`$ |"), "{md}");
}

#[test]
fn display_math_in_inline_context_is_flattened() {
    let md = render(vec![Node::Table {
        alignments: vec![],
        headers: vec![TableCell::new(vec![Node::MathBlock {
            tex: "x\n= 1".into(),
            source: None,
        }])],
        rows: vec![],
        source: None,
    }]);
    assert_safe(&md);
    assert!(md.starts_with("| $`x = 1`$ |"), "{md}");
}

#[test]
fn footnote_reference_cannot_open_reference_definition() {
    let md = render(vec![
        para(vec![
            Node::FootnoteReference {
                label: "note".into(),
            },
            text(":javascript:alert(1)"),
        ]),
        para(vec![Node::FootnoteReference {
            label: "note".into(),
        }]),
    ]);
    assert_safe(&md);
    assert!(
        !events(&md)
            .iter()
            .any(|e| matches!(e, Event::Start(Tag::Link { .. })))
    );
}

#[test]
fn link_title_pipe_cannot_split_table_code() {
    let md = render(vec![Node::Table {
        source: None,
        alignments: vec![],
        headers: vec![TableCell::new(vec![
            Node::Link {
                url: "https://example.com".into(),
                title: Some("a|b".into()),
                children: vec![text("link")],
            },
            Node::InlineCode("<table>".into()),
        ])],
        rows: vec![],
    }]);
    assert_safe(&md);
    assert!(
        events(&md)
            .iter()
            .any(|e| matches!(e, Event::Code(c) if c.as_ref() == "<table>")),
        "{md}"
    );
}

#[cfg(feature = "html")]
#[test]
fn html_fuzz_table_link_title_regression() {
    let input = include_bytes!("../fuzz/seeds/html/table-link-title-pipe.html");
    let out = markkit::Markkit::builder()
        .build()
        .extract_document_sync(input, markkit::DocumentHint::file_name("fuzz.html"))
        .unwrap();
    assert_safe(&out.markdown);
}

#[cfg(feature = "markdown")]
#[test]
fn markdown_fuzz_footnote_reference_regression() {
    let input = include_bytes!("../fuzz/seeds/markdown/footnote-reference-colon.md");
    let out = markkit::Markkit::builder()
        .build()
        .extract_document_sync(input, markkit::DocumentHint::file_name("fuzz.md"))
        .unwrap();
    assert_safe(&out.markdown);
}

#[test]
fn destination_backtick_cannot_capture_following_code() {
    let md = render(vec![para(vec![
        Node::Link {
            url: "`".into(),
            title: Some("".into()),
            children: vec![
                Node::FootnoteReference {
                    label: "note".into(),
                },
                Node::Image {
                    src: "".into(),
                    alt: "".into(),
                },
            ],
        },
        Node::InlineCode("<!".into()),
        Node::InlineCode("<!t".into()),
    ])]);
    assert_safe(&md);
    let codes: Vec<_> = events(&md)
        .into_iter()
        .filter_map(|e| match e {
            Event::Code(c) => Some(c.into_string()),
            _ => None,
        })
        .collect();
    assert_eq!(codes, vec!["<!", "<!t"], "{md}");
    assert!(md.contains("%60"), "{md}");
}

#[test]
fn ir_fuzz_footnote_link_code_regression() {
    let doc: Document =
        serde_json::from_str(include_str!("fixtures/ir/footnote-link-code.json")).unwrap();
    assert_safe(&MarkdownRenderer::new().render(&doc));
}

// ─── Item content column and line endings (nightly fuzz, Dec 2026) ───

fn code(s: &str) -> Node {
    Node::CodeBlock {
        source: None,
        language: None,
        code: s.into(),
    }
}

fn ordered(items: Vec<Vec<Node>>) -> Node {
    Node::List {
        source: None,
        ordered: true,
        start: None,
        items: items.into_iter().map(ListItem::new).collect(),
    }
}

#[test]
fn leading_space_in_loose_item_text_keeps_later_blocks_inside() {
    // `1.  c` moved the content column to 4, so the 3-space body left the item,
    // became a paragraph, and swallowed the next marker and its fence.
    for lead in [" c", "  c", "\tc", "     c", "\u{a0} c"] {
        let first = [
            vec![text(lead)],
            vec![text(" "), text(lead)],
            vec![Node::Image {
                src: "javascript:x".into(),
                alt: lead.into(),
            }],
            vec![Node::Link {
                url: "javascript:x".into(),
                title: None,
                children: vec![text(lead)],
            }],
        ];
        for mut nodes in first {
            nodes.push(para(vec![text("tail")]));
            let list = ordered(vec![nodes, vec![code("<script>x</script>")]]);
            for doc in [
                vec![list.clone()],
                vec![Node::BlockQuote {
                    children: vec![list.clone()],
                    source: None,
                }],
            ] {
                let md = render(doc);
                assert_safe(&md);
                let items = events(&md)
                    .iter()
                    .filter(|e| matches!(e, Event::Start(Tag::Item)))
                    .count();
                assert_eq!(items, 2, "{lead:?} -> {md:?}");
                assert!(
                    block_tags(&md).iter().any(|t| t.starts_with("CodeBlock")),
                    "{lead:?} -> {md:?}"
                );
            }
        }
    }
}

#[test]
fn loose_text_indentation_is_not_an_indented_code_block() {
    let md = render(vec![text("     a"), code("x"), text("\t<b>")]);
    assert_safe(&md);
    assert_eq!(
        md, "a\n\n```\nx\n```\n\n\\<b>\n",
        "loose inline runs trim like paragraphs"
    );
}

#[test]
fn carriage_return_in_code_stays_inside_its_container() {
    // CommonMark ends a line at a lone CR; the text after it had no item
    // indentation or `>` marker, so it left the fence as raw HTML.
    for eol in ["\r", "\r\n", "\n\r", "\r\r"] {
        let body = format!("a{eol}<script>x</script>{eol}```{eol}b");
        for block in [
            code(&body),
            Node::MathBlock {
                tex: body.clone(),
                source: None,
            },
        ] {
            let md = render(vec![
                ordered(vec![vec![block.clone()]]),
                Node::BlockQuote {
                    children: vec![block.clone()],
                    source: None,
                },
                Node::FootnoteDefinition {
                    label: "n".into(),
                    children: vec![block.clone()],
                    source: None,
                },
                block,
            ]);
            assert_safe(&md);
            assert!(!md.contains('\r'), "{eol:?} -> {md:?}");
        }
    }
}

#[test]
#[cfg(feature = "html")]
fn carriage_return_in_html_pre_does_not_leak_markup() {
    let html = "<ul><li><pre>a&#13;&lt;script>alert(1)&lt;/script></pre></li></ul>\
                <blockquote><pre>b&#13;&lt;img src=x></pre></blockquote>";
    let md = markkit::Markkit::builder()
        .build()
        .extract_document_sync(html.as_bytes(), markkit::DocumentHint::file_name("x.html"))
        .expect("extract")
        .markdown;
    assert!(md.contains("<script>"), "code text kept: {md:?}");
    assert_safe(&md);
}

#[test]
fn unicode_space_before_block_marker_is_still_escaped() {
    // Paragraph trimming drops any Unicode whitespace, which put an unescaped
    // marker at the line start.
    for space in ["\u{a0}", "\u{2003}", "\u{c}", "\u{3000} "] {
        for marker in ["# h", "- li", "1. li", "> q", "---"] {
            for md in [
                render(vec![para(vec![text(&format!("{space}{marker}"))])]),
                render(vec![para(vec![text(space), text(marker)])]),
                render(vec![text(&format!("{space}{marker}"))]),
            ] {
                assert_eq!(
                    block_tags(&md),
                    vec!["Paragraph"],
                    "{space:?} {marker:?} -> {md:?}"
                );
            }
        }
    }
}

#[test]
fn container_ending_in_bare_item_does_not_close_the_outer_item() {
    // pulldown-cmark 0.13 closes the outer item together with a quote or
    // footnote whose loose list ends in an item without content; the next
    // item's fence then never opens.
    let quote = |children| Node::BlockQuote {
        children,
        source: None,
    };
    let footnote = |children| Node::FootnoteDefinition {
        label: "n".into(),
        children,
        source: None,
    };
    let empty = || ListItem::new(vec![]);
    let nested = ListItem::new(vec![ordered(vec![vec![]])]);
    for (tail, shown) in [
        (vec![empty()], ""),
        (vec![empty(), empty()], ""),
        (vec![nested], ""),
        (vec![ListItem::task(vec![], true)], "[x]"),
        (vec![ListItem::task(vec![], false)], "[ ]"),
        (vec![ListItem::task(vec![], true), empty()], "[x]"),
    ] {
        let first = ListItem::new(vec![para(vec![text("a")]), para(vec![text("b")])]);
        let list = |ordered| Node::List {
            source: None,
            ordered,
            start: None,
            items: [vec![first.clone()], tail.clone()].concat(),
        };
        for container in [
            quote(vec![list(true)]),
            quote(vec![list(false)]),
            quote(vec![quote(vec![list(true)])]),
            footnote(vec![list(false)]),
        ] {
            let md = render(vec![ordered(vec![
                vec![container.clone(), para(vec![text("tail")])],
                vec![code("<script>x</script>")],
            ])]);
            assert_safe(&md);
            let opts = Options::ENABLE_TASKLISTS | Options::ENABLE_FOOTNOTES;
            let seen: String = Parser::new_ext(&md, opts)
                .filter_map(|e| match e {
                    Event::Html(h) | Event::InlineHtml(h) => panic!("raw HTML {h:?} in {md:?}"),
                    Event::Text(t) => Some(t.to_string()),
                    _ => None,
                })
                .collect();
            assert_eq!(seen, format!("ab{shown}tail<script>x</script>\n"), "{md:?}");
        }
    }
}

#[test]
fn quote_keeps_content_that_resembles_an_empty_item() {
    for last in ["-", "2.", "- -", "3. 4."] {
        let md = render(vec![Node::BlockQuote {
            children: vec![para(vec![text("a")]), para(vec![text(last)])],
            source: None,
        }]);
        assert_eq!(visible_text(&md), format!("a{last}"), "{md:?}");
        let md = render(vec![Node::BlockQuote {
            children: vec![code(last)],
            source: None,
        }]);
        assert_eq!(visible_text(&md), format!("{last}\n"), "{md:?}");
    }
    // Empty items before a filled one stay: they carry the numbering.
    let md = render(vec![Node::BlockQuote {
        children: vec![ordered(vec![vec![], vec![text("b")]])],
        source: None,
    }]);
    assert_eq!(md, "> 1.\n> 2. b\n");
}

#[test]
fn code_with_bracket_in_link_text_cannot_define_or_hijack_a_label() {
    // Fuzz (render_ir, 2026-12-29): link text starting with code `=Y]:` put
    // `[`=Y]:` at a paragraph start, which block parsing reads raw as a link
    // reference definition. A later `[^note][`=Y]...` then matched that label,
    // the label scan ate a backtick, code spans re-paired and `<!t` became HTML.
    let label_link = |code: &str| Node::Link {
        url: "https://example.com/".into(),
        title: None,
        children: vec![Node::InlineCode(code.into())],
    };
    let doc = vec![
        para(vec![label_link("=Y]:")]),
        para(vec![
            Node::FootnoteReference {
                label: "note".into(),
            },
            Node::Link {
                url: "https://example.com/".into(),
                title: None,
                children: vec![
                    Node::InlineCode("=Y]ee,".into()),
                    text(" "),
                    Node::InlineCode("<!t".into()),
                    text(" x "),
                ],
            },
            Node::Image {
                src: String::new(),
                alt: String::new(),
            },
        ]),
    ];
    let md = render(doc);
    assert_safe(&md);
    let links = events(&md)
        .iter()
        .filter(|e| matches!(e, Event::Start(Tag::Link { .. })))
        .count();
    assert_eq!(links, 2, "both links survive as links: {md:?}");
    let math_link = |tex: &str| Node::Link {
        url: "https://example.com/".into(),
        title: None,
        children: vec![Node::Math { tex: tex.into() }],
    };
    for code in ["]", "]:", "a]b", "[x]"] {
        // Code blocks flattened into link text take the same path.
        let block_link = Node::Link {
            url: "https://example.com/".into(),
            title: None,
            children: vec![Node::CodeBlock {
                language: None,
                code: code.into(),
                source: None,
            }],
        };
        let md = render(vec![para(vec![block_link])]);
        assert_safe(&md);
        assert!(visible_text(&md).contains(code), "block {code:?} -> {md:?}");
        let md = render(vec![para(vec![math_link(code)])]);
        assert_safe(&md);
        assert!(
            events(&md)
                .iter()
                .any(|e| matches!(e, Event::Start(Tag::Link { .. }))),
            "math {code:?} -> {md:?}"
        );
        let md = render(vec![para(vec![label_link(code)])]);
        assert_safe(&md);
        assert!(
            events(&md)
                .iter()
                .any(|e| matches!(e, Event::Start(Tag::Link { .. }))),
            "{code:?} -> {md:?}"
        );
        assert!(visible_text(&md).contains(code), "{code:?} -> {md:?}");
    }
}
