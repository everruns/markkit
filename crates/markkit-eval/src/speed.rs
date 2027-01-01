//! Markkit speed evals: `native` (generated corpus) and `html_renderer`
//! (tree vs auto builder on WCXB pages).
//!
//! Decisions:
//! - Same mira shape as every other suite: cases are samples, engines or
//!   configurations are targets, time is transcript metrics
//!   ([`crate::timing`]), correctness is a scorer.
//! - `native` adds heap stats from one extra untimed pass under the counting
//!   allocator (`alloc`), so counting never enters the timed batches.
//! - `html_renderer` reads WCXB pages prepared by `just bench-setup` from
//!   `MARKKIT_WCXB_DIR` (default `target/public-benchmarks/wcxb`); without them
//!   the eval has no samples. The `auto` target must produce byte-identical
//!   Markdown to `tree` (scorer `same_markdown`).
//! - Cases run one at a time (`--max-concurrent 1`, set by `just bench`) because
//!   allocation windows are process-global.

use std::path::{Path, PathBuf};

use markkit::{DocumentHint, HtmlRenderer, Markkit};
use mira::subject::subject_fn;
use mira::{Eval, Sample, Score, Target, Transcript};

use crate::alloc;
use crate::native_cases;
use crate::timing;

pub fn native_eval() -> Eval {
    let mut b = Eval::new("native")
        .describe("End-to-end extraction speed and heap use on the generated corpus")
        .subject(subject_fn(|sample: Sample, _cx| async move {
            if let Some(t) = timing::debug_build_refused() {
                return t;
            }
            let Some(case) = native_cases::all()
                .into_iter()
                .find(|c| c.name == sample.id)
            else {
                return Transcript::infra_error("unknown native case");
            };
            native_transcript(&case)
        }))
        .scorer(mira::scorer::succeeded())
        .target(Target::cli("markkit"))
        .meta("timing", "inproc")
        .meta("headline", "time_ms")
        .max_turns(1);
    for case in native_cases::all() {
        b = b.add_sample(
            Sample::new(case.name, case.description)
                .tag(case.category)
                .meta("format", case.category)
                .meta("category", case.category)
                .meta("input_bytes", case.input_bytes()),
        );
    }
    b.build()
}

pub fn native_transcript(case: &native_cases::Case) -> Transcript {
    let mk = Markkit::builder().build();
    let mut output_bytes = 0;
    let timed = timing::time(|| case.run(&mk).map(|n| output_bytes = n));
    let timed = match timed {
        Ok(t) => t,
        Err(e) => return Transcript::failed(e),
    };
    let snap = alloc::Snapshot::start();
    let out = case.run(&mk);
    let heap = snap.finish();
    if let Err(e) = out {
        return Transcript::failed(e);
    }
    let mut t = Transcript::response(String::new());
    timed.record(&mut t);
    let input = case.input_bytes() as f64;
    t.record_metric("input_bytes", input);
    t.record_metric("output_bytes", output_bytes as f64);
    t.record_metric(
        "throughput_mib_s",
        input / (1024.0 * 1024.0) / (timed.median_ms / 1e3),
    );
    t.record_metric("allocations", heap.allocations as f64);
    t.record_metric("allocated_bytes", heap.allocated_bytes as f64);
    t.record_metric("peak_heap_bytes", heap.peak_bytes as f64);
    with_meta(t, case.category, case.category)
}

fn with_meta(mut t: Transcript, format: &str, category: &str) -> Transcript {
    t.metadata.insert("format".into(), format.into());
    t.metadata.insert("category".into(), category.into());
    t
}

pub const RENDERERS: [&str; 2] = ["tree", "auto"];

pub fn wcxb_dir() -> PathBuf {
    let dir = std::env::var_os("MARKKIT_WCXB_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/public-benchmarks/wcxb"),
        PathBuf::from,
    );
    dir.canonicalize().unwrap_or(dir)
}

/// `.html` files under `dir`, sorted, as (sample id, path).
pub fn wcxb_pages(dir: &Path) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "html") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, &mut files);
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let id = p
                .strip_prefix(dir)
                .unwrap_or(&p)
                .with_extension("")
                .to_string_lossy()
                .replace('\\', "/");
            (id, p)
        })
        .collect()
}

fn renderer(name: &str) -> Option<Markkit> {
    let r = match name {
        "tree" => HtmlRenderer::Tree,
        "auto" => HtmlRenderer::Auto,
        _ => return None,
    };
    Some(Markkit::builder().html_renderer(r).build())
}

