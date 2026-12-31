//! Retrieval chunks (`chunk_words`) and running header/footer removal.

#![cfg(all(feature = "html", feature = "markdown"))]

mod common;

use markkit::chunk::{Chunk, MAX_CHUNK_WORDS, chunk_document};
use markkit::ir::{Document, Node};
use markkit::{DocumentHint, Error, Limits, Markkit};

fn chunks_of(md: &str, words: usize) -> Vec<Chunk> {
    Markkit::builder()
        .chunk_words(words)
        .build()
        .extract_document_sync(md.as_bytes(), DocumentHint::file_name("a.md"))
        .unwrap()
        .chunks
}

fn html_chunks(html: &str, words: usize) -> Vec<Chunk> {
    Markkit::builder()
        .chunk_words(words)
        .build()
        .extract_document_sync(html.as_bytes(), DocumentHint::content_type("text/html"))
        .unwrap()
        .chunks
}

/// Invariants every chunk list must hold.
fn check(chunks: &[Chunk], max: usize) {
    let mut ids = std::collections::HashSet::new();
    for (i, c) in chunks.iter().enumerate() {
        assert_eq!(c.index, i);
        assert!(ids.insert(c.id.clone()), "duplicate id {}", c.id);
        assert!(!c.text.trim().is_empty(), "empty chunk {i}");
        assert!(!c.text.ends_with('\n'));
        assert!(
            c.words <= max || c.oversize,
            "chunk {i} has {} words > {max}: {:?}",
            c.words,
            c.text
        );
    }
}

fn words(n: usize, w: &str) -> String {
    (0..n)
        .map(|i| format!("{w}{i}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn off_by_default() {
    let e = Markkit::builder()
        .build()
        .extract_document_sync(b"# A\n\ntext\n", DocumentHint::file_name("a.md"))
        .unwrap();
    assert!(e.chunks.is_empty());
    let json = serde_json::to_value(&e).unwrap();
    assert!(json.get("chunks").is_none());
}

#[test]
fn headings_open_chunks_and_set_heading_path() {
    let md = "# Guide\n\nIntro text.\n\n## Install\n\nRun it.\n\n### Linux\n\nUse apt.\n\n## Usage\n\nCall it.\n";
    let c = chunks_of(md, 100);
    check(&c, 100);
    let texts: Vec<_> = c.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "# Guide\n\nIntro text.",
            "## Install\n\nRun it.",
            "### Linux\n\nUse apt.",
            "## Usage\n\nCall it."
        ]
    );
    assert_eq!(c[0].headings, ["Guide"]);
    assert_eq!(c[2].headings, ["Guide", "Install", "Linux"]);
    assert_eq!(c[3].headings, ["Guide", "Usage"]);
    assert_eq!(c[1].words, 3); // `##` is not a word
}

#[test]
fn consecutive_headings_stay_together() {
    let c = chunks_of("# A\n\n## B\n\nbody\n", 50);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].text, "# A\n\n## B\n\nbody");
    assert_eq!(c[0].headings, ["A", "B"]);
}

#[test]
fn paragraphs_pack_up_to_budget() {
    let md = format!(
        "{}\n\n{}\n\n{}\n",
        words(4, "a"),
        words(4, "b"),
        words(4, "c")
    );
    let c = chunks_of(&md, 8);
    check(&c, 8);
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].words, 8);
    assert!(c[1].text.starts_with("c0"));
}

#[test]
fn long_paragraph_splits_by_words() {
    let c = chunks_of(&format!("{}\n", words(25, "w")), 10);
    check(&c, 10);
    assert_eq!(c.iter().map(|c| c.words).collect::<Vec<_>>(), [10, 10, 5]);
    assert!(!c[0].continued);
    assert!(c[1].continued && c[2].continued);
    assert!(c.iter().all(|c| !c.oversize));
}

