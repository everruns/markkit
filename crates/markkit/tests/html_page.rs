//! `Markkit::parse_html_page`: events, filtered rendering, limits.

#![cfg(feature = "html")]

use std::time::{Duration, Instant};

use markkit::html::{Action, CssSelector, ElementView, Event, HtmlPage, RenderOptions};
use markkit::rules::ElementAction;
use markkit::{Error, HtmlRenderer, Limits, Markkit};

const PAGE: &str = r#"<!doctype html><html lang=en><head><title>T</title>
<meta name=description content="D"><link rel=canonical href="/c"><script>var x = 1;</script></head>
<body><nav><a href="/home">Home</a></nav>
<article id=main><h1>Title</h1><p>One two three.</p><p class=ad>Buy now</p>
<div hidden><p>secret words</p></div><template><p>tpl</p></template>
<noscript><p>no script text</p></noscript></article>
<footer>foot</footer></body></html>"#;

fn page(html: &str) -> HtmlPage {
    Markkit::builder()
        .build()
        .parse_html_page(html, None)
        .unwrap()
}

fn find<'a>(page: &'a HtmlPage, name: &str) -> ElementView<'a> {
    page.events()
        .find_map(|e| match e {
            Event::Start(el) if el.name() == name => Some(el),
            _ => None,
        })
        .unwrap()
}

fn keep(_: &ElementView<'_>) -> Action {
    Action::Keep
}

#[test]
fn events_cover_head_and_body_in_order_without_template_contents() {
    let p = page(PAGE);
    let mut names = Vec::new();
    let mut depth = 0i32;
    let mut script_text = String::new();
    for e in p.events() {
        match e {
            Event::Start(el) => {
                names.push(el.name().to_string());
                depth += 1;
            }
            Event::End(_) => depth -= 1,
            Event::Text(t) => {
                assert!(!t.text().contains("tpl"));
                if t.parent().is_some_and(|p| p.name() == "script") {
                    script_text.push_str(t.text());
                }
            }
        }
        assert!(depth >= 0);
    }
    assert_eq!(depth, 0);
    for want in [
        "html", "head", "title", "meta", "link", "script", "body", "nav", "template", "noscript",
    ] {
        assert!(names.iter().any(|n| n == want), "{want}: {names:?}");
    }
    // Scripting off: noscript content is elements.
    let ns = names.iter().position(|n| n == "noscript").unwrap();
    assert_eq!(names[ns + 1], "p");
    assert_eq!(script_text, "var x = 1;");
    assert_eq!(p.title(), Some("T"));
    assert_eq!(p.metadata().description.as_deref(), Some("D"));
}

#[test]
fn element_view_helpers() {
    let p = page(PAGE);
    let article = find(&p, "article");
    assert_eq!(article.attr("id"), Some("main"));
    assert_eq!(article.parent().unwrap().name(), "body");
    assert_eq!(article.depth(), 2);
    assert!(article.matches(&CssSelector::parse("body > #main").unwrap()));
    // Hidden div, template and noscript-free words: "Title One two three. Buy now
    // no script text" = 9; "secret words" and "tpl" are hidden.
    assert_eq!(article.text_len(), 9);
    assert!(find(&p, "div").hidden());
    assert!(find(&p, "script").hidden());
    assert!(find(&p, "title").hidden(), "inside head");
    assert!(!article.hidden());
    assert!(CssSelector::parse("a:hover").is_err());
}

#[test]
fn filter_skips_unwraps_and_relabels_once_per_element() {
    let p = page(PAGE);
    let article = find(&p, "article").key();
    let mut calls = std::collections::HashMap::new();
    let mut filter = |el: &ElementView<'_>| {
        *calls.entry(el.key()).or_insert(0) += 1;
        match (el.name(), el.attr("class")) {
            (_, Some("ad")) => Action::Skip,
            ("noscript", _) => Action::Unwrap,
            ("h1", _) => Action::As(ElementAction::Paragraph),
            _ => Action::Keep,
        }
    };
    let md = p
        .markdown(Some(article), &RenderOptions::new(), &mut filter)
        .unwrap();
    assert_eq!(md, "Title\n\nOne two three.\n\nno script text\n");
    assert!(calls.values().all(|&n| n == 1), "{calls:?}");
}

#[test]
fn render_options_replace_excludes() {
    let p = page(PAGE);
    let default = p.markdown(None, &RenderOptions::new(), &mut keep).unwrap();
    assert!(!default.contains("Home") && !default.contains("foot"));
    let full = RenderOptions::new().exclude_selectors(["script", "style"]);
    let md = p.markdown(None, &full, &mut keep).unwrap();
    assert!(md.contains("[Home](/home)") && md.contains("foot"), "{md}");
    // Hidden content stays hidden whatever the excludes and filter say.
    assert!(!md.contains("secret") && !md.contains("tpl"));
}

#[test]
fn text_output() {
    let p = page(PAGE);
    let article = find(&p, "article").key();
    let mut no_ads = |el: &ElementView<'_>| {
        if el.attr("class") == Some("ad") {
            Action::Skip
        } else {
            Action::Keep
        }
    };
    let text = p
        .text(Some(article), &RenderOptions::new(), &mut no_ads)
        .unwrap();
    assert_eq!(text, "Title\n\nOne two three.");
}

