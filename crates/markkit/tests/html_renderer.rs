//! `HtmlRenderer`: `auto` and an accepted `streaming` parse give the same
//! output as `tree` (html5ever), and limits hold on every path.

#![cfg(feature = "html")]

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use markkit::{DocumentHint, Error, HtmlRenderer, Limits, Markkit, MarkkitBuilder};

fn pages() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for dir in [
        "tests/fixtures/html",
        "../markkit-eval/data/pages",
        "fuzz/seeds/html",
        "fuzz/seeds/html_renderer",
    ] {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.path());
        for e in entries {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "html") {
                let html = String::from_utf8_lossy(&fs::read(&p).unwrap()).into_owned();
                out.push((p.display().to_string(), body_only(&html)));
                out.push((p.display().to_string(), html));
            }
        }
    }
    out
}

/// Rough stand-in for fetchkit's canonical input: body content without
/// comments, scripts and styles.
fn body_only(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let start = lower
        .find("<body")
        .and_then(|i| lower[i..].find('>').map(|j| i + j + 1))
        .unwrap_or(0);
    let end = lower.rfind("</body>").unwrap_or(html.len()).max(start);
    let mut s = html[start..end].to_string();
    for (open, close) in [
        ("<!--", "-->"),
        ("<script", "</script>"),
        ("<style", "</style>"),
    ] {
        while let Some(i) = s.to_ascii_lowercase().find(open) {
            let Some(j) = s.to_ascii_lowercase()[i..].find(close) else {
                break;
            };
            s.replace_range(i..i + j + close.len(), "");
        }
    }
    s
}

fn builders() -> Vec<MarkkitBuilder> {
    vec![
        Markkit::builder(),
        Markkit::builder().main_content(true),
        Markkit::builder()
            .include_hidden_content(true)
            .preserve_links(false),
        {
            let mut b = Markkit::builder();
            b.include_selectors = vec!["article".into(), "main".into()];
            b
        },
    ]
}

#[test]
fn auto_and_streaming_match_tree_on_corpus() {
    let mut streamed = 0;
    let pages = pages();
    assert!(pages.len() >= 20, "{}", pages.len());
    for (name, html) in &pages {
        for b in builders() {
            let tree = b.clone().html_renderer(HtmlRenderer::Tree).build();
            let auto = b.clone().html_renderer(HtmlRenderer::Auto).build();
            let streaming = b.clone().html_renderer(HtmlRenderer::Streaming).build();
            let want = tree.extract_html_sync(html).unwrap();
            assert_eq!(auto.extract_html_sync(html).unwrap(), want, "{name}");
            match streaming.extract_html_sync(html) {
                Ok(md) => {
                    assert_eq!(md, want, "{name}");
                    streamed += 1;
                }
                Err(Error::HtmlParse(msg)) => assert!(msg.contains("does not support"), "{msg}"),
                Err(e) => panic!("{name}: {e}"),
            }
            // Title, metadata and IR (extract_document goes through
            // parse_page) match as well.
            let doc = |m: &Markkit| {
                let e = m
                    .extract_document_sync(html.as_bytes(), DocumentHint::content_type("text/html"))
                    .unwrap();
                (e.markdown, e.title, format!("{:?}", e.metadata))
            };
            assert_eq!(doc(&auto), doc(&tree), "{name}");
        }
    }
    // The canonical (body-only) pages must mostly take the fast path, or
    // this test says little about it.
    assert!(streamed >= pages.len(), "{streamed} of {}", pages.len() * 4);
}

#[test]
fn streaming_reports_the_unsupported_construct() {
    let m = Markkit::builder()
        .html_renderer(HtmlRenderer::Streaming)
        .build();
    for (html, what) in [
        ("<template><tr><td>x</template>", "<tr> inside <template>"),
        ("<table><caption>c</caption></table>", "<caption>"),
        ("<object>x</object>", "<object>"),
        ("<svg><div>x</div></svg>", "<div>"),
        ("<p a\0b=1>x", "byte"),
    ] {
        match m.extract_html_sync(html) {
            Err(Error::HtmlParse(msg)) => {
                assert!(
                    msg.starts_with("streaming HTML renderer does not support"),
                    "{msg}"
                );
                assert!(msg.contains(what), "{html}: {msg}");
            }
            other => panic!("{html}: {other:?}"),
        }
    }
    assert_eq!(
        m.extract_html_sync("<h1>T</h1><p>a &amp; b</p>").unwrap(),
        "# T\n\na & b\n"
    );
}

