//! PDF link annotations → Markdown links, and outline (bookmarks) → headings.
//! Includes negative/security cases: unsafe schemes, non-URI actions,
//! malformed geometry, cyclic outlines and node limits.
#![cfg(feature = "pdf")]
mod common;
use common::*;
use markkit::{DocumentHint, Error, Limits, Markkit};

/// Objects: 1 catalog (+ `cat`), 2 pages, 3 font, then (page + extra, content)
/// pairs from object 4, then `extra` from `4 + 2 * pages.len()`.
fn doc(pages: &[(&str, &str)], cat: &str, extra: &[&str]) -> Vec<u8> {
    let n = pages.len();
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    let mut objs = vec![
        format!("<< /Type /Catalog /Pages 2 0 R {cat} >>").into_bytes(),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")).into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    for (i, (content, page)) in pages.iter().enumerate() {
        objs.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R {page} >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        objs.push(pdf_stream("", content.as_bytes()));
    }
    objs.extend(extra.iter().map(|e| e.as_bytes().to_vec()));
    pdf_bytes(&objs)
}

fn md(bytes: &[u8]) -> String {
    run(&Markkit::builder().build(), bytes).unwrap().markdown
}
fn run(m: &Markkit, bytes: &[u8]) -> markkit::Result<markkit::Extraction> {
    m.extract_document_sync(bytes, DocumentHint::default())
}

/// "example site" spans x ≈ 93.7..150 at baseline 700 (Helvetica 10pt).
const LINE: &str = "BT /F1 10 Tf 72 700 Td (Visit example site now) Tj ET";
const RECT: &str = "/Rect [90 695 152 712]";

fn link(annot: &str) -> Vec<u8> {
    doc(&[(LINE, "/Annots [6 0 R]")], "", &[annot])
}

#[test]
fn uri_link_annotation_becomes_markdown_link() {
    let pdf = link(&format!(
        "<< /Type /Annot /Subtype /Link {RECT} /A << /S /URI /URI (https://example.com/a) >> >>"
    ));
    assert_eq!(
        md(&pdf),
        "Visit [example site](https://example.com/a) now\n"
    );
}

#[test]
fn inline_annotation_dicts_and_mailto_are_supported() {
    let pdf = doc(
        &[(
            LINE,
            &format!(
                "/Annots [<< /Subtype /Link {RECT} /A << /S /URI /URI (mailto:a@example.com) >> >>]"
            ),
        )],
        "",
        &[],
    );
    assert_eq!(md(&pdf), "Visit [example site](mailto:a@example.com) now\n");
}

#[test]
fn quadpoints_narrow_the_link_to_listed_quads() {
    // Rect covers the whole line; the single quad covers only "site".
    let pdf = link(
        "<< /Subtype /Link /Rect [60 690 300 715] /QuadPoints [140 712 152 712 140 695 152 695] /A << /S /URI /URI (https://example.com/) >> >>",
    );
    assert_eq!(md(&pdf), "Visit example [site](https://example.com/) now\n");
}

#[test]
fn link_split_across_wrapped_lines_stays_one_link() {
    let content = "BT /F1 10 Tf 72 700 Td (Read the full) Tj ET\nBT /F1 10 Tf 72 688 Td (release notes today) Tj ET";
    let pdf = doc(
        &[(
            content,
            "/Annots [<< /Subtype /Link /QuadPoints [110 709 140 709 110 697 140 697 72 697 125 697 72 685 125 685] /A << /S /URI /URI (https://example.com/notes) >> >>]",
        )],
        "",
        &[],
    );
    assert_eq!(
        md(&pdf),
        "Read the [full release notes](https://example.com/notes) today\n"
    );
}

#[test]
fn unsafe_and_non_uri_actions_leave_text_plain() {
    for action in [
        "/S /URI /URI (javascript:alert\\(1\\))",
        "/S /URI /URI (JaVaScRiPt:alert\\(1\\))",
        "/S /URI /URI (file:///etc/passwd)",
        "/S /URI /URI (data:text/html,x)",
        "/S /URI /URI (relative/path)",
        "/S /URI /URI (https://exa\\nmple.com)",
        "/S /URI",
        "/S /GoTo /D [4 0 R /Fit]",
        "/S /GoToR /F (other.pdf) /D [0 /Fit]",
        "/S /Launch /F (calc.exe)",
        "/S /JavaScript /JS (app.alert\\(1\\))",
        "/S /Named /N /NextPage",
    ] {
        let pdf = link(&format!("<< /Subtype /Link {RECT} /A << {action} >> >>"));
        assert_eq!(md(&pdf), "Visit example site now\n", "{action}");
    }
}

