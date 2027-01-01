---
type: Playbook
title: Performance Results
description: Benchmark suites, the `just bench` runner, committed results layout and naming, metrics, and run contract.
tags:
  - markkit
  - benchmarks
  - performance
---

# Performance Results

## Status
Implemented

Every benchmark, speed or quality, Markkit-only or head-to-head, is a suite in
one registry (`SUITES` in `scripts/bench.py`), runs through one entry point and
files its report in one layout. Catalog, latest run per suite and the summary
chart: `benchmarks/README.md`.

## Standard

- **Run**: `just bench` lists suites; `just bench SUITE [args]` runs one.
  `--label NAME` and `--no-save` belong to the runner wherever they appear;
  every other argument goes to the harness. `just bench-setup` prepares the
  scorer venv, Mira and public corpora (once per checkout/scope).
- **Results**: `benchmarks/results/<suite>/<YYYY-MM-DD>[-<moniker>][-<label>].<ext>`.
  Speed suites carry the machine moniker (`<host>-<os>-<arch>`, sanitized to
  `[a-z0-9._-]`) because timings compare only on one machine. A same-day name
  clash gets `-2`; an unlabelled run sorts before labelled re-runs that day.
- **Provenance**: the runner prepends a `run` block to each JSON report: suite,
  kind, date, command, git revision, dirty flag, machine (moniker, OS, arch,
  CPUs). Harness-specific provenance stays in the report as before.
- **Scratch**: harnesses write into `target/bench/<suite>/<timestamp>/`; only the
  runner copies into `benchmarks/results/`. Mira run folders live in
  `target/mira-runs/` (`mira.toml`).
- **Chart**: `just bench-chart` renders `benchmarks/summary.{svg,png,md}` from the
  latest `agentdocbench` (prefers a `blood` run) and `wasm-speed` results: quality index
  and Wasm time per format for Markkit, anydoc and Blood AnyDoc. One static image
  on purpose; it is the picture to share.
- **Catalog**: `just bench-catalog` regenerates the suite table in
  `benchmarks/README.md`; `scripts/tests/test_bench.py` fails when it is stale.
- **New benchmark**: add a `Suite` (name, kind, compares, corpus, cadence,
  steps, collect, machine), run it once, commit the result and catalog. No new
  recipes, no output folders elsewhere, no out-of-tree timing scripts.

## Suites

| Suite | Kind | Harness |
|-------|------|---------|
| `native` | speed | `markkit-bench` (`crates/markkit-bench`): end-to-end per case, latency, ops/s, throughput, heap allocations |
| `criterion` | speed | `crates/markkit/benches/extraction.rs`, not saved (`target/criterion/`) |
| `html-renderer` | speed | `markkit-bench --bin html-renderer`: tree vs `HtmlRenderer::Auto` on WCXB pages, best of 5 batches, fails if Markdown differs |
| `public` | quality+speed | `benchmarks/study/run.py`: CI regression gate over the `wcxb` + `agentdocbench` evals, Markkit only (see [Evaluation Harness](eval.md)) |
| `wcxb`, `agentdocbench` | quality+speed | mira evals in `benchmarks/study/study.py`; engines (Markkit, anydoc, Blood AnyDoc) are targets |
| `extract`, `pdf`, `qa` | quality | mira studies in `markkit-eval` |
| `pdf-rtl` | quality | `scripts/rtl_corpus.py` known-answer set |
| `ocr`, `ocr-engines` | quality+speed | `scripts/ocr_verify.py` (adoption gate), `scripts/compare_pdf_ocr.py` |
| `wasm-speed` | speed | `scripts/compare_blood_anydoc.mjs`: Wasm Markkit Oz/O3 vs Blood AnyDoc vs anydoc, Blood's method |

The rest of this page defines the `native` suite's metrics and corpus.

committed) |

## Metrics (per case)

| Field | Meaning |
|-------|---------|
| `mean_ns`, `median_ns`, `stddev_ns`, `min_ns`, `max_ns`, `times_ns` | Wall time of timed iterations (after warmup) |
| `ops_per_sec` | `1 / mean` |
| `throughput_mib_s` | Input bytes / mean. Office inputs are compressed, so MiB/s is lower than for HTML |
| `allocations`, `allocated_bytes` | Heap allocations and bytes requested in one operation (realloc counts as one) |
| `peak_heap_bytes` | Peak live heap above the pre-call level in one operation |
| `input_bytes`, `output_bytes` | Input size, Markdown size |
| `errors`, `error_messages` | Failed operations; a run with errors exits non-zero |

Report-level: system info (moniker, OS, arch, CPUs, markkit version, git
commit, build profile), iterations, warmup, `peak_rss_bytes` (Linux `VmHWM`).

Allocation stats come from a counting global allocator in the harness binary and
are measured on one extra untimed pass, so counting overhead never enters timings.

## Corpus

Generated in `crates/markkit-bench/src/cases.rs`: deterministic, offline, no
committed binaries, within default builder limits. Categories: `html`, `docx`,
`spreadsheet`, `detect`. Adding or changing a case changes the numbers; note it
in the PR and in `log.md`, since older runs stop being comparable for that case.

## Contract

Public corpus conversion timing is separate from these in-process generated
workloads. `just bench public` builds the release CLI and records the median of
three fresh processes after one untimed warm-up, sequentially; startup is included,
downloads/scoring are excluded. Public reports pair duration with quality and
record source/binary/compiler/platform provenance. Latency is reported, not gated
across CI machines. See [Evaluation Harness](eval.md) Public benchmarks.

- Release builds only (`--release`); debug numbers are meaningless.
- Commit saved runs for performance-relevant PRs and before releases.
- Compare runs from the same moniker only; CPU, OS and container differ.
- `cargo test -p markkit-bench` runs every case once, so a broken case fails CI.

## See also

- [Testing Strategy](testing.md), where benchmarks sit among test categories
- [Architecture](../foundations/architecture.md), crate map
- [Threat Model](../security/threat-model.md), limits the corpus stays within