/// THREAT[T2c]: deep nesting stays linear and capped on every renderer.
#[test]
fn nesting_cap_and_time_hold_for_all_renderers() {
    let deep = "<div>".repeat(200_000) + "x";
    let soup = "<span><i>".repeat(50_000);
    // THREAT[T2c]: template contents nest like any element.
    let templates = "<template><p>".repeat(100_000) + "x";
    for r in [
        HtmlRenderer::Tree,
        HtmlRenderer::Auto,
        HtmlRenderer::Streaming,
    ] {
        let m = Markkit::builder().html_renderer(r).build();
        for html in [&deep, &soup, &templates] {
            let t = Instant::now();
            let out = m.extract_html_sync(html);
            assert!(t.elapsed() < Duration::from_secs(10), "{r:?}");
            if r == HtmlRenderer::Streaming {
                // Past the nesting cap the streaming builder declines.
                assert!(matches!(out, Err(Error::HtmlParse(_))), "{r:?}");
            } else {
                // Template contents never render.
                assert!(out.unwrap().contains('x') || html != &deep);
            }
        }
    }
}

/// Many sibling templates stream in linear time with the same output.
#[test]
fn many_templates_stream_in_linear_time() {
    let html = "<template><div><p>hidden</p></div></template><p>shown</p>".repeat(20_000);
    let tree = Markkit::builder().build().extract_html_sync(&html).unwrap();
    let strict = Markkit::builder()
        .html_renderer(HtmlRenderer::Streaming)
        .build();
    let t = Instant::now();
    assert_eq!(strict.extract_html_sync(&html).unwrap(), tree);
    assert!(t.elapsed() < Duration::from_secs(10));
    assert!(!tree.contains("hidden"));
}

/// THREAT[T2c]: misnested formatting (adoption agency, reconstruction) stays
/// linear on the streaming path: the list of active formatting elements and
/// reconstruction depth are bounded, beyond that `auto` falls back.
#[test]
fn misnested_formatting_streams_in_linear_time() {
    let strict = Markkit::builder()
        .html_renderer(HtmlRenderer::Streaming)
        .build();
    let auto = Markkit::builder().html_renderer(HtmlRenderer::Auto).build();
    let tree = Markkit::builder().build();
    for html in [
        "<p><a href=x>link<a href=y>next</a></a></p>".repeat(20_000),
        "<p><b>bold<i>both</b>italic</i></p>".repeat(20_000),
        "<b><div>x</b>y</div>".repeat(20_000),
        "<em><p>x</em>".repeat(20_000),
    ] {
        let t = Instant::now();
        let fast = strict.extract_html_sync(&html).unwrap();
        assert!(t.elapsed() < Duration::from_secs(10));
        assert_eq!(fast, tree.extract_html_sync(&html).unwrap());
    }
    // Many distinct open formatting elements: past the bound, `auto` falls
    // back (same output), `streaming` says why.
    let wide: String = (0..20_000)
        .map(|i| format!("<b class=c{i}><p>x</p>"))
        .collect();
    assert!(strict.extract_html_sync(&wide).is_err());
    let t = Instant::now();
    let _ = auto.extract_html_sync(&wide);
    assert!(t.elapsed() < Duration::from_secs(60));
}

/// Node and input-size limits apply to the streaming tree as to html5ever's.
#[test]
fn limits_apply_to_streaming_tree() {
    let html = "<p>x</p>".repeat(5_000);
    for r in [
        HtmlRenderer::Tree,
        HtmlRenderer::Auto,
        HtmlRenderer::Streaming,
    ] {
        let tight = Markkit::builder()
            .html_renderer(r)
            .limits(Limits::default().max_nodes(1_000))
            .build();
        assert!(
            matches!(tight.extract_html_sync(&html), Err(Error::ResourceLimit(_))),
            "{r:?}"
        );
        let small = Markkit::builder()
            .html_renderer(r)
            .limits(Limits::default().max_input_size(100))
            .build();
        assert!(
            matches!(small.extract_html_sync(&html), Err(Error::ResourceLimit(_))),
            "{r:?}"
        );
        let out = Markkit::builder()
            .html_renderer(r)
            .limits(Limits::default().max_output_size(100))
            .build();
        assert!(out.extract_html_sync(&html).is_err(), "{r:?}");
    }
}

#[test]
fn renderer_option_parses() {
    for r in [
        HtmlRenderer::Tree,
        HtmlRenderer::Streaming,
        HtmlRenderer::Auto,
    ] {
        assert_eq!(r.as_str().parse::<HtmlRenderer>().unwrap(), r);
    }
    assert!("fast".parse::<HtmlRenderer>().is_err());
    assert_eq!(HtmlRenderer::default(), HtmlRenderer::Tree);
    assert!(Path::new("tests/fixtures/html").is_dir());
}
