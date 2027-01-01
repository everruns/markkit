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
//! - `fcb` (Firecrawl Blood, AGPL-3.0) is an optional external target: set
//!   `MARKKIT_FCB_BIN` (`just bench html_renderer --fcb PATH`) to a release
//!   binary; it is never vendored or built here. It converts the whole page
//!   (`fcb file PATH BASE --full-page`), like Markkit's default. Its per-call
//!   time is the in-process rule applied to its own `--repeat N` loop: each
//!   batch runs `--repeat N+1` and `--repeat 1` and keeps the difference / N,
//!   so process start, file read and output write cancel out.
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

/// Markkit renderers plus `fcb` when `MARKKIT_FCB_BIN` names a binary.
pub fn html_targets() -> Vec<&'static str> {
    let mut t = RENDERERS.to_vec();
    if fcb_bin().is_some() {
        t.push("fcb");
    }
    t
}

fn fcb_bin() -> Option<PathBuf> {
    std::env::var_os("MARKKIT_FCB_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
}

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
            if cx.target.label == "fcb" {
                return fcb_transcript(&path, bytes.len());
            }
            html_renderer_transcript(&bytes, &cx.target.label)
        }))
        .scorer(mira::scorer::succeeded())
        .scorer(mira::scorer::scorer(
            "same_markdown",
            |_s: &Sample, t: &Transcript| match t.metrics.get("same_markdown") {
                _ if t.metadata.get("engine").is_some_and(|e| e == "fcb") => {
                    Score::na("same_markdown", "other engine")
                }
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
        .targets(html_targets().into_iter().map(Target::cli))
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

/// Time `fcb file` on one page: see the module decisions.
pub fn fcb_transcript(path: &Path, input_bytes: usize) -> Transcript {
    let Some(bin) = fcb_bin() else {
        return Transcript::infra_error("MARKKIT_FCB_BIN is not a file");
    };
    let run = |repeat: u32| -> Result<(std::time::Duration, usize), String> {
        let start = std::time::Instant::now();
        let out = std::process::Command::new(&bin)
            .arg("file")
            .arg(path)
            .arg("https://example.com/")
            .arg("--full-page")
            .arg("--repeat")
            .arg(repeat.to_string())
            .env("FIRECRAWL_CLOUD", "off")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("cannot run fcb: {e}"))?;
        let took = start.elapsed();
        if !out.status.success() {
            return Err(format!("fcb exited with {}", out.status));
        }
        Ok((took, out.stdout.len()))
    };
    let (one, output_bytes) = match run(1) {
        Ok(v) => v,
        Err(e) => return Transcript::failed(e),
    };
    // Calibrate N from a 21-call run so one batch holds ~BATCH_TARGET of conversions.
    let calib = match run(21) {
        Ok((t, _)) => t.saturating_sub(one) / 20,
        Err(e) => return Transcript::failed(e),
    };
    let n = timing::batch_size(calib);
    let mut per_call = Vec::with_capacity(timing::BATCHES);
    for i in 0..timing::WARMUP + timing::BATCHES {
        let (many, base) = match (run(n + 1), run(1)) {
            (Ok((a, _)), Ok((b, _))) => (a, b),
            (Err(e), _) | (_, Err(e)) => return Transcript::failed(e),
        };
        if i >= timing::WARMUP {
            per_call.push(many.saturating_sub(base).as_secs_f64() * 1e3 / f64::from(n));
        }
    }
    let timed = timing::Timing {
        min_ms: per_call.iter().copied().fold(f64::INFINITY, f64::min),
        max_ms: per_call.iter().copied().fold(0.0, f64::max),
        median_ms: timing::median(per_call),
        batches: timing::BATCHES,
        batch_size: n,
    };
    let mut t = Transcript::response(String::new());
    timed.record(&mut t);
    t.record_metric("input_bytes", input_bytes as f64);
    t.record_metric("output_bytes", output_bytes as f64);
    t.metadata.insert("engine".into(), "fcb".into());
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
