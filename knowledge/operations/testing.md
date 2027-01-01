---
type: Test Strategy
title: Testing Strategy
description: Test categories, fixtures, property and security tests, and CI expectations.
tags:
  - markkit
  - testing
---

# Testing Strategy

## Test Layout

| Location | Covers |
|---|---|
| `crates/markkit/src/**` `#[cfg(test)]` | Unit: detection, element conversion, builder, error paths |
| `crates/markkit/tests/html_integration.rs` | End-to-end HTML to markdown |
| `crates/markkit/tests/html_fixtures.rs` | Golden files: `tests/fixtures/html/<name>.html` vs `<name>.md` |
| `crates/markkit/tests/html_security.rs` | XSS payloads, nesting, oversized input |
| `crates/markkit/tests/hidden_content.rs` | Hidden HTML elements and DOCX `w:vanish` runs skipped by default (T9) |
| `crates/markkit/tests/output_safety.rs` | Renderer escaping, URL scheme allowlist, fences; pulldown-cmark oracle + proptests |
| `crates/markkit/tests/html_proptest.rs` | Property tests: no panic, no script/style, determinism, limits |
| `crates/markkit/tests/docx_integration.rs`, `odt_integration.rs`, `odp_integration.rs`, `epub_integration.rs`, `spreadsheet_integration.rs` | Office and e-book mapping (ODT/EPUB security tests included) |
| `crates/markkit/tests/text_integration.rs`, `csv_integration.rs`, `notebook_integration.rs`, `email_integration.rs` | Plain text, Markdown, CSV/TSV, notebook and email mapping, T7 security tests |
| `crates/markkit/tests/doc_integration.rs` | DOC paragraphs, headings, lists, tables, links, emphasis, code pages, hidden text, T13 security tests |
| `crates/markkit/tests/ppt_integration.rs` | PPT slides, titles, bullets, text boxes, notes, hidden slides, fallback, T12 security tests |
| `crates/markkit/tests/rtf_integration.rs` | RTF mapping (formatting, code pages, `\u`, headings, lists, tables, links), T11 security tests |
| `crates/markkit/tests/doclang_integration.rs` | DocLang mapping (whitespace, OTSL tables, lists, tracks, threads, provenance), T10 security tests |
| `crates/markkit/tests/document_detection.rs` | Format detection order and explicit unsupported errors |
| `crates/markkit/tests/document_security.rs` | Zip bombs, grid amplification, XML entities, malformed containers |
| `crates/markkit/tests/chunks.rs` | Retrieval chunks: boundaries, splitting, stable IDs, CJK, output cap shared with Markdown, hostile-input invariants, PPTX pages and footer removal |
| `crates/markkit/tests/limits.rs` | Every `Limits` field enforced for HTML, DOCX, spreadsheets; small-stack depth ceiling |
| `crates/markkit/tests/pdf_integration.rs` | PDF text layout, fonts/encodings, forms, page cap |
| `crates/markkit/tests/pdf_structure.rs` | Columns, narrow gutters, tagged roles/ActualText, ruled/borderless/wrapped/merged cells, prose negatives, grid caps |
| `crates/markkit/tests/pdf_navigation.rs` | Link annotations → Markdown links (quads, wrapped links, unsafe schemes/actions dropped), outline → headings (named dests, cycles, depth/node caps) |
| `crates/markkit/tests/pdf_ocr.rs` | Native OCR language validation and explicit helper-backed image-only integration |
| `crates/markkit/tests/pdf_layout.rs` | Optional geometry, crop/rotation/UserUnit, transformed runs, stable IDs, layout budgets and malformed inputs |
| `crates/markkit/tests/pdf_security.rs` | PDF bombs, interpretation budget, encrypted/unverifiable input, malformed PDFs |
| `crates/markkit/tests/common/` | In-memory DOCX/XLSX/XLSB/XLS/ODS/PDF fixture builders; `fixtures/xlsb/` holds two real XLSB files from calamine (MIT) |
| `crates/markkit-cli/tests/cli_integration.rs` | CLI flags and output |
| `crates/markkit-cli/tests/mcp_integration.rs` | `mk mcp` stdio session end to end |
| `crates/markkit/benches/extraction.rs` | Criterion micro-benchmarks |
| `crates/markkit-eval/src/**` `#[cfg(test)]` | Eval dataset validity, check semantics, scorers, subject; timing method; every `native` benchmark case runs once |
| `scripts/tests/test_homebrew_formula.py` | Homebrew formula rendering, input validation, `mk`/`markkit` binaries, tap-token scoping in `cli-binaries.yml` |
| `scripts/tests/test_public_benchmarks.py` | Pinned public corpus integrity, split leakage, canonical scores and regression gate |

