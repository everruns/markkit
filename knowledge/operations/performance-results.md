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

Every suite but `criterion` is a **mira eval**, named like the suite:
documents or cases are samples, engines or configurations are targets, quality
is scorers, time is transcript metrics. The runner builds what the eval needs
and calls `mira run` the same way for all of them; reports, grouping and
Markdown come from one code path.

- **Run**: `just bench` lists suites; `just bench SUITE [args]` runs one.
  `--label NAME` and `--no-save` belong to the runner wherever they appear;
  engine flags (`--anydoc`, `--blood DIR`, `--legacy`) enable extra targets;
  every other argument goes to `mira run` (e.g. `--samples`, `--tag`).
  `just bench-setup` prepares the scorer venv, Mira and public corpora.
- **Studies**: Rust-hosted evals live in `crates/markkit-eval` (binary
  `markkit-eval`, always run as a release build via `--study-cmd`);
  Python-hosted evals (public corpora, third-party engines, Wasm) live in
  `benchmarks/study/study.py`.
- **Timing**: two methods, each written once, same metric names (`time_ms`,
  `time_ms_min`, `time_ms_max`, `timed_runs`):
  - *In-process* (`markkit-eval/src/timing.rs`, `benchmarks/study/wasm_timer.mjs`):
    one calibration call, batch sized to ~20 ms (1..=1000 calls), 2 warm-up +
    11 timed batches, median per call; also `batch_size`. Speed evals refuse a
    debug build.
  - *Process* (`benchmarks/study/timing.py`): one untimed warm-up + 3 fresh
    processes, median wall time, start-up included; output must be identical.
- **Results**: `benchmarks/results/<suite>/<YYYY-MM-DD>[-<moniker>][-<label>].{json,md}`.
  Speed suites carry the machine moniker (`<host>-<os>-<arch>`, sanitized to
  `[a-z0-9._-]`) because timings compare only on one machine. A same-day name
  clash gets `-2`; an unlabelled run sorts before labelled re-runs that day.
  The JSON is the mira report (one case per line, Markdown output replaced by
  its length) with a `run` block (suite, date, command, git revision, dirty
  flag, machine) and shared `provenance` kept once.
- **Markdown**: quality suites get a per-group score/time table (`--group-by`
  format or category); speed suites a per-case table (time per target, ratio
  when two targets, suite-specific metrics) with a geomean row.
- **Scratch**: `target/bench/<suite>/<timestamp>/`; mira run folders in
  `target/mira-runs/` (`mira.toml`).
- **Chart**: `just bench-chart` renders `benchmarks/summary.{svg,png,md}` from the
  latest `agentdocbench` (prefers a `blood` run) and `wasm_speed` results: quality
  index and Wasm time per format for Markkit, anydoc and Blood AnyDoc. One
  static image on purpose; it is the picture to share.
- **Catalog**: `just bench-catalog` regenerates the suite table in
  `benchmarks/README.md`; `scripts/tests/test_bench.py` fails when it is stale.
- **New benchmark**: add an eval to one of the two studies and a `Suite` with
  `mira="rust:<eval>"` or `"python:<eval>"`, run it once, commit the result and
  catalog. No new recipes, scripts or output folders.

## Suites

| Suite | Kind | Eval: targets × samples |
|-------|------|---------|
| `native` | speed | Rust `native`: markkit × generated cases (`native_cases.rs`); time, throughput, heap allocations |
| `criterion` | speed | not mira: `crates/markkit/benches/extraction.rs`, local only (`target/criterion/`) |
| `html_renderer` | speed | Rust `html_renderer`: `tree`, `auto` (+ `fcb` with `--fcb BIN`: the fcb binary's own `--repeat` loop, (t(N+1)−t(1))/N per page) × WCXB pages; scorer `same_markdown` fails if Auto's Markdown differs (n/a for fcb) |
| `wasm_speed` | speed | Python `wasm_speed`: `markkit_oz`, `markkit_o3`, + `blood`, `anydoc` × Blood's fixtures + 10,000-row CSV |
| `public` | quality+speed | `benchmarks/study/run.py`: CI regression gate over `wcxb` + `agentdocbench`, Markkit only (see [Evaluation Harness](eval.md)) |
| `wcxb`, `agentdocbench` | quality+speed | Python: markkit (+ anydoc, Blood AnyDoc) × public corpora |
| `extract`, `pdf`, `qa` | quality | Rust: authored pages, PDF scenes, LLM questions |
| `pdf_rtl` | quality | Python `pdf_rtl` (`rtl.py`): markkit × generated RTL PDFs; `exact_lines` |
| `ocr` | quality+speed | Python `ocr` (`ocr.py`): OCR engines × pinned OCR corpus; CER/WER/order; `ocr.py` is the CI gate around it |
| `ocr_engines` | quality+speed | Python `ocr_engines`: `tesseract`, `ocrs` × AgentDocBench scans; `document_score`, `geometry_valid` |

## `native` metrics (per case)

| Metric | Meaning |
|-------|---------|
| `time_ms`, `time_ms_min`, `time_ms_max`, `timed_runs`, `batch_size` | In-process timing (above) |
| `throughput_mib_s` | Input bytes / median time. Office inputs are compressed, so MiB/s is lower than for HTML |
| `allocations`, `allocated_bytes` | Heap allocations and bytes requested in one operation (realloc counts as one) |
| `peak_heap_bytes` | Peak live heap above the pre-call level in one operation |
| `input_bytes`, `output_bytes` | Input size, Markdown size |

Allocation stats come from a counting global allocator in the `markkit-eval`
binary, measured on one extra untimed pass, so counting never enters timings.
`just bench-cases` lists every Rust eval's samples.

## `native` corpus

Generated in `crates/markkit-eval/src/native_cases.rs`: deterministic, offline,
no committed binaries, within default builder limits. Categories: `html`,
`docx`, `spreadsheet`, `detect`. Adding or changing a case changes the numbers;
note it in the PR and in `log.md`, since older runs stop being comparable.

## Contract

- Release builds only; the runner builds them, speed evals refuse debug.
- Commit saved runs for performance-relevant PRs and before releases.
- Compare runs from the same moniker only; CPU, OS and container differ.
  Runs before 2027-01-01 used per-harness methods (mean of 20, best of 5
  batches, Blood's byte-sized batches) and are not directly comparable.
- `cargo test -p markkit-eval` runs every native case once, so a broken case
  fails CI. Latency is reported, never gated across CI machines.

## See also

- [Testing Strategy](testing.md), where benchmarks sit among test categories
- [Architecture](../foundations/architecture.md), crate map
- [Threat Model](../security/threat-model.md), limits the corpus stays within