pub fn html_renderer_eval() -> Eval {
    let mut b = Eval::new("html_renderer")
        .describe(
            "HTML tree builder vs the one-pass auto builder on WCXB pages; Markdown must match",
        )
        .subject(subject_fn(|sample: Sample, cx| async move {
            if let Some(t) = timing::debug_build_refused() {
                return t;
            }
            let Some(path) = sample
                .metadata
                .get("path")
                .and_then(|v| v.as_str())
                .map(PathBuf::from)
            else {
                return Transcript::infra_error("sample missing path");
            };
            let Ok(bytes) = std::fs::read(&path) else {
                return Transcript::infra_error("cannot read WCXB page (run just bench-setup)");
            };
            html_renderer_transcript(&bytes, &cx.target.label)
        }))
        .scorer(mira::scorer::succeeded())
        .scorer(mira::scorer::scorer(
            "same_markdown",
            |_s: &Sample, t: &Transcript| match t.metrics.get("same_markdown") {
                Some(v) => Score {
                    scorer: "same_markdown".into(),
                    value: *v,
                    pass: *v == 1.0,
                    na: false,
                    reason: if *v == 1.0 {
                        "identical to tree".into()
                    } else {
                        "Markdown differs from tree".into()
                    },
                },
                None => Score::na("same_markdown", "no output"),
            },
        ))
        .targets(RENDERERS.map(Target::cli))
        .meta("timing", "inproc")
        .meta("headline", "time_ms")
        .max_turns(1);
    for (id, path) in wcxb_pages(&wcxb_dir()) {
        b = b.add_sample(
            Sample::new(&id, "WCXB page")
                .tag("html")
                .meta("format", "html")
                .meta("path", path.to_string_lossy().into_owned()),
        );
    }
    b.build()
}

pub fn html_renderer_transcript(bytes: &[u8], target: &str) -> Transcript {
    let (Some(mk), Some(reference)) = (renderer(target), renderer("tree")) else {
        return Transcript::infra_error(format!("unknown renderer {target:?}"));
    };
    let hint = DocumentHint::file_name("page.html");
    let markdown = match mk.extract_document_sync(bytes, hint) {
        Ok(e) => e.markdown,
        Err(e) => return Transcript::failed(format!("extraction failed: {e}")),
    };
    let expected = reference
        .extract_document_sync(bytes, hint)
        .map(|e| e.markdown)
        .ok();
    let timed = match timing::time(|| mk.extract_document_sync(bytes, hint).map(|_| ())) {
        Ok(t) => t,
        Err(e) => return Transcript::failed(format!("extraction failed: {e}")),
    };
    let streamed = Markkit::builder()
        .html_renderer(HtmlRenderer::Streaming)
        .build()
        .extract_document_sync(bytes, hint)
        .is_ok();
    let mut t = Transcript::response(String::new());
    timed.record(&mut t);
    t.record_metric("input_bytes", bytes.len() as f64);
    t.record_metric("output_bytes", markdown.len() as f64);
    t.record_metric(
        "same_markdown",
        f64::from(u8::from(expected.as_deref() == Some(markdown.as_str()))),
    );
    t.record_metric("fast_path", f64::from(u8::from(streamed)));
    with_meta(t, "html", "html")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_native_case_runs_once_without_errors() {
        let mk = Markkit::builder().build();
        for case in native_cases::all() {
            let out = case.run(&mk);
            assert!(out.is_ok(), "{}: {:?}", case.name, out);
            if case.category != "detect" {
                assert!(out.unwrap() > 0, "{} produced no output", case.name);
            }
        }
    }

    #[test]
    fn native_case_names_are_unique_and_categories_known() {
        let all = native_cases::all();
        let mut names: Vec<_> = all.iter().map(|c| c.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all.len());
        assert!(
            all.iter()
                .all(|c| native_cases::CATEGORIES.contains(&c.category))
        );
    }

    #[test]
    fn native_eval_lists_every_case() {
        assert_eq!(
            native_eval().dataset.samples.len(),
            native_cases::all().len()
        );
    }

    #[test]
    fn wcxb_pages_walks_html_only_sorted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("dev")).unwrap();
        std::fs::write(dir.path().join("dev/b.html"), "<p>b</p>").unwrap();
        std::fs::write(dir.path().join("dev/a.html"), "<p>a</p>").unwrap();
        std::fs::write(dir.path().join("dev/a.json"), "{}").unwrap();
        let ids: Vec<_> = wcxb_pages(dir.path())
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, ["dev/a", "dev/b"]);
        assert!(wcxb_pages(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn unknown_renderer_is_infra_error() {
        assert!(html_renderer_transcript(b"<p>x</p>", "nope").errored_infra());
    }
}