#[test]
fn table_splits_by_rows_repeating_header() {
    let mut md = String::from("| Name | Value |\n|---|---|\n");
    for i in 0..10 {
        md.push_str(&format!("| row{i} | v{i} |\n"));
    }
    let c = chunks_of(&md, 8);
    check(&c, 8);
    assert!(c.len() > 1);
    for chunk in &c {
        assert!(chunk.text.starts_with("| Name | Value |"), "{}", chunk.text);
    }
    let all: String = c.iter().map(|c| c.text.as_str()).collect();
    for i in 0..10 {
        assert!(all.contains(&format!("row{i}")));
    }
}

#[test]
fn ordered_list_split_keeps_numbering() {
    let md: String = (1..=6)
        .map(|i| format!("{i}. {}\n", words(3, "x")))
        .collect();
    let c = chunks_of(&md, 7);
    check(&c, 7);
    assert_eq!(c.len(), 3);
    assert!(c[1].text.starts_with("3. "), "{}", c[1].text);
    assert!(c[2].text.starts_with("5. "), "{}", c[2].text);
}

#[test]
fn code_block_split_is_refenced() {
    let code: String = (0..12).map(|i| format!("let v{i} = {i};\n")).collect();
    let c = chunks_of(&format!("```rust\n{code}```\n"), 12);
    check(&c, 12);
    assert!(c.len() > 1);
    for chunk in &c {
        assert!(chunk.text.starts_with("```rust\n"), "{}", chunk.text);
        assert!(chunk.text.ends_with("```"));
    }
}

#[test]
fn single_atom_over_budget_is_flagged_oversize() {
    let c = chunks_of(&format!("# {}\n\nbody\n", words(12, "h")), 5);
    assert!(c[0].oversize);
    assert!(c[0].text.starts_with("# h0"));
}

#[test]
fn cjk_counts_per_character() {
    let text = "中文文本没有空格分隔".repeat(3); // 30 ideographs
    let c = html_chunks(&format!("<p>{text}</p>"), 10);
    check(&c, 10);
    assert_eq!(c.len(), 3);
    assert_eq!(c.iter().map(|c| c.text.as_str()).collect::<String>(), text);
}

#[test]
fn ids_are_stable_content_addressed_and_unique() {
    let md = "same\n\n---\n\nsame\n\n# B\n\nother\n";
    let a = chunks_of(md, 50);
    let b = chunks_of(md, 50);
    assert_eq!(a, b);
    assert_eq!(a[0].text, a[1].text);
    assert_eq!(a[1].id, format!("{}-2", a[0].id));
    assert_eq!(a[0].id.len(), 16);
    assert!(a[0].id.chars().all(|c| c.is_ascii_hexdigit()));

    // Editing one section leaves other chunk IDs unchanged.
    let edited = chunks_of("same\n\n---\n\nsame\n\n# B\n\nchanged\n", 50);
    assert_eq!(edited[0].id, a[0].id);
    assert_eq!(edited[1].id, a[1].id);
    assert_ne!(edited[2].id, a[2].id);
}

#[test]
fn budget_is_clamped() {
    let c = chunks_of(&format!("{}\n", words(20, "z")), usize::MAX);
    assert_eq!(c.len(), 1);
    let doc = Document::new(vec![Node::paragraph(vec![Node::Text(words(3, "q"))])]);
    // 0 clamps to 1 word per chunk.
    assert_eq!(chunk_document(&doc, 0).len(), 3);
    assert_eq!(MAX_CHUNK_WORDS, 8192);
}

#[test]
fn json_shape() {
    let c = chunks_of("# T\n\nhello world\n", 10);
    let v = serde_json::to_value(&c[0]).unwrap();
    assert_eq!(v["text"], "# T\n\nhello world");
    assert_eq!(v["words"], 3);
    assert_eq!(v["index"], 0);
    assert_eq!(v["headings"][0], "T");
    assert!(v.get("page").is_none());
    assert!(v.get("oversize").is_none());
    assert!(v.get("continued").is_none());
}

// Security / limits (threat model T2, invariant S22).