#[test]
fn malformed_annotations_are_ignored() {
    for annot in [
        "<< /Subtype /Link /A << /S /URI /URI (https://e.com/) >> >>",
        "<< /Subtype /Link /Rect [90 695 152] /A << /S /URI /URI (https://e.com/) >> >>",
        "<< /Subtype /Link /Rect (x) /A << /S /URI /URI (https://e.com/) >> >>",
        "<< /Subtype /Link /Rect [90 695 90 695] /A << /S /URI /URI (https://e.com/) >> >>",
        "<< /Subtype /Link /Rect [1e39 1e39 -1e39 -1e39] /A << /S /URI /URI (https://e.com/) >> >>",
        "<< /Subtype /Link /Rect [500 500 600 600] /A << /S /URI /URI (https://e.com/) >> >>",
        "<< /Subtype /Text /Rect [90 695 152 712] /A << /S /URI /URI (https://e.com/) >> >>",
        "<< /Subtype /Link /Rect [90 695 152 712] /A (not a dict) >>",
        "(not a dict)",
    ] {
        assert_eq!(md(&link(annot)), "Visit example site now\n", "{annot}");
    }
    // Odd QuadPoints length falls back to /Rect.
    let pdf = link(&format!(
        "<< /Subtype /Link {RECT} /QuadPoints [1 2 3] /A << /S /URI /URI (https://e.com/) >> >>"
    ));
    assert_eq!(md(&pdf), "Visit [example site](https://e.com/) now\n");
}

#[test]
fn link_text_markdown_is_escaped_and_url_is_kept_as_destination() {
    let pdf = doc(
        &[(
            "BT /F1 10 Tf 72 700 Td (See [x] here) Tj ET",
            "/Annots [<< /Subtype /Link /Rect [60 690 300 715] /A << /S /URI /URI (https://e.com/a_\\(b\\)) >> >>]",
        )],
        "",
        &[],
    );
    let out = md(&pdf);
    assert!(out.starts_with("[See \\[x\\] here]("), "{out}");
    assert!(out.contains("https://e.com/a_"), "{out}");
}

#[test]
fn annotation_count_is_bounded_by_max_nodes() {
    let annots = format!(
        "/Annots [{}]",
        "<< /Subtype /Link /Rect [0 0 1 1] /A << /S /URI /URI (https://e.com/) >> >> ".repeat(2000)
    );
    let pdf = doc(&[(LINE, &annots)], "", &[]);
    let m = Markkit::builder()
        .limits(Limits::default().max_nodes(500))
        .build();
    assert!(matches!(run(&m, &pdf), Err(Error::ResourceLimit(_))));
}

// ─── Outline ────────────────────────────────────────────────────────

const BODY: &str = "BT /F1 10 Tf 72 700 Td (Introduction) Tj ET\nBT /F1 10 Tf 72 686 Td (Body text follows here.) Tj ET";

#[test]
fn without_outline_body_sized_title_joins_paragraph() {
    assert_eq!(
        md(&doc(&[(BODY, "")], "", &[])),
        "Introduction Body text follows here.\n"
    );
}

#[test]
fn outline_title_marks_heading_on_destination_page() {
    let pdf = doc(
        &[(BODY, "")],
        "/Outlines 6 0 R",
        &[
            "<< /Type /Outlines /First 7 0 R /Last 7 0 R /Count 1 >>",
            "<< /Title (Introduction) /Parent 6 0 R /Dest [4 0 R /XYZ 0 792 0] >>",
        ],
    );
    assert_eq!(md(&pdf), "# Introduction\n\nBody text follows here.\n");
}

#[test]
fn nested_outline_levels_and_goto_actions() {
    let content = "BT /F1 10 Tf 72 700 Td (Chapter One) Tj ET\nBT /F1 10 Tf 72 686 Td (Intro text.) Tj ET\nBT /F1 10 Tf 72 640 Td (Details) Tj ET\nBT /F1 10 Tf 72 626 Td (More text.) Tj ET";
    let pdf = doc(
        &[(content, "")],
        "/Outlines 6 0 R",
        &[
            "<< /First 7 0 R /Last 7 0 R >>",
            "<< /Title (Chapter  one) /Parent 6 0 R /A << /S /GoTo /D [4 0 R /Fit] >> /First 8 0 R /Last 8 0 R >>",
            "<< /Title (Details) /Parent 7 0 R /Dest [4 0 R /Fit] >>",
        ],
    );
    assert_eq!(
        md(&pdf),
        "# Chapter One\n\nIntro text.\n\n## Details\n\nMore text.\n"
    );
}

