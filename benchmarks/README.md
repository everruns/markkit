# Benchmarks

Every Markkit benchmark, speed and quality, ours and head-to-head, runs the same way and
lands in the same place.

![Markkit vs anydoc vs Blood AnyDoc, per format](summary.png)

Numbers behind the chart: [summary.md](summary.md). Re-render with `just bench-chart` after
committing new `agentdocbench` or `wasm-speed` runs.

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
| `native` | speed | Markkit only | generated HTML/DOCX/XLSX cases (cases.rs) | performance PRs, releases | - | [2026-10-29-pdf-layout-ship.md](results/native/2026-10-29-pdf-layout-ship.md) |
| `criterion` | speed | Markkit only | criterion micro-benches (crates/markkit/benches) | local only, not saved | - | not saved |
| `html-renderer` | speed | Markkit tree vs auto (streaming) HTML renderer | WCXB pages (public corpus) | HTML renderer PRs | bench-setup | [2026-12-31-vm-linux-x86_64.md](results/html-renderer/2026-12-31-vm-linux-x86_64.md) |
| `public` | quality+speed | Markkit vs committed baseline (CI gate) | WCXB + AgentDocBench (PR slice) | every PR in CI; save before releases | bench-setup | [2026-10-28-pr.md](results/public/2026-10-28-pr.md) |
| `extract` | quality | Markkit default vs main_content | 10 authored web pages (mira markkit_extract) | extraction PRs | cargo install mira-cli | [2026-10-28.md](results/extract/2026-10-28.md) |
| `pdf` | quality | Markkit only | 20 authored PDF scenes (mira markkit_pdf) | PDF PRs | cargo install mira-cli | [2026-10-29-hayro.json](results/pdf/2026-10-29-hayro.json) |
| `pdf-rtl` | quality | Markkit only | generated Arabic/Hebrew/Persian/Urdu PDFs | RTL PRs | ReportLab, libfribidi, fonts-noto-core | [2026-12-31.md](results/pdf-rtl/2026-12-31.md) |
| `qa` | quality | Markkit Markdown vs raw HTML as LLM context | 23 questions (mira markkit_qa) | on request (paid) | ANTHROPIC_API_KEY / OPENROUTER_API_KEY (doppler run --) | [2026-10-28.md](results/qa/2026-10-28.md) |
| `ocr` | quality+speed | Tesseract reference vs candidate OCR engines (adoption gate) | pinned OCR corpus (eng, ukr, chi_sim) | OCR PRs; CI runs tesseract only | - | [2026-12-29.json](results/ocr/2026-12-29.json) |
| `ocr-engines` | quality+speed | Tesseract vs ocrs inside Markkit | public scanned PDFs | OCR PRs | bench-setup, just ocr-models | [2026-10-28-ocrs.json](results/ocr-engines/2026-10-28-ocrs.json) |
| `wcxb` | quality+speed | Markkit default vs main_content | WCXB pages (public corpus, PR slice) | extraction PRs | bench-setup | not saved |
| `agentdocbench` | quality+speed | Markkit, + anydoc (--anydoc), + Blood AnyDoc (--blood DIR); --legacy adds LibreOffice re-saves | AgentDocBench documents (+ legacy DOC/RTF/ODT/PPT/ODP/XLS/ODS) | format PRs, releases | bench-setup; --legacy needs soffice | [2027-01-01-anydoc-blood-legacy.md](results/agentdocbench/2027-01-01-anydoc-blood-legacy.md) |
| `wasm-speed` | speed | Markkit Wasm (Oz, O3) vs Blood AnyDoc vs @firecrawl/anydoc-wasm | anydoc's hand-made fixtures (Blood's method) | Wasm/perf PRs | --blood DIR --anydoc DIR (local checkouts) | [2026-12-31-streaming.md](results/wasm-speed/2026-12-31-streaming.md) |
<!-- bench-catalog:end -->

Contract and metric definitions:
[knowledge/operations/performance-results.md](../knowledge/operations/performance-results.md).
