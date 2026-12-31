---
type: Test Strategy
title: Fuzzing
description: cargo-fuzz targets, the output-safety oracle they assert, seeds, the nightly workflow and how to triage a crash.
tags:
  - markkit
  - security
  - testing
---

# Fuzzing

Coverage-guided fuzzing (cargo-fuzz / libFuzzer) of every parser and the
renderer. Complements the proptests in `tests/` (fast, run on every PR) with
long nightly runs that find what generators miss. See
[Threat Model](threat-model.md) for the threats each target covers.

## Decisions

- **Oracle, not just "no panic".** Every target checks rendered Markdown with
  pulldown-cmark (GFM): no `Html` / `InlineHtml` event, no link or image with a
  non-allowlisted scheme (invariant S17). The oracle lives in
  `fuzz/src/lib.rs` (`check_markdown`) and mirrors `tests/output_safety.rs`.
  pulldown-cmark ignores a lone CR inside code blocks although CommonMark ends the
  line there, so output with a CR is checked again with LF in its place.
- **Structure-aware targets.** Raw bytes rarely get past a ZIP or OLE2 header,
  so most targets fuzz the inner XML / BIFF stream and wrap it in a valid
  container with the `tests/common` builders (`#[path]`-included, one copy).
- **Every format feature.** The crate builds markkit with `all_formats`, so
  `document` sniffing reaches every parser; each format also gets its own
  hinted or structure-aware target.
- **Separate crate.** `crates/markkit/fuzz` has its own `[workspace]` and
  lockfile: nightly-only, never built by `cargo build --workspace`.
- **Inputs capped at 64 KiB** (`MAX_INPUT`): resource limits are tested
  deterministically in `document_security.rs`; big inputs only slow the fuzzer.
- **`render_ir` runs without a sanitizer.** It exercises only markkit's safe
  Rust renderer and the oracle. Under ASan its RSS grew steadily past the 2 GB
  libFuzzer limit (live heap under 100 MB; flat ~40 MB unsanitised), failing
  the nightly job with spurious OOMs. Parser targets keep ASan.
- **Fix panics before the dependency sees the input.** `catch_unwind` in
  `extract.rs` only helps where panics unwind (not the WASM build or
  `panic = "abort"` embedders), and libFuzzer reports caught panics anyway. A
  dependency panic found by fuzzing is fixed by rejecting or neutralising the
  input first, with a regression test. When a dependency keeps producing such
  findings, replace it (spreadsheets: calamine → own readers, Dec 2026).

## Targets

| Target | Input | Covers |
|--------|-------|--------|
| `html` | Raw HTML | HTML parser, hidden content, renderer (T1, T2, T9) |
| `html_renderer` | Raw HTML | Differential: `auto` and accepted `streaming` output equal `tree` (S23) |
| `html_page` | Seed byte + raw HTML | `parse_html_page` events, random filter, Markdown/text/HTML renders (S24) |
| `document` | Raw bytes, no hint | Format sniffing and every parser (T6) |
| `docx_xml` | `word/document.xml` in a valid package | WordprocessingML walker |
| `xlsx_xml` | Worksheet XML in a valid workbook | XLSX streaming reader |
| `xlsb_bin` | BIFF12 worksheet stream in a valid workbook | XLSB reader (T6c) |
| `ods_xml` | `<office:spreadsheet>` content | ODS reader, repeat expansion (T6b) |
| `xls_biff` | BIFF8 `Workbook` stream in a valid OLE2 file | XLS BIFF reader (T6b-c) |
| `pdf` | Raw bytes, `.pdf` hint | PDF pre-scan, hayro parsing, text layer (T8) |
| `markdown` | Raw bytes, `.md` hint | Markdown re-parse and render (T7) |
| `csv` | Raw bytes, `.csv` / `.tsv` hint | CSV/TSV reader and table caps |
| `render_ir` | Arbitrary IR tree (`arbitrary`) | Renderer on trees no parser emits yet; retrieval chunks of the same tree (S17 per chunk, S22 budget) |
| `eml` | Raw bytes, `.eml` hint | own MIME reader (`eml/mime.rs`), header folding, HTML bodies (T7) |
| `notebook` | Raw bytes, `.ipynb` hint | Notebook JSON, ANSI stripping, Markdown cells (T7) |
| `odt_xml` | Automatic styles + `<office:text>` in a valid ODT | ODF text walker (T6) |
| `odp_xml` | Automatic styles + `<office:presentation>` in a valid ODP | ODF slide walker (T6) |
| `pptx_xml` | Slide `spTree` XML, notes, links in a valid deck | PresentationML walker (T6) |
| `epub_xhtml` | OPF and chapters in a valid EPUB container | Spine walk, XHTML via the HTML path (T6) |
| `email_body` | Decoded text/HTML alternatives | `email::extract_body`: `clean` prefix of `full`, disjoint in-bounds spans on char boundaries, S17 for HTML (T7) |
| `doclang` | Raw bytes, `.dclg` hint | DocLang XML walker, OTSL spans, list/track splitting, thread merging (T10) |
| `doc_bin` | Raw bytes, `.doc` hint | CFB container, FIB, piece table, PAPX/CHPX FKPs, stylesheet, fields (T13) |
| `ppt_bin` | Raw bytes, `.ppt` hint | CFB container, PPT record walk, edit chain, persist directory, text atoms (T12) |
| `rtf` | Raw bytes, `.rtf` hint | RTF tokenizer, destinations, code pages, `\u` fallback skipping, tables, fields (T11) |