#[test]
fn named_destinations_resolve_through_dests_dict_and_name_tree() {
    let outline = [
        "<< /First 7 0 R /Last 8 0 R >>",
        "<< /Title (Introduction) /Parent 6 0 R /Dest /intro /Next 8 0 R >>",
        "<< /Title (Missing) /Parent 6 0 R /Dest (nowhere) >>",
    ];
    let dict = doc(
        &[(BODY, "")],
        "/Outlines 6 0 R /Dests << /intro [4 0 R /Fit] >>",
        &outline,
    );
    assert_eq!(md(&dict), "# Introduction\n\nBody text follows here.\n");

    let outline = [
        "<< /First 7 0 R /Last 7 0 R >>",
        "<< /Title (Introduction) /Parent 6 0 R /Dest (intro) >>",
        "<< /Kids [9 0 R] >>",
        "<< /Names [(intro) << /D [4 0 R /Fit] >>] >>",
    ];
    let tree = doc(
        &[(BODY, "")],
        "/Outlines 6 0 R /Names << /Dests 8 0 R >>",
        &outline,
    );
    assert_eq!(md(&tree), "# Introduction\n\nBody text follows here.\n");
}

#[test]
fn outline_only_affects_its_destination_page() {
    // Page 1 is a table of contents naming the same title; only page 2 matches.
    let toc =
        "BT /F1 10 Tf 72 700 Td (Introduction) Tj ET\nBT /F1 10 Tf 72 686 Td (Appendix) Tj ET";
    let pdf = doc(
        &[(toc, ""), (BODY, "")],
        "/Outlines 8 0 R",
        &[
            "<< /First 9 0 R /Last 9 0 R >>",
            "<< /Title (Introduction) /Parent 8 0 R /Dest [6 0 R /Fit] >>",
        ],
    );
    assert_eq!(
        md(&pdf),
        "Introduction Appendix\n\n# Introduction\n\nBody text follows here.\n"
    );
}

#[test]
fn cyclic_outline_terminates() {
    let pdf = doc(
        &[(BODY, "")],
        "/Outlines 6 0 R",
        &[
            // Next loops 7 → 8 → 7; First loops back to the root and itself.
            "<< /First 7 0 R >>",
            "<< /Title (Introduction) /Dest [4 0 R /Fit] /Next 8 0 R /First 6 0 R >>",
            "<< /Title (Other) /Dest [4 0 R /Fit] /Next 7 0 R /First 8 0 R >>",
        ],
    );
    assert_eq!(md(&pdf), "# Introduction\n\nBody text follows here.\n");
}

#[test]
fn malformed_outlines_are_ignored() {
    for (cat, extra) in [
        ("/Outlines 6 0 R", "(not a dict)"),
        ("/Outlines 6 0 R", "<< /First (x) >>"),
        (
            "/Outlines 6 0 R",
            "<< /First << /Title (Introduction) >> >>",
        ),
        (
            "/Outlines 6 0 R",
            "<< /First << /Title (Introduction) /Dest [99 0 R /Fit] >> >>",
        ),
        (
            "/Outlines 6 0 R",
            "<< /First << /Title (Introduction) /Dest [0 /Fit] >> >>",
        ),
        (
            "/Outlines 6 0 R",
            "<< /First << /Title 42 /Dest [4 0 R /Fit] >> >>",
        ),
        (
            "/Outlines 6 0 R /Names << /Dests << /Kids [6 0 R] >> >>",
            "<< /First << /Title (Introduction) /Dest (loop) >> /Kids [6 0 R] >>",
        ),
    ] {
        assert_eq!(
            md(&doc(&[(BODY, "")], cat, &[extra])),
            "Introduction Body text follows here.\n",
            "{extra}"
        );
    }
}

#[test]
fn outline_depth_is_bounded_by_max_nesting_depth() {
    // A 40-deep chain of First links; entries past the depth limit are skipped.
    let depth = 40;
    let mut extra = vec!["<< /First 7 0 R >>".to_string()];
    for i in 0..depth {
        let id = 7 + i;
        let child = if i + 1 < depth {
            format!("/First {} 0 R", id + 1)
        } else {
            String::new()
        };
        let title = if i + 1 == depth {
            "Introduction".to_string()
        } else {
            format!("L{i}")
        };
        extra.push(format!("<< /Title ({title}) /Dest [4 0 R /Fit] {child} >>"));
    }
    let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
    let pdf = doc(&[(BODY, "")], "/Outlines 6 0 R", &extra);
    let m = Markkit::builder()
        .limits(Limits::default().max_nesting_depth(8))
        .build();
    assert_eq!(
        run(&m, &pdf).unwrap().markdown,
        "Introduction Body text follows here.\n"
    );
}

#[test]
fn outline_size_is_bounded_by_max_nodes() {
    let n = 3000;
    let mut extra = vec![format!("<< /First 7 0 R /Last {} 0 R >>", 6 + n)];
    for i in 0..n {
        let next = if i + 1 < n {
            format!("/Next {} 0 R", 8 + i)
        } else {
            String::new()
        };
        extra.push(format!("<< /Title (T{i}) /Dest [4 0 R /Fit] {next} >>"));
    }
    let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
    let pdf = doc(&[(BODY, "")], "/Outlines 6 0 R", &extra);
    let m = Markkit::builder()
        .limits(Limits::default().max_nodes(1000))
        .build();
    assert!(matches!(run(&m, &pdf), Err(Error::ResourceLimit(_))));
}