#[test]
fn chunks_share_max_output_size_with_markdown() {
    let md = format!("{}\n", words(400, "word"));
    let len = Markkit::builder()
        .build()
        .extract_document_sync(md.as_bytes(), DocumentHint::file_name("a.md"))
        .unwrap()
        .markdown
        .len();
    // Markdown alone fits; Markdown plus chunks does not.
    let m = Markkit::builder()
        .limits(Limits::default().max_output_size(len + 100))
        .chunk_words(50)
        .build();
    let err = m
        .extract_document_sync(md.as_bytes(), DocumentHint::file_name("a.md"))
        .unwrap_err();
    assert!(
        matches!(&err, Error::ResourceLimit(l) if l.kind == markkit::LimitKind::MaxOutputSize),
        "{err:?}"
    );
    // Enough room for both.
    let m = Markkit::builder()
        .limits(Limits::default().max_output_size(len * 3))
        .chunk_words(50)
        .build();
    assert!(
        !m.extract_document_sync(md.as_bytes(), DocumentHint::file_name("a.md"))
            .unwrap()
            .chunks
            .is_empty()
    );
}

#[test]
fn single_giant_token_does_not_blow_up() {
    // One 200 KB "word": cannot be split, stays one chunk.
    let token = "x".repeat(200_000);
    let c = html_chunks(&format!("<p>{token}</p>"), 1);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].words, 1);
}

#[test]
fn many_tiny_blocks_stay_linear() {
    let html: String = (0..20_000).map(|i| format!("<p>p{i}</p>")).collect();
    let start = std::time::Instant::now();
    let c = html_chunks(&html, 64);
    check(&c, 64);
    assert_eq!(c.len(), 20_000usize.div_ceil(64));
    assert!(start.elapsed().as_secs() < 20);
}

#[test]
fn hostile_markdown_holds_invariants() {
    let samples = [
        "| a |\n|---|\n".to_string() + &"| x y z |\n".repeat(50),
        "> ".to_string() + &words(300, "q"),
        "- ".to_string() + &words(200, "l") + "\n- b\n",
        "```\n".to_string() + &"a b c\n".repeat(100) + "```\n",
        "$$\n".to_string() + &words(50, "m") + "\n$$\n",
        "Term\n: ".to_string() + &words(80, "d"),
        "[^1]\n\n[^1]: ".to_string() + &words(90, "f"),
        "#\n\n#\n\n---\n\n---\n".to_string(),
    ];
    for s in &samples {
        for max in [1, 3, 16] {
            check(&chunks_of(s, max), max);
        }
    }
}

// Paged formats: page numbers and running header/footer removal.

#[cfg(feature = "pptx")]
mod pptx {
    use super::*;
    use common::*;

    fn deck() -> Vec<u8> {
        let slides = (1..=4)
            .map(|i| {
                PSlide::new(
                    p_shape(Some("title"), &a_para(&format!("Topic {i}")))
                        + &p_shape(Some(""), &a_para(&format!("Body of slide {i}.")))
                        + &p_shape(Some("ftr"), &a_para("ACME Confidential"))
                        + &p_shape(Some("sldNum"), &a_para(&i.to_string())),
                )
            })
            .collect::<Vec<_>>();
        pptx(&slides)
    }

    #[test]
    fn chunks_carry_slide_numbers_without_leaking_sources() {
        let m = Markkit::builder().chunk_words(100).build();
        let e = m
            .extract_document_sync(&deck(), DocumentHint::default())
            .unwrap();
        let pages: Vec<_> = e.chunks.iter().map(|c| c.page).collect();
        assert_eq!(pages, [Some(1), Some(2), Some(3), Some(4)]);
        // Forced provenance stays internal.
        let p = m
            .parse_document_sync(&deck(), DocumentHint::default())
            .unwrap();
        let mut any = false;
        p.document.visit(&mut |n| any |= n.source().is_some());
        assert!(!any);
    }