Office fixtures are generated in code (`tests/common`), not committed binaries, so
each security test states exactly which bytes it feeds the parser.

## Test Categories

- **Unit**: detection, element conversion, builder, error paths
- **Integration**: HTML and office pipelines end to end, CLI
- **Property** (`proptest`): arbitrary input never panics, output never contains
  `<script>`/`<style>`, extraction is deterministic, limits hold, source
  indentation between blocks never changes output
- **Fuzz** (cargo-fuzz, nightly): one or more targets per input format, all asserting the S17 output oracle; see
  [Fuzzing](../security/fuzzing.md)
- **Security**: one or more tests per mitigated threat; the
  [Threat Model](../security/threat-model.md) maps threats to test names
- **Benchmarks**: `just bench SUITE` runs any speed or quality suite (`native`,
  `html_renderer`, `wasm_speed`, `public`, `agentdocbench`, ...; all mira evals but `criterion`) and files results under
  `benchmarks/results/<suite>/`. See [Performance Results](performance-results.md)
- **Eval**: `just bench extract` scores extraction quality (mira study, not a gate); its
  unit tests run in `cargo test`. See [Evaluation Harness](eval.md)

The independent Email body compatibility job builds and tests `email-body` on
Rust 1.96, both with and without HTML, and rejects a MIME parser or HTTP client
in its normal dependency graph. Full `email` still exercises the EML suite.

## Rules

- Write the failing test first, then fix
- Cover positive and negative cases
- Parsing changes add security tests and update the threat model test map
- New golden fixture: add both `.html` and expected `.md`

## CI

`ci.yml` runs fmt, clippy, rustdoc (`-D warnings`), the knowledge bundle check,
`cargo audit` + `cargo deny`, `cargo test --workspace` (default and all features),
`--no-default-features` (always-on formats keep every limit), the `docx,spreadsheet,markdown,email,odt,epub` no-HTTP build with a reqwest leak check, and every example.
`nightly.yml` repeats build + test on nightly Rust daily; `fuzz.yml` runs every
cargo-fuzz target nightly and uploads crashes; `coverage.yml` uploads
tarpaulin coverage (`--engine llvm`; ptrace segfaults on threaded socket tests). All must pass before merge.

`public-benchmarks.yml` runs the WCXB and AgentDocBench Mira studies in release
mode on every PR/push and nightly, enforcing full coverage and fixed-slice quality
regressions. It installs the optional scorer dependencies, runs all public-tool
contract tests, and uploads canonical scores/timing/provenance even on failure.
See [Evaluation Harness](eval.md) Public benchmarks for split and baseline policy.

Optional OCR: `MARKKIT_OCR_MODEL_DIR=target/ocr-models RTEN_NUM_THREADS=1
RAYON_NUM_THREADS=1 cargo test --release -p markkit --features pdf-ocr-ocrs
--test pdf_ocr -- --include-ignored` runs model and helper-backed fixtures.
CI explicitly runs the ocrs recognition fixture after pinned model setup; ordinary
all-feature tests cover missing/invalid/oversized models and backend selection.

`ci.yml` job `OCR verification` runs `benchmarks/study/ocr.py --engines tesseract` (the mira eval `ocr` plus its gates)
on the pinned synthetic OCR corpus and fails on a regression against the
committed per-case CER/WER/reading-order baseline. `scripts/tests/test_ocr.py`
covers corpus pins, path escapes, the PDF wrapper (PNG filters, size caps), the
metrics and both gates. See [Evaluation Harness](eval.md) OCR verification pipeline.

## See also

- [Threat Model](../security/threat-model.md), threat-to-test map
- [Examples](examples.md), runnable examples CI executes
- [Maintenance](maintenance.md), periodic test-health review
- [Performance Results](performance-results.md), benchmark harness and stored results