Seeds: `fuzz/seeds/<target>/` (committed, small) plus `tests/fixtures/html`
for `html`, `html_renderer` and `html_page`. `fuzz/seeds/pdf/` holds encrypted PDFs (RC4, AES) so mutations
reach the decryption prescan. November 2026 regressions retain the HTML table-title, Markdown
footnote-colon and direct-IR link/code crash seeds; `output_safety` also checks
the minimized IR fixture deterministically. December 2026 `render_ir` seeds keep the leading-space
list item, bare-item quote/footnote and code-bracket-in-link-label findings. `fuzz/corpus/` and `fuzz/artifacts/` are git-ignored.

## Running

```bash
just fuzz html 120        # one target, 120 s (nightly + cargo-fuzz)
just fuzz-build           # compile all targets
cd crates/markkit && cargo +nightly fuzz run -O xls_biff fuzz/artifacts/xls_biff/crash-<id>  # reproduce
```

CI: `.github/workflows/fuzz.yml` runs every target nightly (03:00 UTC, 300 s
each; `workflow_dispatch` takes a validated `duration`). Corpora persist in
the Actions cache; crashes upload as `fuzz-crashes-<target>` artifacts.

## Triage

1. Reproduce from the artifact, minimise with `cargo fuzz tmin`.
2. Write the failing regression test first (`output_safety.rs` for renderer
   findings, `document_security.rs` for parser findings).
3. Fix the root cause in markkit; for dependency panics, reject or neutralise
   the triggering input in a pre-scan.
4. Note the finding class in [Threat Model](threat-model.md) and `log.md`.

## Findings so far

- Renderer (S17): code block in a table cell, blocks inside headings, empty
  destinations, 64-char scheme probe, inline runs next to blocks, list
  indentation narrower than the ordered marker, repeated hard breaks, nested
  links, adjacent code spans merging, and code fences consumed as paragraph
  text after task-checkbox, nested definition markers, or a nested ordered list
  with an empty first item. A hard break inside a link label nested in a heading
  also closed both containers before later inline code; repeating a bold wrapper
  inside bold closed the outer span with the same result. A footnote reference
  followed by text beginning with `(` could also combine into an inline link and
  consume later delimiters. Exact crash seeds for
  these cases are retained in `fuzz/seeds/render_ir/` and `fuzz/seeds/markdown/`.
  From Dec 7 to 26, 2026 every nightly failure (20 crashes) was one bug: a list
  item starting with a space, which put later blocks outside the item. It masked a
  second one, pulldown-cmark closing the outer item after a quote that ends in an
  item without content (valid output; commonmark.js and markdown-it read it right).
- XLS (found on calamine 0.37–0.39, historical: calamine was replaced by
  markkit's own reader in Dec 2026; the regression inputs stay as tests): unchecked reads in FILEPASS, CODEPAGE, DATEMODE, BOF,
  BOUNDSHEET, LBL (incl. defined-name tokens), EXTERNSHEET, SST (cRun /
  cbExtRst, empty CONTINUE), MERGECELLS; u16/u32 underflow in MULRK and
  DIMENSIONS; dozens of unchecked reads in the formula decompiler (formula
  tokens are now neutralised); records after embedded chart substreams escaped
  the pre-scan. On calamine 0.39 a STRING (cached formula text) record lands
  at the last FORMULA cell, (0, 0) before any; the pre-scan did not count it,
  so one far cell plus an orphan STRING allocated a ~1 GB grid (OOM, Dec 2026).
