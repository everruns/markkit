---
type: Test Strategy
title: Evaluation Harness
description: markkit-eval as a mira study, its extraction-quality eval, dataset format, check types, metrics, and baseline.
tags:
  - markkit
  - eval
  - mira
---

# Evaluation Harness

## Status

Three evals on the [mira](https://github.com/everruns/mira) eval framework,
modeled on everruns/bashkit's `bashkit-eval` study:

- `extract`: offline, deterministic extraction quality.
- `pdf`: authored PDF geometry, reading order and table expectations.
- `qa`: LLM answers questions from markkit output vs raw HTML, over a
  key-gated model matrix; see [LLM QA Eval](#llm-qa-eval-qa).

The same binary also hosts the speed evals `native` and `html_renderer`
([Performance Results](performance-results.md)); `just bench SUITE` runs any of
them from a release build. LLM-as-judge is planned; see [Planned evals](#planned-evals).

## PDF extraction eval (`pdf`)

`just bench pdf` runs 20 authored scenes from `data/pdf-layout.json` through the
Rust subject (`src/pdf.rs`), without external data/API keys. Inputs and expected
text/coordinates are inspectable in the dataset and Mira files. Default/layout
modes check exact ideal text fidelity, expected geometry (0.001-point tolerance,
exact array lengths), block/cell structure where authored, and Markdown parity.
Requested geometry missing from successful output or extraction failures score
zero. Geometry is N/A only when capture is intentionally disabled. The full scene
set includes columns/narrow gutters, spanning headings, ruled/borderless/wrapped
cells, tags/ActualText, numbered lists and page/crop/rotation cases.

Native OCR validation uses the optional `pdf_ocr` integration test (explicitly run
with --include-ignored, installed helpers required) plus the pinned scanned public
PDFs. No live pages, API keys or GPU are needed. Public WCXB/AgentDocBench scorer
contracts/baselines remain unchanged; compare default extraction and OCR-enabled
PDF scores separately, retaining image-only cases in their denominators.

Recorded run: [PDF extraction results, 2026-10-28](../../benchmarks/results/pdf/2026-10-28.json).

Renderer follow-up: [Hayro results, 2026-10-29](../../benchmarks/results/pdf/2026-10-29-hayro.json).
178 public default cases have no regressions; all 40 authored PDF cases pass.
Three scanned documents run with only Tesseract on PATH (no Poppler): mean score
0.52337 → 0.56047. NASA Budget declines (0.3530 → 0.3253); NASA Notes and Oklahoma
improve. Retain the per-document scores rather than treating the mean as a
no-regression gate. Renderer deadline/codec limits and native dependencies are
recorded in [Native Dependencies](../security/native-dependencies.md).

## OCR backend comparison

`just ocr-models` prepares size/SHA256-pinned official example models with
CC-BY-SA 4.0 attribution; `just bench ocr_engines` runs the mira eval
`ocr_engines` (`benchmarks/study/ocr_engines.py`): it builds the release CLI with
pdf-ocr-ocrs, verifies the model pins, and runs the AgentDocBench scanned PDFs
with `tesseract` and `ocrs` as targets, scored by the `agentdocbench` scorers.
Rendering, layout heuristics and scorer contracts are shared.

Timing is the shared process method (one warm-up, median of three fresh
processes). RTEN_NUM_THREADS, RAYON_NUM_THREADS and OMP_THREAD_LIMIT are one;
ocrs runs with an empty PATH. Peak memory is `peak_rss_bytes` (wait4 rusage:
largest resident set of the process or a waited descendant; before 2027-01-01
a 10 ms sampled process-tree sum). Valid geometry (`geometry_valid`) requires
finite positive in-page boxes and consistent IDs. The cross-engine bounding-box
IoU of the old script is not computed: it measured agreement, not accuracy.
The authored model-backed integration test checks independent known text bounds.

Recorded comparison: [ocrs results, 2026-10-28](../../benchmarks/results/ocr_engines/2026-10-28-ocrs.json).
Across the three unchanged scans, mean document scores are Tesseract 0.56047 and
ocrs 0.54917. Median document time is 4.28s / 12.78s; median sampled peak process-tree
RSS is 36.2 / 227.6 MiB (Tesseract / ocrs). The longer scan scores equally; the two
NASA scans score lower with ocrs. All word geometry validates, and authored known
word regions pass. Keep Tesseract as default; the optional Rust path removes
external OCR helpers with measured accuracy/CPU/memory tradeoffs. These are three
scans, not a general ranking of OCR engines.

Run only with approved local models; weights are never fetched during extraction.
Public quality gates and corpus baselines remain unchanged. Neither backend is
removed from comparisons if execution/geometry/repeatability fails.

## OCR verification pipeline

Adoption gate for any OCR engine (`just bench ocr`, `benchmarks/study/ocr.py`): the
mira eval `ocr` (engines = targets, pages = samples, CER/WER/order = scorers) plus
the gates below, applied to its report.
Upstream accuracy claims do not count: an engine is adopted only after it passes
here. Tesseract is the reference.

- **Corpus** (`crates/markkit-eval/data/ocr/`): 11 synthetic pages rendered by
  `scripts/ocr_corpus.py` from authored ground truth (`truth/*.txt`), so truth is
  exact and the corpus is MIT with no third-party text. Slices: clean (2),
  noisy, skewed (2.5°), rotated (`/Rotate 90`), multi-column, table, small font
  (6.5 pt), low DPI (75), Cyrillic (`ukr`), CJK (`chi_sim`). `manifest.json` pins
  each PNG and truth file by SHA256; loading rejects mismatches, duplicate ids and
  paths outside the corpus. Pixels depend on Pillow and fonts, so regeneration
  (`just ocr-corpus --write`) is a reviewed change, never a CI step.
- **Input path**: each PNG is wrapped as a one-page image-only PDF (stdlib; the
  PNG IDAT stream is embedded as Flate with `/DecodeParms << /Predictor 15 >>`,
  like most scanners write) and run through the release CLI (`--ocr --json
  --layout`), so rendering, limits, layout and Markdown are the production path.
- **Engines**: built-in `tesseract` and `ocrs` (empty PATH), plus
  `--command-engine name=CMD` for out-of-tree candidates that read the page PNG
  and print text (`{image} {pdf} {language} {rotate}`). An unsupported language,
  error, timeout, invalid word geometry or output that differs across fresh
  processes scores CER/WER 1 for that case.
- **Metrics**: CER and WER are edit distance over NFKC, whitespace-collapsed
  text with Markdown syntax (headings, table pipes, escapes) removed; CJK drops
  whitespace and has no WER. Reading order is the longest increasing subsequence
  of located truth lines over all truth lines. Time (median) and peak RSS come
  from the shared process timing (`timing.py`, `--runs`, default 1 in the gate).
- **Gates**: (1) baseline: Tesseract per-case scores in
  `crates/markkit-eval/data/ocr/baseline.json` (tolerance CER +0.02, WER +0.03,
  order −0.05; coverage must match) fail CI on regression. `--write-baseline`
  needs the full corpus and a clean reference run. (2) candidate: every slice
  mean within CER +0.01, WER +0.02, order −0.02 of the reference. Reported by
  default; `--require-candidates` makes it fail the run for adoption decisions.
- **CI**: `ci.yml` job `OCR verification` installs Tesseract 5 with eng, ukr and
  chi_sim and runs the Tesseract baseline gate on every PR (about a minute after
  the build). Candidates are not run on PRs.
- **Adoption also requires** (not measured here): the candidate runs under the
  existing raster/page/deadline limits, a cargo-fuzz target for its model loader
  and recognizer, a provenance review in
  [Native Dependencies](../security/native-dependencies.md), and a feature flag.

Recorded run: [OCR verification, 2026-12-29](../../benchmarks/results/ocr/2026-12-29.json)
(`just bench-ocr-pdfc`, three timed runs). pdfc-ocr 0.1.0 ran out of tree
through `scripts/ocr_candidates/pdfc_probe` with Ubuntu's Tesseract 5.3.4
traineddata; `tesseract-cli` is plain `tesseract --psm 3` on the PNG, to separate
engine quality from Markkit's layout.

- Tesseract via Markkit: CER 0 on 8 of 11 pages, but 0.55 on the skewed page:
  Markkit's OCR layout split skewed lines into fragments and reordered them
  (raw `tesseract` read the same page at 0.001). Fixed the same day by keeping
  OCR engine lines as spans; skewed and two-column now score 0 and the baseline
  was tightened.
- ocrs: fails the gate on 9 of 10 slices (noisy 0.39, table 0.46, skewed 0.92
  CER; English only, so Cyrillic and CJK fail).
- pdfc-ocr: fails on CJK (CER 0.72) and multi-column (0.40, reads across
  columns); matches or beats the reference on the other 8 slices, including
  skew and rotation. Median page time 0.20 s and 17 MiB peak RSS, versus
  0.40 s and 42 MiB for plain `tesseract` on the same PNG (Markkit's Tesseract
  path, which also renders the PDF: 0.50 s, 57 MiB). Not adopted: it fails two
  slices and the crate was 2 days old with one author.

## Architecture

`markkit-eval` is a **mira study**: a binary that advertises its evals to the
`mira` host CLI over stdio. Mira owns selection, scheduling, saved runs and
reporting (terminal, JSON/JSONL/CSV/JUnit/Markdown/HTML). markkit supplies the
subject under test and the scoring.

```
mira host CLI ──spawns──▶ markkit-eval (study binary)
   │                          │
   │  selection (--tag)       ├─ Sample   (one per JSONL task, page seeded)
   │  saved runs / resume     ├─ Subject  (markkit extract_html_sync)
   │  reports                 └─ Scorers  (all checks + one per metric)
```

Code: `crates/markkit-eval/src/` (`dataset.rs`, `checks.rs`, `mira_study.rs`;
`main.rs` holds the `#[eval]` wrappers so their registrations link into the
binary).

### Key Design Decisions

1. **The target is markkit, not a model.** `extract` has one target,
   `Target::cli("markkit")`: always available, no API key, offline and
   deterministic. Model targets belong to the LLM evals only.
2. **In-process subject.** The subject calls `Markkit::extract_html_sync` with
   default settings; no CLI round-trip. Depends only on `mira-eval` (no
   `mira-everruns`) and `markkit` with `html` only (no HTTP client).
3. **Typed checks, not `kind:arg` strings.** Page text routinely contains `:`,
   which makes string parsing of two-argument checks (`link`, `order`)
   ambiguous. Checks are a tagged JSON enum. No regex: page text is data,
   never a pattern.
4. **Per-metric scorers.** Every expectation belongs to one metric
   (completeness, accuracy, formatting, noise). Mira reports one score per
   metric per page plus the all-checks score, so a regression shows which
   dimension moved.
5. **Pages are real `.html` files** under `data/pages/` (reviewable, open in a
   browser), embedded with `include_str!` through `dataset::PAGES`. A test keeps
   the table, the directory and the tasks in sync.
6. **Expectations describe ideal markdown, not current output.** Failing
   checks are the point: they are the extraction gaps. Tests do not gate on the
   score; they gate on dataset validity and scorer behavior.
7. **Extraction errors are scored, not infra.** markkit refusing a page is
   markkit's failure (`Transcript::failed`, checks run against empty output).
   Only a malformed sample is an infra error (N/A).

## Dataset Format (JSONL)

`crates/markkit-eval/data/extract-tasks.jsonl`, one task per line (`#` and
`//` comment lines skipped; a malformed line is an error, never dropped):

```json
{"id": "recipe", "category": "recipe", "description": "Recipe with ad slots ...",
 "page": "recipe.html",
 "expectations": [
   {"check": "heading", "level": 1, "text": "Weeknight Lemon Garlic Pasta", "weight": 2},
   {"check": "line", "text": "- 350 g spaghetti"},
   {"check": "not_contains", "text": "Sponsored"}
 ]}
```

`page` = file under `data/pages/`; `category` becomes a mira tag (`--tag
recipe`), as does `html`; `weight` defaults to 1; `metric` overrides the
check's default metric. Every task must check both completeness and noise
(test-enforced), so "kept everything" and "kept nothing" both fail.

## Check Types

| Check | Fields | Passes when | Default metric |
|-------|--------|-------------|----------------|
| `contains` | `text` | `text` occurs in the output | completeness |
| `not_contains` | `text` | `text` does not occur | noise |
| `line` | `text` | some line equals `text` (trailing whitespace ignored) | formatting |
| `heading` | `level`, `text` | line `#{level} {text}`; level outside 1-6 never passes | formatting |
| `link` | `text`, `url` | `[text](url)` occurs | accuracy |
| `order` | `first`, `then` | both occur, first occurrence of `first` precedes `then` | accuracy |

## Metrics

- **Completeness**: important content preserved.
- **Accuracy**: content faithful (order, link targets).
- **Formatting**: markdown structure right (headings, lists, tables, fences).
- **Noise**: non-content (nav, ads, banners, comments, widgets) excluded.

Scorers: `markkit_expectations` (pass iff every check passes; value = weighted
pass rate; reason lists per-metric rates and failed checks) and one scorer per
metric (N/A when a task has no check for it). Subject metrics
(`transcript.metrics`): `extract_us`, `input_bytes`, `output_bytes`,
`size_ratio`.

## Dataset

Ten pages, one per category, each with realistic chrome around the content:
`news` (cookie banner, inline ad, newsletter form, related aside), `docs`
(sidebar, option table, TOML/Rust code, edit link, pager), `blog` (share
buttons, comments, popup), `commerce` (breadcrumbs, buy box, row-header spec
table, recommendations, promo), `recipe` (ad slots, lists, rating widget),
`reference` (infobox, citations, TOC, edit links, categories), `forum` (votes,
accepted answer with code, sidebar), `changelog` (nested lists, strikethrough,
issue links, CTA), `data` (captioned table with thead/tbody/tfoot), `legacy`
(table layout, font tags, unclosed `<p>`, hit counter).

## Mode Axis

`mode` axis (`mira run --axis mode=main_content`): `default` = builder
defaults; `main_content` = `main_content(true)`, the opt-in Readability-style
detector. Same pages and checks, so reports compare the two side by side.
Unknown mode = infra error.

## Results

Committed under `benchmarks/results/extract/`: `<date>.md`
(summary: per mode, per metric, per page, failed checks) and the matching mira
JSON report (per-case scores, transcripts). Mira run folders stay local
(`target/mira-runs/`). Re-run `just bench extract` after extraction changes and
commit a new dated pair when scores move.

## Baseline (2026-10-27)

| mode | pages passing | overall | completeness | accuracy | formatting | noise |
|---|---|---|---|---|---|---|
| `default` | 0/10 | 73.0% | 92.3% | 100% | 95.6% | 34.3% |
| `main_content` | 2/10 | 86.8% | 88.3% | 90.0% | 88.1% | 82.1% |

Re-run 2026-10-28 (`benchmarks/results/extract/2026-10-28.*`): `default` 0/10,
73.6% (completeness 94.0%); `main_content` 3/10, 87.4%. The over-escaping fix
made `product_page` pass again under `main_content`; other gaps unchanged.

First run (before IR v2, default only): 72.5%; row-header tables then
collapsed to one column and dropped every `<td>`, fixed by IR v2 row-header
`<th>` mapping. Open gaps:

- **Noise (default)**: `<aside>`, ad/promo/cookie/share/comment blocks and
  in-content chrome are kept (default excludes cover only `nav, footer,
  header, script, style, noscript`). `main_content` fixes most of it.
- **`main_content` on Q&A pages** keeps only the accepted answer: the forum
  question title and body are dropped (forum 81% default vs 62%).
- **`main_content` on the wiki page** keeps the TOC, `[edit]` links and
  categories.
- **Over-escaping** (since #23, fixed 2026-10-27): a paragraph starting `4.6 out of 5` renders
  `4\.6 ...`; `4.6` is not an ordered-list marker (needs `4.` + space), so the
  backslash is noise for text consumers (commerce, both modes; before #23
  main_content passed the page).
- **`<tfoot>` and `<caption>`** are dropped (data), both modes.
- **Inline edit links inside headings** leak into the heading text
  (`## Construction[[edit](...)]`).
- **List after a heading** inside an `<aside>` renders with a stray leading
  space (`## Related stories\n - [...]`).

## CLI

Install the host once with `cargo install mira-cli` (0.5). Saved runs go to
`target/mira-runs/<run_id>/` (`mira.toml`, local only).

```
mira list --study-bin markkit-eval
mira run --study-bin markkit-eval extract
mira run --study-bin markkit-eval extract --tag docs
mira run --study-bin markkit-eval extract --format html --out report.html
mira report <run_id>
```

`just bench extract|pdf|qa` wrap these and file the JSON report under `benchmarks/results/`. `mira run` exits non-zero while any
page fails, which is expected until the gaps above close.

## LLM QA Eval (`qa`)

Downstream usefulness: does an LLM answer correctly from markkit's output, and
at what token cost? Code: `src/qa.rs` (subject, scorer, eval) and
`src/provider.rs` (HTTP clients).

- **Samples**: `data/qa-tasks.jsonl`, 23 factual questions over the same ten
  pages (`{"id", "page", "question", "answers"}`); tag = page name. A test
  checks every question has an accepted answer literally on its page.
- **`input` axis**: `markdown` (default markkit), `main_content`, `html` (raw
  page, the baseline). The model gets `SYSTEM_PROMPT` (answer only from the
  document, shortest answer, else `UNKNOWN`) and one user turn
  `<document>...</document>` + question.
- **Scorer** `answer_correct`: pass iff the reply contains an accepted answer
  (case-insensitive, whitespace collapsed). Deterministic; no judge model.
- **Metrics**: usage tokens, `doc_bytes`, `input_tokens`, latency. Compare
  `input` values for accuracy vs input tokens.
- **Targets** (maintainer decision 2026-10-27): `openrouter/meta/muse-spark-1.3-contributor`
  (OpenRouter Chat Completions, `OPENROUTER_API_KEY`) and
  `anthropic/claude-sonnet-5-5` (Messages API, `ANTHROPIC_API_KEY`). Key-gated:
  unkeyed targets are skipped, so offline runs and CI stay green.
- **Keys** live in Doppler: `doppler run -- just bench qa`. Keys stay in the
  study process (mira targets carry none) and are never logged; error texts
  name the missing variable only. `ANTHROPIC_BASE_URL` / `OPENROUTER_BASE_URL`
  override endpoints.
- **Failures**: HTTP/provider errors and unknown inputs are infra (N/A);
  a markkit extraction failure gives the model an empty document (scored).
- **Keys in Doppler**: project `everruns-dev`, config `dev` (no markkit
  project): `doppler run -p everruns-dev -c dev -- just bench qa`. The built-in
  cloud environment has no Doppler access; run locally or on a cloud
  environment that allows `api.doppler.com` and `openrouter.ai`.

### QA results (2026-10-28)

First keyed run (`benchmarks/results/qa/2026-10-28.{md,json}`), 23 questions per
row:

| target | input | correct | mean input tokens |
|---|---|---|---|
| `anthropic/claude-sonnet-5-5` | `markdown` | 23/23 | 464 |
| `anthropic/claude-sonnet-5-5` | `main_content` | 22/23 | 377 |
| `anthropic/claude-sonnet-5-5` | `html` | 23/23 | 945 |
| `openrouter/meta/muse-spark-1.3-contributor` | all | N/A | - |

- markkit markdown matches raw HTML accuracy at ~49% of the input tokens;
  `main_content` cuts a further ~19%.
- The one miss (`forum_thread_q2`, `main_content`) is the known gap:
  main-content detection drops the forum question body.
- OpenRouter: every call HTTP 402 (key's daily credit limit below
  `max_tokens` 1024). Re-run after raising the limit.

## Public benchmarks

`benchmarks/study/study.py` is the Mira Python study for public corpora, with
evals `wcxb` and `agentdocbench` (suite names), driven through the same host CLI.
Engines are Mira targets: `markkit` always; `anydoc`, `blood`, `blood_auto` when
enabled (`just bench agentdocbench --anydoc --blood DIR`, `engines.py`). The CI
gate runs `--targets markkit` on the native corpus only.
The existing Rust fixture and QA evals remain separate. Code and run instructions:
[`benchmarks/study/README.md`](../../benchmarks/study/README.md).

- **Corpora**: immutable source commits in `pins.json`; WCXB compressed HTML and
  annotations locked by Git blob ID, AgentDocBench documents by upstream SHA-256
  and labels/references by blob ID. Prepared files are SHA-256 checked before the
  study advertises cases. Missing/corrupt data fails setup, never skips samples.
- **Split integrity**: WCXB upstream has 139 identical HTML files in both splits;
  its keyed metadata also overwrites those dev entries. The committed manifest
  keys annotations by split and excludes shared HTML from all dev selections.
  Selections: fixed 70-page PR slice; full 1,358-page dev; 511-page upstream test.
- **Subjects**: release Markkit CLI (and enabled engines), all formats, no URL
  fetching during execution; WCXB `mode=default,main_content`, AgentDocBench
  default only. Timing is the shared process method (`timing.py`): one warm-up
  plus three fresh-process conversions, sequential, identical output required,
  metrics `time_ms` (median), `time_ms_min`, `time_ms_max`, `timed_runs`.
- **Scoring**: unchanged upstream Python scorers; Markdown projected to visible
  text before WCXB word-F1/snippet scoring, original Markdown for AgentDocBench.
  AgentDocBench overall is category macro, not document mean; scans remain zero
  in the full score, with a separate no-OCR slice. Component N/A is preserved.
- **Gates**: runner requires exact case coverage and successful conversions, then
  compares canonical aggregates and per-type/category/format scores on the fixed
  baseline subset, tolerance 0.005 absolute. Full dev reports its whole-set score
  but gates the same fixed subset. Test scope gates execution/coverage only.
  Rebaselining requires explicit `--write-baseline` on PR scope; CI never does it.
  Corpus/scorer contract changes invalidate the old baseline. The contract hashes
  pins, corpus lists, vendored code and `scoring.py`, not `study.py`, so engines,
  evals and timing can change without a rebaseline.
- **CI**: `public-benchmarks.yml` runs 178 cases for PR/push, 2,754 on schedule;
  manual dispatch supports all scopes (test is 1,060 cases). Reports include
  source/binary hashes, profile, compiler/platform, commands, manifests and notices.
  They upload on failure too. No keys/models/GPU or third-party conversion service.
- **Tests**: `scripts/tests/test_public_benchmarks.py` covers split leakage,
  cache/checksum failures, path traversal, score normalization, category weighting,
  missing/duplicate/N/A cases and regression gates. The public CI job installs
  scorer dependencies and runs every test; the stdlib script suite skips the
  Markdown-specific tests when that optional dependency is absent.

Vendored SDK/scorers retain MIT/CC-BY-4.0 notices; each AgentDocBench input keeps
its own attribution in `CORPUS-NOTICE`. These are development tools only, with no
new dependency in the published library. Keep internal structural and security
tests: public sparse checks do not replace exact Markdown expectations.

## anydoc comparison

`just bench agentdocbench --anydoc [--blood DIR] [--legacy]` runs the `agentdocbench` eval
with firecrawl/anydoc 0.2.5 as a second target, built from crates.io (`cargo install
--example convert`, pinned version, built from source), and Blood AnyDoc from a local
checkout. Every engine is timed the same way (`timing.py`) and graded by the unchanged
AgentDocBench scorer. `--legacy` adds the DOCX/PPTX/XLSX documents re-saved by LibreOffice
as DOC, RTF, ODT, PPT, ODP, XLS and ODS (`prepare.py --legacy`, needs `soffice`), tagged
`legacy` and scored against the same truth. anydoc has no HTML reader: an engine's
unsupported format is N/A, left out of means. A compared engine's failure scores 0 and is
listed; only a Markkit failure fails the run. Until 2027-01-01 this ran as
`scripts/compare_anydoc.py`; runs before then use its report shape.

Recorded run: [anydoc results, 2026-12-30](../../benchmarks/results/agentdocbench/2026-12-30.md).
Office formats are level (DOC/RTF/ODT/DOCX ≈ 0.999 both). Markkit leads on XLS/XLSX/ODS
(1.000 vs 0.967) and on PDFs overall (0.805 vs 0.617), partly because anydoc rejects a whole
PDF when any page needs OCR (7 of 23). On the 16 PDFs both convert Markkit also leads (0.932
vs 0.887) since the gutter-based table pass (first run: 0.858, anydoc's table detection won
on report/financial/form tables). PPTX/ODP are level since zero-width spaces are dropped
(0.995/0.992 vs 0.987/0.992; before, U+200B stuck to table cells: 0.95). Neither reads PPT
tables. Markkit is faster on PDF (35 vs 66 ms median). Development comparison only; no CI
gate.

## Blood AnyDoc comparison

Blood AnyDoc (saravanan10393/blood-anydoc, MIT) is a zero-import Wasm port of anydoc written
in the Blood language; its BENCHMARKS.md reports speed only, on anydoc's small hand-made
fixtures, and times only files where its output equals anydoc's byte for byte. Two harnesses
take a local checkout (nothing fetched or built from it; its prebuilt `docs/anydoc.wasm` runs
under Node, imports checked to be empty):

- Quality: `just bench agentdocbench --anydoc --blood DIR` adds `blood` and `blood_auto`
  (PDF `--layout auto`) targets; results go to `benchmarks/results/agentdocbench/`.
- Speed: `just bench wasm_speed --blood DIR [--anydoc]` is the `wasm_speed` mira eval: every
  fixture in Blood's `tests/<format>/` plus a 10,000-row CSV, timed in one Node process
  (`benchmarks/study/wasm_timer.mjs`, the shared in-process batch method) for Markkit Wasm built
  twice (`wasm-release` Oz, `release` O3, `bench-all-formats` feature of `markkit-wasm`,
  benchmarks only), Blood, and with `--anydoc` `@firecrawl/anydoc-wasm` 0.2.5 from npm
  (installed with scripts disabled under `target/`). Until 2027-01-01 this used Blood's own
  method (byte-sized batches, engine order rotated), so older runs are ~1.4x faster in
  absolute terms on the same machine type; ratios between engines hold.

Recorded runs, 2026-12-31: [quality](../../benchmarks/results/agentdocbench/2026-12-31-blood.md),
[speed](../../benchmarks/results/wasm_speed/2026-12-31.md). Blood is about
3x faster than Markkit O3 per call on the fixtures (geomean over 55 files 13.5 vs 40.3 µs;
anydoc 96, Markkit Oz 89; before the performance PRs #149/#151 Markkit was 54.0 O3 and 115 Oz
on the 51 files then comparable). After the Office/ODF parsers moved to the XML event stream
(#154/#155/#157/#158) the
[re-run](../../benchmarks/results/wasm_speed/2026-12-31-streaming.md) gives
Markkit O3 34.5 and Oz 75.4 µs (Blood 13.5, anydoc 95.8): DOCX/PPTX/ODT/ODP/XLSX 20-45% faster.
The rest of the gap is mostly fixed per-entry cost (ZIP inflate) and non-XML formats on tiny
inputs. Its module is smaller (1.0 vs 2.8 MB). On AgentDocBench it scores lower:
PDF 0.574 (0.637 with `--layout auto`) vs Markkit 0.805, legacy XLS 0.506 vs 1.000, DOC/RTF
≈0.75 vs ≈0.999, PPTX 0.953 vs 0.995; level on DOCX/ODT/ODS/CSV/EPUB. Like anydoc it refuses
image-only PDFs, but keeps the text pages of mixed ones.

## Right-to-left PDF text

`just bench pdf_rtl` generates a known-answer set and runs the mira eval `pdf_rtl` (`benchmarks/study/rtl.py`: ReportLab +
FriBidi, Arabic/Hebrew/Persian/Urdu, logical / visual RTL / visual LTR / unshaped /
isolated words, after Blood AnyDoc's RTL cases) and scores exact logical lines from
`mk extract`. Recorded run: [pdf-rtl-2026-12-31](../../benchmarks/results/pdf_rtl/2026-12-31.md),
184/188 (main before: 44/188); the misses are flagged isolated logical words.

## Planned evals

- **`markkit_judge`**: LLM-as-judge grading each page's markdown against its
  source HTML on the four metrics; judge model from the target matrix, gated on
  API-key env vars so an offline run skips it.
- **More formats**: DOCX and spreadsheet pages through `extract_document_sync`.

## See also

- [Testing Strategy](testing.md), deterministic tests that eval complements
- [HTML Extraction](../formats/html-extraction.md), the behavior being scored
- [Architecture](../foundations/architecture.md), crate map
