# Benchmarks

Every Markkit benchmark, speed and quality, ours and head-to-head, runs the same way and
lands in the same place.

![Markkit vs anydoc vs Blood AnyDoc, per format](summary.png)

Numbers behind the chart: [summary.md](summary.md). Re-render with `just bench-chart` after
committing new `agentdocbench` or `wasm_speed` runs.

## Run

```bash
just bench                        # list suites
just bench-setup                  # once: scorer venv, Mira, public corpora (WCXB, AgentDocBench)
just bench SUITE [harness args]   # run one and save the result
just bench native --label pr-123  # name a run
just bench native --no-save       # explore, keep output in target/bench/
```

The runner is [`scripts/bench.py`](../scripts/bench.py); its `SUITES` list is the only
registry of benchmarks. Add a benchmark there, not as a new recipe or output folder.

## Results

`results/<suite>/<YYYY-MM-DD>[-<machine>][-<label>].<ext>`

- Speed suites carry the machine moniker (`<host>-<os>-<arch>`): compare timings only
  between runs from the same machine.
- Every JSON report starts with a `run` block: suite, kind, date, command, git revision,
  dirty flag, machine.
- Commit a run when it backs a PR claim or a release; exploration uses `--no-save`.

## Suites

<!-- bench-catalog:begin -->
| Suite | Kind | Compares | Corpus | When | Needs | Latest |
|---|---|---|---|---|---|---|
| `native` | speed | Markkit only | generated HTML/DOCX/XLSX cases (native_cases.rs) | performance PRs, releases | - | [2027-01-01-vm-linux-x86_64.md](results/native/2027-01-01-vm-linux-x86_64.md) |
| `criterion` | speed | Markkit only | criterion micro-benches (crates/markkit/benches) | local only, not saved | - | not saved |
| `html_renderer` | speed | Markkit tree vs auto (streaming) HTML renderer, + fcb (--fcb BIN) | WCXB pages (public corpus) | HTML renderer PRs | bench-setup | [2027-01-01-vm-linux-x86_64-fcb-2.md](results/html_renderer/2027-01-01-vm-linux-x86_64-fcb-2.md) |
| `public` | quality+speed | Markkit vs committed baseline (CI gate) | WCXB + AgentDocBench (PR slice) | every PR in CI; save before releases | bench-setup | [2026-10-28-pr.md](results/public/2026-10-28-pr.md) |
| `extract` | quality | Markkit default vs main_content | 10 authored web pages | extraction PRs | - | [2026-10-28.md](results/extract/2026-10-28.md) |
| `pdf` | quality | Markkit only | 20 authored PDF scenes | PDF PRs | - | [2026-10-29-hayro.json](results/pdf/2026-10-29-hayro.json) |
| `pdf_rtl` | quality | Markkit only | generated Arabic/Hebrew/Persian/Urdu PDFs (rtl.py) | RTL PRs | ReportLab, libfribidi, fonts-noto-core | [2027-01-01.md](results/pdf_rtl/2027-01-01.md) |
| `qa` | quality | Markkit Markdown vs raw HTML as LLM context | 23 questions | on request (paid) | ANTHROPIC_API_KEY / OPENROUTER_API_KEY (doppler run --) | [2026-10-28.md](results/qa/2026-10-28.md) |
| `ocr` | quality+speed | Tesseract reference vs candidate OCR engines (adoption gate) | pinned OCR corpus (eng, ukr, chi_sim) | OCR PRs; CI runs tesseract only | bench-setup (mira), tesseract; gate over the mira eval `ocr` | [2027-01-01.json](results/ocr/2027-01-01.json) |
| `ocr_engines` | quality+speed | Tesseract vs ocrs inside Markkit | AgentDocBench scanned PDFs | OCR PRs | bench-setup, just ocr-models (--models DIR) | [2027-01-01.md](results/ocr_engines/2027-01-01.md) |
| `wcxb` | quality+speed | Markkit default vs main_content | WCXB pages (public corpus, PR slice) | extraction PRs | bench-setup | not saved |
| `agentdocbench` | quality+speed | Markkit, + anydoc (--anydoc), + Blood AnyDoc (--blood DIR); --legacy adds LibreOffice re-saves | AgentDocBench documents (+ legacy DOC/RTF/ODT/PPT/ODP/XLS/ODS) | format PRs, releases | bench-setup; --legacy needs soffice | [2027-01-01-anydoc-blood-legacy.md](results/agentdocbench/2027-01-01-anydoc-blood-legacy.md) |
| `wasm_speed` | speed | Markkit Wasm (Oz, O3), + Blood AnyDoc (--blood DIR), + anydoc Wasm (--anydoc) | Blood AnyDoc's test fixtures + a 10,000-row CSV | Wasm/perf PRs | --blood DIR (Blood AnyDoc checkout for fixtures); node | [2027-01-01-vm-linux-x86_64-blood-anydoc.md](results/wasm_speed/2027-01-01-vm-linux-x86_64-blood-anydoc.md) |
<!-- bench-catalog:end -->

Contract and metric definitions:
[knowledge/operations/performance-results.md](../knowledge/operations/performance-results.md).
