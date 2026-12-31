//! html-renderer: time the default html5ever tree builder against
//! `HtmlRenderer::Auto` (one-pass streaming builder with tree fallback) on real
//! pages, and check both give the same Markdown.
//!
//! Decisions:
//! - Run through `scripts/bench.py run html-renderer` (`just bench html-renderer`),
//!   which points it at the WCXB pages from `just bench-setup` and saves the
//!   report under `benchmarks/results/html-renderer/`. Replaces an ad hoc script
//!   that lived outside the repo.
//! - Per page: batch size ~2 MB of input (5..=200 calls), best of 5 batches,
//!   so small pages are not dominated by timer noise.
//! - Same Markdown is a hard expectation (Auto must be invisible); mismatches
//!   are listed and make the run exit non-zero.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::Parser;
use markkit::{DocumentHint, HtmlRenderer, Markkit};
use serde::Serialize;

#[derive(Parser)]
#[command(name = "html-renderer", about = "Tree vs auto HTML renderer timing")]
struct Cli {
    /// Write the JSON report here
    #[arg(long)]
    json: Option<PathBuf>,
    /// Write the Markdown report here
    #[arg(long)]
    md: Option<PathBuf>,
    /// HTML files or directories (searched recursively for *.html)
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
}

#[derive(Serialize)]
struct Page {
    file: String,
    bytes: usize,
    tree_ms: f64,
    auto_ms: f64,
    speedup: f64,
    fast_path: bool,
    same_markdown: bool,
}

#[derive(Serialize)]
struct Report {
    pages: usize,
    fast_path: usize,
    same_markdown: usize,
    tree_total_ms: f64,
    auto_total_ms: f64,
    total_speedup: f64,
    geomean_speedup: f64,
    results: Vec<Page>,
}

fn collect(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if path.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .with_context(|| format!("read {}", path.display()))?
            .collect::<std::io::Result<_>>()?;
        entries.sort_by_key(|e| e.path());
        for entry in entries {
            collect(&entry.path(), out)?;
        }
    } else if path.extension().is_some_and(|e| e == "html") {
        out.push(path.to_path_buf());
    }
    Ok(())
}

fn time(m: &Markkit, bytes: &[u8]) -> (f64, Option<String>) {
    let hint = DocumentHint::file_name("page.html");
    let markdown = m
        .extract_document_sync(bytes, hint)
        .ok()
        .map(|e| e.markdown);
    let n = (2_000_000 / bytes.len().max(1)).clamp(5, 200) as u32;
    let mut best = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        for _ in 0..n {
            let _ = std::hint::black_box(m.extract_document_sync(bytes, hint));
        }
        best = best.min(start.elapsed().as_secs_f64() * 1e3 / f64::from(n));
    }
    (best, markdown)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let mut files = Vec::new();
    for input in &cli.inputs {
        collect(input, &mut files)?;
    }
    if files.is_empty() {
        bail!(
            "no .html files under {:?} (run `just bench-setup` for WCXB)",
            cli.inputs
        );
    }
    let tree = Markkit::builder().html_renderer(HtmlRenderer::Tree).build();
    let auto = Markkit::builder().html_renderer(HtmlRenderer::Auto).build();
    let streaming = Markkit::builder()
        .html_renderer(HtmlRenderer::Streaming)
        .build();
    let mut results = Vec::with_capacity(files.len());
    for file in &files {
        let bytes = std::fs::read(file).with_context(|| format!("read {}", file.display()))?;
        let (tree_ms, tree_md) = time(&tree, &bytes);
        let (auto_ms, auto_md) = time(&auto, &bytes);
        let fast_path = streaming
            .extract_document_sync(&bytes, DocumentHint::file_name("page.html"))
            .is_ok();
        results.push(Page {
            file: file
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            bytes: bytes.len(),
            tree_ms,
            auto_ms,
            speedup: tree_ms / auto_ms,
            fast_path,
            same_markdown: tree_md == auto_md,
        });
    }
    let tree_total_ms: f64 = results.iter().map(|p| p.tree_ms).sum();
    let auto_total_ms: f64 = results.iter().map(|p| p.auto_ms).sum();
    let geomean_speedup =
        (results.iter().map(|p| p.speedup.ln()).sum::<f64>() / results.len() as f64).exp();
    let report = Report {
        pages: results.len(),
        fast_path: results.iter().filter(|p| p.fast_path).count(),
        same_markdown: results.iter().filter(|p| p.same_markdown).count(),
        tree_total_ms,
        auto_total_ms,
        total_speedup: tree_total_ms / auto_total_ms,
        geomean_speedup,
        results,
    };
    let md = markdown(&report);
    print!("{md}");
    if let Some(path) = &cli.json {
        std::fs::write(path, serde_json::to_string_pretty(&report)? + "\n")?;
    }
    if let Some(path) = &cli.md {
        std::fs::write(path, &md)?;
    }
    let mismatches: Vec<_> = report
        .results
        .iter()
        .filter(|p| !p.same_markdown)
        .map(|p| p.file.as_str())
        .collect();
    if !mismatches.is_empty() {
        bail!(
            "auto renderer changed Markdown for: {}",
            mismatches.join(", ")
        );
    }
    Ok(())
}

fn markdown(r: &Report) -> String {
    let mut s = format!(
        "# HTML renderer: tree vs auto\n\n{} pages, {} on the streaming fast path, {} with identical Markdown.\n\n\
         | Renderer | Total ms |\n|---|---:|\n| tree (default) | {:.1} |\n| auto | {:.1} |\n\n\
         Speedup: {:.2}x total, {:.2}x geometric mean per page.\n\n\
         | Page | Bytes | Tree ms | Auto ms | Speedup | Fast path |\n|---|---:|---:|---:|---:|---|\n",
        r.pages,
        r.fast_path,
        r.same_markdown,
        r.tree_total_ms,
        r.auto_total_ms,
        r.total_speedup,
        r.geomean_speedup
    );
    for p in &r.results {
        s += &format!(
            "| {} | {} | {:.3} | {:.3} | {:.2} | {} |\n",
            p.file,
            p.bytes,
            p.tree_ms,
            p.auto_ms,
            p.speedup,
            if p.fast_path { "yes" } else { "no" }
        );
    }
    s
}