    #[test]
    fn repeated_footers_and_slide_numbers_are_removed() {
        let keep = Markkit::builder()
            .build()
            .extract_document_sync(&deck(), DocumentHint::default())
            .unwrap();
        assert_eq!(keep.markdown.matches("ACME Confidential").count(), 4);
        let e = Markkit::builder()
            .remove_repeated_headers(true)
            .chunk_words(100)
            .build()
            .extract_document_sync(&deck(), DocumentHint::default())
            .unwrap();
        assert!(!e.markdown.contains("ACME Confidential"), "{}", e.markdown);
        assert!(!e.markdown.contains("\n\n3\n"), "{}", e.markdown);
        assert!(e.markdown.contains("Body of slide 3."));
        assert!(e.chunks.iter().all(|c| !c.text.contains("ACME")));
    }

    #[test]
    fn two_slides_are_not_enough_evidence() {
        let slides = (1..=2)
            .map(|i| {
                PSlide::new(
                    p_shape(Some(""), &a_para(&format!("Body {i}")))
                        + &p_shape(Some("ftr"), &a_para("ACME Confidential")),
                )
            })
            .collect::<Vec<_>>();
        let e = Markkit::builder()
            .remove_repeated_headers(true)
            .build()
            .extract_document_sync(&pptx(&slides), DocumentHint::default())
            .unwrap();
        assert_eq!(e.markdown.matches("ACME Confidential").count(), 2);
    }
}

/// No raw HTML in any chunk, read by a CommonMark parser (S17 per chunk).
fn assert_no_html(chunks: &[Chunk]) {
    use pulldown_cmark::{Event, Options, Parser};
    for c in chunks {
        for ev in Parser::new_ext(&c.text, Options::ENABLE_TABLES) {
            if let Event::Html(h) | Event::InlineHtml(h) = ev {
                panic!("raw HTML {h:?} in chunk {:?}", c.text);
            }
        }
    }
}

#[test]
fn security_split_pieces_keep_output_escaping() {
    // Inline code holding markup, and text that would form structure when a
    // split puts it at a line start.
    let html = format!(
        "<p>{} <code>&lt;script&gt;alert(1)&lt;/script&gt; x y</code> # not heading 1. not list &lt;b&gt; {}</p>",
        words(6, "a"),
        words(6, "b")
    );
    for max in 1..=9 {
        let c = html_chunks(&html, max);
        check(&c, max);
        assert_no_html(&c);
        for chunk in &c {
            assert!(!chunk.text.starts_with("# "), "{:?}", chunk.text);
            assert!(!chunk.text.starts_with("1. "), "{:?}", chunk.text);
        }
    }
    // Code inside a quote: pieces stay fenced.
    let html = format!(
        "<blockquote><p>{}</p><pre><code>&lt;script&gt;x&lt;/script&gt;\n{}</code></pre><p>{}</p></blockquote>",
        words(5, "q"),
        "line here\n".repeat(6),
        words(5, "r")
    );
    for max in 1..=8 {
        let c = html_chunks(&html, max);
        check(&c, max);
        assert_no_html(&c);
    }
}

#[test]
fn split_paragraph_keeps_emphasis_and_links() {
    let html = format!(
        "<p><strong>{}</strong> <a href=\"https://x.test/\">{}</a></p>",
        words(4, "s"),
        words(4, "l")
    );
    let c = html_chunks(&html, 2);
    check(&c, 2);
    let texts: Vec<_> = c.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "**s0 s1**",
            "**s2 s3**",
            "[l0 l1](https://x.test/)",
            "[l2 l3](https://x.test/)"
        ]
    );
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

    #[test]
    fn prop_markdown_chunks_hold_invariants(
        md in "([#>*`|\\-_~\\[\\]()<>!$ 1.a-zA-Z中文\n]{0,40}\n){0,12}",
        max in 1usize..12,
    ) {
        let c = chunks_of(&md, max);
        check(&c, max);
        assert_no_html(&c);
    }
}