/// THREAT[T1]: re-serialized HTML is inert.
#[test]
fn html_output_is_sanitized() {
    let p = page(
        r#"<div id=r><p onclick="x()" title='a"b'>1 &lt; 2 &amp; <b>bold</b></p>
        <a href=" java&#9;script:alert(1)">j</a><a href="/ok">ok</a><img src="data:image/svg+xml,x">
        <script>evil()</script><style>p{}</style><svg><script>e()</script></svg><!-- c -->
        <iframe src=x></iframe><p hidden>h</p><br></div>"#,
    );
    let div = find(&p, "div").key();
    let html = p.html(Some(div), &RenderOptions::new(), &mut keep).unwrap();
    assert_eq!(
        html,
        "<div id=\"r\"><p title=\"a&quot;b\">1 &lt; 2 &amp; <b>bold</b></p>\n        \
         <a>j</a><a href=\"/ok\">ok</a><img>\n        \n        <br></div>"
    );
}

/// THREAT[T1]: malformed tag and attribute names (`"`, `'`, `<`, `=` are
/// kept in names by the tokenizer) are never re-serialized.
#[test]
fn html_output_drops_malformed_names() {
    let p = page(r#"<div id=r><a"b c'd=1 e=2>x</a"b><p<q onclick=y>z</p<q><i =j>k</i></div>"#);
    let div = find(&p, "div").key();
    let html = p.html(Some(div), &RenderOptions::new(), &mut keep).unwrap();
    assert_eq!(html, "<div id=\"r\">xz<i>k</i></div>");
}

#[test]
fn auto_and_tree_give_the_same_page() {
    for html in [
        PAGE,
        "<p>a<b>b<i>c</b>d",
        "<table><tr><td>x</table><template>t</template>",
    ] {
        let dump = |r| {
            let p = Markkit::builder()
                .html_renderer(r)
                .build()
                .parse_html_page(html, None)
                .unwrap();
            let ev: Vec<String> = p.events().map(|e| format!("{e:?}")).collect();
            let md = p.markdown(None, &RenderOptions::new(), &mut keep).unwrap();
            (ev, md)
        };
        assert_eq!(dump(HtmlRenderer::Tree), dump(HtmlRenderer::Auto), "{html}");
    }
}

#[test]
fn base_url_per_page() {
    let m = Markkit::builder().build();
    let p = m
        .parse_html_page("<p><a href=x>l</a></p>", Some("https://a.example/d/"))
        .unwrap();
    let md = p.markdown(None, &RenderOptions::new(), &mut keep).unwrap();
    assert_eq!(md, "[l](https://a.example/d/x)\n");
    // <base href> still applies on top.
    let p = m
        .parse_html_page(
            "<base href=/e/><p><a href=x>l</a></p>",
            Some("https://a.example/d/"),
        )
        .unwrap();
    let md = p.markdown(None, &RenderOptions::new(), &mut keep).unwrap();
    assert_eq!(md, "[l](https://a.example/e/x)\n");
}

/// THREAT[T2]: limits hold for parse and every render.
#[test]
fn limits_apply() {
    let limited = |l: Limits| Markkit::builder().limits(l).build();
    let big = "<p>word</p>".repeat(5_000);
    match limited(Limits::default().max_nodes(100)).parse_html_page(&big, None) {
        Err(Error::ResourceLimit(_)) => {}
        other => panic!("{other:?}"),
    }
    match limited(Limits::default().max_input_size(10)).parse_html_page(&big, None) {
        Err(Error::ResourceLimit(_)) => {}
        other => panic!("{other:?}"),
    }
    let p = limited(Limits::default().max_output_size(100))
        .parse_html_page(&big, None)
        .unwrap();
    let o = RenderOptions::new();
    assert!(matches!(
        p.markdown(None, &o, &mut keep),
        Err(Error::ResourceLimit(_))
    ));
    assert!(matches!(
        p.text(None, &o, &mut keep),
        Err(Error::ResourceLimit(_))
    ));
    assert!(matches!(
        p.html(None, &o, &mut keep),
        Err(Error::ResourceLimit(_))
    ));
}

/// THREAT[T2c]: deep nesting stays capped and linear through events, counts
/// and renders, whatever the filter returns.
#[test]
fn deep_pages_stay_linear() {
    let deep = "<div>".repeat(100_000) + "x";
    let m = Markkit::builder().html_renderer(HtmlRenderer::Auto).build();
    let t = Instant::now();
    let p = m.parse_html_page(&deep, None).unwrap();
    let mut n = 0usize;
    for e in p.events() {
        if let Event::Start(el) = e {
            n += el.text_len().min(1);
        }
    }
    assert!(n > 0);
    let mut unwrap_all = |_: &ElementView<'_>| Action::Unwrap;
    let o = RenderOptions::new();
    assert!(p.markdown(None, &o, &mut unwrap_all).unwrap().contains('x'));
    assert!(p.html(None, &o, &mut unwrap_all).unwrap().contains('x'));
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
}
