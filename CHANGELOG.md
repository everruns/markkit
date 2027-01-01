# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed

- HTML extraction and `parse_html_page` are faster with the same output: the streaming
  builder shares the page's text instead of copying each attribute value and text run,
  caches tag and attribute names, and decodes entities faster; rendering trims and
  collapses text and escapes link targets without per-character copies. On 8 WCXB pages of
  260–415 KB: parse −7%, Markdown −17%, freeing the page −44%.
- HTML metadata, the document base and exclude selectors no longer walk the whole page once per
  selector, and tree building compares names by atom. Same output; together with the entry
  above, the 8 pages take 24% fewer instructions (220M → 166M).
- HTML tree building and conversion use a leaner page layout: text and attribute values are
  spans of one text store, elements keep an atom name and a namespace index, attributes sit in
  one array per page (reopened formatting elements share their run), and tag and attribute
  names go through a packed cache. Script data with `<!--` escapes now takes the streaming
  builder too. Same output (1,361 WCXB dev pages and the AgentDocBench HTML, both renderers);
  with the entries above, the `auto` renderer takes half the instructions of the last release
  on the 70-page WCXB PR slice (1,257M → 593M per pass; fcb ≈430M; wall 1.47 →
  0.59 ms per page geomean, fcb 0.36 ms).
- **Dev tooling:** `just bench html_renderer --fcb BIN` adds fcb (Firecrawl Blood) as an external
  target, timed with its own repeat loop.

- **Breaking (dev tooling):** benchmarks are standardized. `just bench` lists every suite
  (speed and quality, Markkit-only and head-to-head) and `just bench SUITE [args]` runs one;
  results go to `benchmarks/results/<suite>/<date>[-<machine>][-<label>].*` with a common
  `run` provenance block. `just bench-chart` renders one summary image
  (`benchmarks/summary.png`: quality and Wasm time per format vs anydoc and Blood AnyDoc).
  Replaces `bench-accurate`, `bench-quick`, `bench-list`, `bench-criterion`, `eval`,
  `eval-list`, `eval-pdf`, `eval-llm`, `eval-public*`, `eval-ocr*`, `eval-rtl`,
  `eval-anydoc` and `bench-blood-anydoc`; committed results moved out of
  `crates/markkit-bench/results/` and `crates/markkit-eval/results/`. The HTML renderer
  timing harness is now in the repo (`just bench html-renderer`).
- **Breaking (dev tooling):** the anydoc / Blood AnyDoc comparison is now the mira eval
  `agentdocbench` with engines as targets: `just bench agentdocbench --anydoc --blood DIR
  --legacy` replaces `just bench anydoc` and `scripts/compare_anydoc.py`. The public-corpus
  study moved to `benchmarks/study/` (evals `wcxb`, `agentdocbench`; was
  `scripts/public_benchmarks`, evals `markkit_wcxb`, `markkit_agentdocbench`); timing metrics
  are `time_ms`, `time_ms_min`, `time_ms_max`, `timed_runs`. The regression baseline is
  re-recorded at current quality (it still held October scores).
- **Breaking (dev tooling):** speed benchmarks are mira evals with one in-process timing
  method (calibrated ~20 ms batches, 2 warm-up + 11 timed, median per call): `native` and
  `html_renderer` in `markkit-eval` (the `markkit-bench` crate is removed), `wasm_speed` in the
  Python study (`--blood DIR`, `--anydoc` installs `@firecrawl/anydoc-wasm`; replaces
  `scripts/compare_blood_anydoc.mjs`). Suite names equal eval names (`html_renderer`,
  `wasm_speed`, `pdf_rtl`, `ocr_engines`); the Rust evals are `extract`, `pdf`, `qa` (were
  `markkit_*`).
- **Breaking (dev tooling):** the OCR and RTL benchmarks are mira evals too: `ocr` (gate:
  `benchmarks/study/ocr.py`, was `scripts/ocr_verify.py`; CI installs the pinned Mira host),
  `ocr_engines` (was `scripts/compare_pdf_ocr.py`; Tesseract and ocrs are targets, scored like
  `agentdocbench`) and `pdf_rtl` (was `scripts/rtl_corpus.py`). Process timing reports
  `peak_rss_bytes` from the kernel instead of sampling every 10 ms.

## [0.5.0] - 2026-12-31

### Highlights

- Faster: one-pass HTML tree builder (`html_renderer` `auto`, about 2.7x faster on 96% of WCXB pages, identical output) and streaming XML for DOCX, PPTX, ODT/ODP and XLSX/XLSB (20-45% less time).
- Retrieval chunks for search and RAG (`chunk_words`, `--chunks`), with stable IDs and running header/footer removal for paged formats.
- PDF: page selection (`--pages`), per-page output, layout modes, and right-to-left text (Arabic, Hebrew, Persian, Urdu) in logical order.
- HTML event hook: `Markkit::parse_html_page` parses once, walks elements, then renders chosen nodes with filters (Rust).
- **Breaking:** `pdf_remove_repeated_headers` is now `remove_repeated_headers`; PPTX/PPT/ODP speaker notes only with `include_slide_notes` (`--slide-notes`). See below.

### Added

- `Markkit::parse_html_page`: parse HTML once, walk its elements and text
  (`HtmlPage::events`), then render chosen nodes as Markdown, text or
  sanitized HTML with an `HtmlFilter` that can skip, unwrap or relabel
  elements, and per-render exclude selectors. Limits apply as for
  `extract_html`. Rust only.
- Faster HTML parsing: `html_renderer` option (`HtmlRenderer`; CLI
  `--html-renderer`, Python `html_renderer=`, Node/WASM `htmlRenderer`).
  `auto` builds the element tree in one pass whenever the page is in the
  streaming builder's subset (doctype, head, scripts, forms, tables, select,
  SVG and most real pages) and falls back to html5ever otherwise, with
  byte-identical output; `streaming` errors instead of falling back; `tree`
  (default) is unchanged. On the WCXB PR slice 56 of 70 pages take the fast
  path, 1.7x faster overall and 2-3x per page. Limits (`max_nodes`, nesting
  cap, timeout, output size) apply the same way.

- Retrieval chunks for search and RAG: `chunk_words(n)` (CLI `--chunks N`,
  Python `chunk_words`, Node/WASM `chunkWords`) adds `chunks` to extractions.
  Chunks follow headings, pages and tables within a word budget (1-8192), split
  oversized tables (header repeated), lists and code blocks, carry the heading
  path and page, and have content-addressed IDs that stay stable when other
  parts of the document change. Chunk text counts toward `max_output_size`.
- Running header/footer removal now covers PPTX, PPT, ODP and ODT pages (repeated
  footers, slide numbers), not only PDF.
- PDF page selection: `pdf_pages("1,3-5")` (`--pages`, `pdf_pages=`,
  `pdfPages`) extracts only those pages, in the given order (`2-` runs to the
  last page, `3,1` reorders). Page numbers in layout and `Source::page` stay
  the original ones. A page past the end or selected twice is an error.
- Per-page PDF output: `split_pages(true)` (`--split-pages` with `--json`,
  `split_pages=`, `splitPages`) adds `Extraction::pages`, each with page
  number, width, height, Markdown and `has_text`. Page Markdown counts
  against `max_output_size`.
- PDF layout modes: `pdf_layout_mode` (`--pdf-layout-mode`) `auto` (default),
  `raw` (lines top to bottom, no column or table inference), `columns` (ruled
  tables only) and `tables` (aligned rows become tables without numeric
  evidence).
- PDF right-to-left text (Arabic, Hebrew, Persian, Urdu) comes out in logical
  order. Display-order text layers are reordered (embedded Latin and numbers
  kept, marks kept with their letters, brackets restored), presentation forms
  expand to base letters, and pages that are mostly right to left read their
  right column first. New `pdf_rtl` option (`PdfRtl`; CLI `--pdf-rtl`, Python
  `pdf_rtl`, Node/WASM `pdfRtl`): `auto` (default), `logical`, `visual-rtl`,
  `visual-ltr`, `preserve`. Lines without order evidence raise the new
  `pdf_rtl_uncertain` warning. Known-answer set: 184 of 188 lines exact, up
  from 44. Previously such text came out reversed.

### Changed

- `html_renderer` `auto`/`streaming` now stream tables with a `<caption>`.
  WCXB dev set: 1,312 of 1,361 pages stream (96%), 2.7x faster than `tree`
  overall, identical output.
- `html_renderer` `auto`/`streaming` now stream misnested formatting
  (`<a>` inside `<a>`, `<b>x<p>y</b>`, an `<em>` closed by its block): the
  streaming builder models html5ever's active formatting elements and
  adoption agency, with identical output. WCXB dev set: 1,291 of 1,361 pages
  stream (was 1,220), 2.6x faster than `tree` overall.
- `html_renderer` `auto`/`streaming` now stream raw pages with common
  tokenizer parse errors (quotes or `<` in tag and attribute names, a stray
  `/` in a tag, `</ x>`, character references without `;`, out-of-range
  numeric references) instead of falling back to html5ever, with identical
  output. WCXB dev set: 1,220 of 1,361 pages stream, up from 1,125.
  `HtmlPage::html()` unwraps elements whose tag name has such characters.
- `HtmlPage` caches each element's hidden decision in its one-pass index:
  `ElementView::hidden()` is O(1) instead of re-checking every ancestor's
  attributes, and the index counts words without decoding every char.
  Calling `hidden()` on every element plus `text_len()` takes 12 ms instead
  of 43 ms over the 70 WCXB pages. The hidden-attribute check
  (`hidden`, `aria-hidden`, inline `style`) no longer allocates, which also
  speeds up rendering.
- `html_renderer` `auto`/`streaming`: pages with `<template>` now take the
  one-pass builder instead of falling back to html5ever (61 of 70 WCXB PR
  pages, was 56).

- **Breaking:** `pdf_remove_repeated_headers` is now `remove_repeated_headers`
  (CLI `--remove-pdf-headers` → `--remove-headers`, Node/WASM
  `pdfRemoveRepeatedHeaders` → `removeRepeatedHeaders`).
- **Breaking:** presentation speaker notes (PPTX, PPT, ODP) are no longer
  rendered by default. Opt in with `include_slide_notes(true)`
  (`--slide-notes`, `include_slide_notes=True`, `includeSlideNotes`). Notes
  are presenter-only text, like hidden slides.
- Faster Office/OpenDocument/EPUB extraction (about 20% less time per
  document): O(1) name/value interning in the XML reader, ZIP entries inflated
  into a buffer sized from the declared size (still capped by the archive
  limits), slicing-by-8 CRC-32, and PDF structure trees no longer re-parse the
  page dictionary per element. Output is unchanged.
- Faster CSV/TSV and plain-text extraction: the CSV reader scans bytes and
  moves fields into cells instead of copying them, and clean UTF-8 text is no
  longer copied a second time during line-ending normalization (10k-row CSV
  about 12% faster, small files about 30%). Row/column caps and output are
  unchanged.
- PPTX extraction streams every XML part too (about 45% less time on small
  decks). Output and limits are unchanged.
- XLSX and XLSB read their workbook, styles and relationship parts without
  building XML trees (about 20-35% less time on small workbooks). Output and
  limits are unchanged.
- ODT and ODP extraction stream every XML part too (about 30-45% less time).
  Output and limits are unchanged; when a file breaks a limit in both
  `styles.xml` and `content.xml`, the error now names `styles.xml`.
- DOCX extraction streams every XML part instead of building a tree for it:
  about 30% less time on small documents and memory that no longer grows with
  markup size. Output and limits are unchanged.
- ZIP-based formats reuse the inflate decompressor state across entries
  instead of zeroing a fresh 11 KB state per entry (about 8% fewer instructions
  on small DOCX files).

### Fixed

- `html_renderer` `auto`/`streaming`: `</body>` inside an open `select`,
  `</head>` after the head, and `</body>` inside SVG no longer differ from
  `tree` (found by a longer random-soup run).
- HTML: `<noembed>` and `<noframes>` content (raw text a browser never
  shows) no longer leaks into the Markdown as escaped tags.

- Word `.doc` files that have no piece table (only the basic file header, as
  some generators write) now extract, decoded in the document's language code
  page, instead of failing with "invalid CLX" or "missing 0Table stream".
- `.xlsb` worksheets written without a sheet-data start record no longer come
  out empty.

## [0.4.0] - 2026-12-31

### Highlights

- New inputs: legacy Word (`.doc`) and PowerPoint (`.ppt`), RTF, OpenDocument presentations, DocLang; equations in DOCX, PPTX and ODT become TeX.
- PDF: Standard-handler encrypted PDFs decrypt (empty or supplied password), links and outlines carry into Markdown, older CJK PDFs without `ToUnicode` extract.
- CLI is now `mk` (and `markkit`), with prebuilt macOS/Linux binaries and `brew install everruns/tap/markkit`.
- Fewer third-party parsers: Markkit's own ZIP, OLE2, MIME, URL, base64, spreadsheet and HTML DOM/selector code.
- **Breaking:** `Error::PdfPassword`, HTML selector option changes, `max_spreadsheet_cells` counts non-empty cells, `noscript` no longer excluded by default. See below.

### Added

- Formulas in OpenDocument text files (LibreOffice Math objects, MathML)
  become TeX: inline math, or a math block when a paragraph holds only
  formulas. Previously formula objects were dropped.
- OpenDocument presentations (`.odp`, `.otp`,
  `application/vnd.oasis.opendocument.presentation`) through the `odt`
  feature (so the CLI, Python and Node packages read them): one
  `## Slide N: Title` section per slide, outline bullets and numbered lists,
  text boxes, shapes, groups, tables and speaker notes; hidden slides skipped.
  New `Format::Odp` and `Error::OdpExtract`. Previously ODP was unsupported.
- Legacy Word 97-2003 input (`doc` feature, included in `all_formats`, so the
  CLI, Python and Node packages read it): `.doc`/`.dot`, `application/msword`,
  or the OLE2 `WordDocument` stream. Paragraphs, headings (built-in heading
  styles, `Title`, outline levels), nested lists (as bullets), tables,
  hyperlink fields and bold/italic/strike; hidden text skipped. Encrypted and
  Word 6/95 files are rejected. Previously `.doc` was detected and rejected.
- Legacy PowerPoint 97-2003 input (`ppt` feature, included in `all_formats`,
  so the CLI, Python and Node packages read it): `.ppt`/`.pps`/`.pot`,
  `application/vnd.ms-powerpoint`, or the OLE2 `PowerPoint Document` stream.
  One `## Slide N: Title` section per slide, body text as bullets, free text
  boxes as paragraphs, speaker notes under `### Notes`; hidden slides skipped.
  Encrypted files are rejected. Previously `.ppt` was detected and rejected.
- RTF input (`rtf` feature, included in `all_formats`, so the CLI, Python and
  Node packages read it): `.rtf`, `application/rtf`, `text/rtf`, or bytes
  starting with `{\rtf`. Paragraphs, headings (outline levels and heading
  styles), nested lists, tables, hyperlink fields, bold/italic/strike, legacy
  code pages and Unicode escapes; the `\info` title becomes the document title.
  Headers, footers, footnotes, pictures and hidden text are skipped.
- DOCX and PPTX equations (Office Math) become TeX: display equations as `math`
  blocks, inline ones as inline math. Fractions, scripts, roots, n-ary operators
  with limits, delimiters, functions, matrices, equation arrays, accents and
  Greek/operator symbols are mapped; PPTX equations no longer vanish behind their
  picture fallback.

- DocLang input (`doclang` feature, included in `all_formats`, so the CLI,
  Python and Node packages read it): `.dclg` / `.dclg.xml` files,
  `application/vnd.doclang.document+xml`, or bytes whose root is `<doclang>`.
  Headings, text, lists, OTSL tables with spans, code, formulas, pictures,
  form fields and transcript tracks map to normal Markdown; page headers and
  footers, geometry and custom metadata are dropped, and fragments split
  across pages are joined.

- CLI: the command is now `mk`, with `markkit` kept as the same program under the
  product name (`cargo install markkit-cli` installs both). Release builds ship
  prebuilt macOS (arm64, x86_64) and Linux x86_64 binaries, and
  `brew install everruns/tap/markkit` installs them. The formula conflicts with
  homebrew-core's unrelated `mk`.

- Encrypted PDFs: files using the Standard security handler (RC4 40/128-bit,
  AES-128, AES-256 R5/R6) are decrypted. Most "protected" PDFs have an empty
  user password and now open with no configuration; others take the user or
  owner password via `pdf_password` (Rust builder, Python), `--pdf-password`
  (CLI) or `pdfPassword` (Node, WASM). The decompression-bomb pre-scan measures
  decrypted object streams.
- **Breaking:** a missing or wrong PDF password is the new `Error::PdfPassword`;
  only non-Standard handlers (certificate/PubSec) remain `UnsupportedFormat`.

- PDF link annotations become Markdown links: text under a `/URI` link
  (`http`, `https` or `mailto`) renders as `[text](url)`. Other schemes and
  actions (`javascript:`, `GoTo`, `Launch`, ...) keep the text plain and are
  never executed.
- PDF outlines (bookmarks) feed headings: a line on the bookmark's destination
  page that matches its title becomes a heading at the bookmark's depth, even
  when it is set in body-size type.
- PDF: text in older Chinese, Japanese and Korean PDFs whose composite fonts have no `ToUnicode` map is now extracted instead of dropped with `pdf_unmapped_font`. New `pdf-cjk` feature (in `all_formats`, so the CLI, Python and Node packages) decodes the predefined Adobe CMaps (`90ms-RKSJ-H`, `GB-EUC-H`, `ETen-B5-H`, `KSC-EUC-H`, `UniGB-UCS2-H`, ... 65 in all) and maps CIDs to Unicode through the Adobe-Japan1/GB1/CNS1/Korea1 orderings, also for `Identity-H` fonts with an Adobe `/CIDSystemInfo`. Not in the WASM package (adds ~250 KB of tables).

### Fixed

- HTML pages no longer come out empty or stripped when their content sits in
  wrappers markkit skipped: `<form>` (ASP.NET wraps the whole body in one),
  `<span>` around block content (HubSpot), custom elements (`<app-root>`), and
  sectioning elements (`fieldset`, `center`, `address`, ...). Form controls
  stay dropped.
- A `<div>` holding several blocks inside a link, emphasis or table cell no
  longer vanishes: listing cards (`<a>` around an image box and a title box)
  kept only the image. Blocks flattened into inline content are now set off by
  one space ("a b", not "ab").
- Sibling `<div>`s holding only text no longer run together:
  `<div>a</div><div>b</div>` is two paragraphs, not "ab".
- `<noscript>` holding at least 50 words is now content (Discourse serves whole
  threads there), and HTML is parsed with scripting disabled, as no JavaScript
  runs. Smaller `<noscript>` blocks are still dropped.
  A `<noscript>` that repeats text already on the page (Next.js renders the
  article and repeats it there) is dropped, so content is not printed twice.
  **Breaking:** `noscript` is no longer in the default `exclude_selectors`;
  `aside` is, next to `nav`, `header` and `footer`: sidebars rendered once
  wrappers stopped hiding them.
- PDF tables: borderless tables with wrapped multi-line headers or empty cells
  are now found (columns from the vertical gutters, header lines merged into
  one row); ruled tables that draw a rule only every few rows split into their
  data rows; a table beside a prose column no longer pulls that column in.
  Display equations stay text. AgentDocBench PDF mean 0.738 → 0.805 (report,
  financial and form tables: CRS 0.75 → 0.96, Fed H.8 0.84 → 0.98, W-4 0.72 →
  0.90).

- PPTX, ODP and ODT drop the invisible zero-width spaces (U+200B) and
  U+FEFF that PowerPoint leaves at paragraph ends; they stuck to table cells
  and words (`**Process Step\u200B**`). AgentDocBench slide table cells
  0.70 → 1.00.

- ODT: a list that the producer split into consecutive `text:list`
  elements, or whose deeper level sits in an item with no text, renders as
  one nested list instead of `- - item`.

- PDF: glyph widths of composite fonts with a non-Identity encoding are looked up by CID, not by character code.

### Security

- ZIP containers (DOCX, PPTX, XLSX, XLSB, ODS, ODT, ODP, EPUB) are read by
  Markkit's own read-only reader; the `zip` crate (nine advisories in
  2025-26, ~20 transitive crates including a compressor) is no longer a
  runtime dependency. Entries whose local header name disagrees with the
  central directory, CRC-32 mismatches, encrypted entries and duplicate
  entry names are rejected. `docx` builds drop from 34 to 17 crates.
- Relative links, images and metadata URLs in HTML are resolved by Markkit's
  own RFC 3986 resolver, so the `url` crate and its ICU4X/IDNA dependency
  tree (~25 crates) are gone from default, CLI and WASM builds (default
  build: 78 → 51 crates; WASM package: 125 → 98). Output matches the
  previous resolver except that internationalized hosts stay Unicode
  instead of Punycode.
- `.eml` messages are parsed by Markkit's own MIME reader; `mail-parser`
  (~26k lines with 113 `unsafe` blocks, not interruptible by the
  deadline) is gone. The reader polls the deadline per part, charges parts
  to `max_nodes`, caps nesting at 50 and decodes only text bodies. Output
  matches mail-parser on its own 208-message corpus except where it now
  does better: Shift-JIS/GB18030/Big5/EUC-KR bodies decode, multipart
  digest entries are listed as messages, and multiparts with broken
  delimiters show their text instead of an empty attachment.
- The LLM tool's `content_base64` and MIME bodies are decoded by Markkit's
  own base64 decoder; the `base64` crate (~9k lines, 22 `unsafe` blocks) is
  no longer a dependency of `tool` builds (CLI, WASM). Validation is
  unchanged: canonical padded standard-alphabet input only.
- OLE2 containers (XLS, DOC, PPT) are read by Markkit's own read-only
  compound-file reader; the `cfb` crate and its `uuid`, `web-time` and
  `fnv` dependencies are gone. Chains are cycle-checked, stream sizes are
  checked against `max_archive_entry_size` before copying, and memory is
  bounded by the input. Files the old reader rejected now open when their
  streams are intact: truncated final sectors, FAT sectors past the end,
  mis-sorted or dangling directory links, odd name lengths.
- CJK PDF text (`pdf-cjk`) uses Markkit's own copy of the Adobe CMap tables;
  `hayro-cmap` and the full `brotli` crate it pulled (~270k lines, ~130
  `unsafe` blocks, used once to unpack the tables) are gone (`pdf-cjk`
  build: 39 → 33 crates). Output is unchanged; every code of every CMap
  was checked against the old tables. A font that names an
  `Adobe-*-UCS2` ordering as its encoding now gets no text instead of
  Unicode values misread as CIDs.
- HTML is parsed by html5ever into Markkit's own DOM and selectors are
  matched by Markkit's own CSS matcher; `scraper`, servo `selectors`,
  `cssparser`, `ego-tree` and their dependencies (~15 crates, including
  MPL-2.0 code and `getopts`) are gone (default build: 51 → 32 crates).
  Conversion output is unchanged (checked on 500 WCXB pages).
- **Breaking:** `include_selector`, `exclude_selector` and `html_rule`
  accept a documented CSS subset (type, `#id`, `.class`, attribute
  selectors, combinators, selector lists, `:not()`/`:is()`/`:where()`,
  structural pseudo-classes, `:empty`, `:root`). Pseudo-elements, `:has()`,
  namespaces and state pseudo-classes such as `:hover` are now rejected
  (an invalid `html_rule` fails with `Error::HtmlParse`, an invalid
  include/exclude entry is skipped). Selectors are capped at 4 KiB.
- Spreadsheets (XLSX/XLSM, XLS, ODS) are read by Markkit's own readers;
  the calamine dependency is gone (RUSTSEC-2026-0436, RUSTSEC-2026-0628:
  panics and unbounded allocations in its XLS/XLSB/ODS readers). Every
  BIFF read is bounds-checked, XLSX and ODS parts are streamed, no grid is
  sized from declared dimensions, and only parts the workbook references are
  decompressed. Files calamine rejected now open: XLS with forged
  dimensions, short records or bad sheet offsets (that sheet is skipped
  with `sheet_error`), BIFF3/4 formula records, ODS with stray text or an
  unclosed table, XLSX whose workbook part is renamed. XLSX booleans written
  as `True`/`FALSE` and unknown error codes render as written.
- **Breaking:** `max_spreadsheet_cells` now counts the non-empty cells a
  workbook yields (summed over sheets, ODS repeat expansion included)
  instead of the dense grid calamine would allocate, and applies to XLSX
  and XLSB too. Sparse sheets with far-apart cells now extract instead of
  failing with `ResourceLimit`.
- PDF decompression-bomb pre-scan now reads stream filters the way hayro-syntax
  decodes them: from `/F` as well as `/Filter`, with unknown names dropped and a
  leading `/Crypt` skipped. Previously an object stream declared as
  `/F /FlateDecode`, `[/Bogus /FlateDecode]` or `[/Crypt /FlateDecode]` escaped
  `max_pdf_stream_size` / `max_pdf_decoded_size` and could exhaust memory.
- Inline code, math or a flattened code block that contains `[` or `]` inside
  link text is now written as escaped text. As a code span, CommonMark readers
  could read a link at the start of a paragraph as a link reference definition,
  and a later `[x][label]` could then re-pair backticks and expose raw HTML.
  Found by nightly fuzzing in IR built by callers, not in parsed documents.

### Fixed

- PDF OCR now reads scanned pages stored as Flate/LZW images with PNG or TIFF
  predictors (`/DecodeParms << /Predictor 15 >>`), the encoding most scanners
  and PDF writers use. Previously OCR refused the whole document with
  "OCR rendering supports ... without DecodeParms".
- PDF OCR of skewed scans: text is no longer split into fragments and
  reordered. A page scanned 2.5° off read at 55% character error rate; it
  now matches the ground truth, with paragraphs intact.

### Changed

- PDF OCR layout spans are now whole recognized lines (Tesseract and ocrs) with
  their words inside, instead of one span per word. Word boxes are unchanged.

### Testing

- OCR verification pipeline (`just eval-ocr-verify`): a pinned 11-page corpus
  with authored ground truth (clean, noisy, skewed, rotated, multi-column,
  table, small font, low DPI, Ukrainian, Simplified Chinese) scored by
  CER/WER and reading order. CI fails if Tesseract OCR regresses against the
  committed baseline; any other OCR engine must match Tesseract on every slice
  before adoption. First results: ocrs and pdfc-ocr do not pass yet.

## [0.3.5] - 2026-12-27

### Highlights

- Security: a crafted `.xls` can no longer force a ~1 GB allocation past `max_spreadsheet_cells`, and code blocks inside lists or quotes can no longer leak raw HTML into CommonMark output.
- PDF text in simple fonts with a two-byte `ToUnicode` codespace (Adobe PDF Library) is no longer garbled.
- calamine 0.41 hardening against malformed XLS/XLSB.

### Security

- Nightly fuzzing now covers EML, Jupyter notebooks, ODT, PPTX, EPUB and
  decoded email body views, each with its own target; the raw-bytes `document`
  target sniffs every format. Previously these parsers were reached only by
  deterministic tests.
- Count cached formula-text (STRING) records in the XLS grid pre-scan. A
  crafted `.xls` with one distant cell and an orphan STRING record could make
  calamine allocate about 1 GB despite `max_spreadsheet_cells`.
- Write code blocks with LF line endings only. A carriage return in code (for
  example `&#13;` in a `<pre>` inside a list or quote) ended the line without the
  container's indentation, so CommonMark readers saw the rest of the code,
  including any HTML tags, outside the code block.
- Keep every block of a list item inside the item when its loose text starts with
  whitespace, and avoid quotes and footnotes that end in an item without content,
  which pulldown-cmark misreads. Both could push a later code block out of its
  fence. They were found in IR built by callers, not in parsed documents.
- Escape block markers (`#`, `-`, `1.`) that follow a no-break or other Unicode
  space at the start of a line.

### Fixed

- PDF: take the length of character codes from the font, not from its
  `ToUnicode` map. Text in simple fonts came out garbled or was lost when the
  map declares a two-byte codespace, as Adobe PDF Library does. Composite fonts
  now follow their `/Encoding` CMap if it is Identity or embedded.

### Changed

- Update calamine to 0.41 (hardening against malformed XLS/XLSB: truncated
  records, invalid shared string headers, deeply nested formulas) and refresh
  locked Rust dependencies (70 crates, including mail-parser 1.1.2, napi 3.18,
  thiserror 2.0.24, rustls 0.23.49 and wasm-bindgen 0.2.131).
- CI and publishing use Node.js 26.15.1 and maturin 1.17.1.
- Refresh locked Rust dependencies to their latest compatible releases (53
  crates, including clap 4.6.10, zip 9.9, mail-parser 1.0.4, napi 3.16.3,
  rustls 0.23.48 and hyper 1.13). Every direct dependency was already on its
  newest major version.
- Node.js bindings are built and smoke-tested on Node.js 26 (current LTS).

## [0.3.4] - 2026-12-03

### Security

- Require `calamine` 0.39 to fix a denial of service when parsing crafted
  `.xls`, `.xlsb` and `.ods` spreadsheets (RUSTSEC-2026-0628).

## [0.3.3] - 2026-11-25

### Fixed

- Expose decoded email cleanup through `email-body` without requiring the MIME parser or Rust 1.98. The existing `email` feature still includes both APIs.

## [0.3.2] - 2026-11-25

### Security

- Prevent footnote references from becoming unintended link definitions, and
  keep link titles and destinations from exposing raw HTML through code spans.

- Require `url` 2.5.9 or later to avoid nested `blob:` URL origin stack overflow
  (RUSTSEC-2026-0592).

### Added

- Rust decoded email body extraction with clean/full views, omission spans,
  conservative quote/signature removal and shared extraction budgets.

- Runnable examples for every surface, run in CI: Rust `documents`, `convert`
  (DOCX/XLSX/PDF or your own files), `main_content` and `limits`; Python
  `examples/python/`, Node.js `examples/node/` and WASM `examples/wasm/`,
  sharing sample files in `examples/data/`. Index: `examples/README.md`.
- Python type stubs: the wheel ships `markkit/__init__.pyi` and `py.typed`, with
  typed `Limits` and `Extraction` results; PyPI metadata gains classifiers,
  `requires-python` and project URLs.
- `docs/pdf.md`: PDF text, tables, layout geometry, OCR and limits in one guide.

### Changed

- Refresh PDF/OCR, MIME, archive, CLI and native Node dependencies; the optional
  `email` feature now requires Rust 1.98 or later (**Breaking:** MSRV increase
  for email-enabled builds).

- Docs overhaul: rewritten root, PyPI, npm and WASM READMEs (API tables,
  result fields, options, limits, errors); getting-started guide rewritten.
  Rust snippets in the README and guides are now compiled as doctests.
- docs.rs builds with every format, `http_client`, `tool` and `json-schema`
  enabled and shows feature badges; crate docs cover configuration, limits,
  the IR pipeline and features. Node.js `index.d.ts` documents every option and
  result field.
- Releases now publish PyPI and npm (native + WASM) together with crates.io.

### Fixed

- Every published package (crates.io crates, PyPI wheel/sdist, `@everruns/markkit`,
  `@everruns/markkit-wasm`) now ships `LICENSE` and `NOTICE`. Python metadata
  declares `License-Expression: MIT`. `NOTICE` reproduces the BSD notices for the
  PDFium/Foxit fonts and Adobe CMaps embedded by PDF rendering (`pdf-ocr`).
- `SECURITY.md` lists 0.3.x as supported, adds GitHub private vulnerability
  reporting, and covers the WASM package and agent tool.

## [0.3.1] - 2026-11-03

### Security

- Bump calamine to 0.38 for RUSTSEC-2026-0436 (panic / unbounded allocation in
  its CFB/OLE2 parser on malformed XLS/XLSB). Downstream `cargo audit` no longer
  flags markkit. markkit's own XLS pre-scan and XLSB reader stay in place.

### Changed

- Dependency refresh: cfb 0.16 plus semver-compatible lockfile updates (zip 9.3,
  napi 3.16, wasm-bindgen 0.2.130, aws-lc-rs 1.19 and others).

## [0.3.0] - 2026-11-01

### Added

- `markkit_cli` library: `run(args, &impl CliHost)` runs the exact `markkit` CLI
  inside another program (used by bashkit's `markkit` builtin), with stdio, file
  reads, URL fetching and MCP supplied by the host.

### Changed

- **Breaking:** `markkit-cli` URL sources sit behind the new default
  `native-http` feature; builds with `default-features = false` must enable it.
- CLI help and errors are plain text (clap color and suggestions off), and error
  output no longer appends a backtrace when `RUST_BACKTRACE` is set.
- A closed stdout pipe now ends `markkit extract` with exit 0 instead of a panic.

## [0.2.1] - 2026-11-01

### Fixed

- Build PyPI wheels in a manylinux2014 container so registry uploads remain
  portable when GitHub's `ubuntu-latest` image changes. Publication recovery can
  check out an exact release tag while keeping the trusted workflow on `main`.

## [0.2.0] - 2026-10-31

### Fixed

- Prevent raw HTML escaping code blocks inside task lists and nested definitions.
  Task bodies now start below their checkbox; definitions render as GFM lists
  below each term, preserving code blocks without requiring a definition-list extension.
  Nested lists beginning with an empty item are separated from preceding text. Hard
  breaks inside headings and link labels are flattened so they cannot close the
  container before later inline code. Redundant nested bold, italic and
  strikethrough wrappers no longer emit delimiters that close their outer span,
  and adjacent bracketed nodes cannot combine with following text into a link.

- PDF stream guards honor escaped dictionary keys and bound compressed prefixes
  before image filters, including when OCR is disabled.

- Footnote bodies cannot become unsafe reference-link destinations in Markdown readers
  without footnote support. Bodies start after a blank line and remain valid footnotes
  in readers that support them (nightly renderer fuzz regression).

### Added

- Optional Rust OCR backend (`pdf-ocr-ocrs`) using ocrs/RTen and explicit local
  ONNX model paths. CLI `--ocr-backend ocrs`, Node `pdfOcrBackend`, and Python
  `pdf_ocr_backend` select it; Tesseract remains the default. Pinned model setup
  and repeated scan comparisons report text quality, geometry, latency and memory.
  **Breaking:** exhaustive Rust `MarkkitBuilder` literals also need
  `pdf_ocr_backend`, `pdf_ocr_detection_model` and `pdf_ocr_recognition_model`.

- PDF layout, reading order and table extraction: glyph-positioned words,
  column reconstruction, ruled tables with merged cells, conservative borderless
  tables and wrapped cells; bold/italic, numbered lists, tagged heading roles and
  `ActualText`; optional repeated header/footer removal. Layout JSON includes
  source runs/words and semantic blocks/lines/cells linked to IR provenance.
- Opt-in native PDF OCR (`pdf-ocr`, CLI `--ocr`) with Rust Hayro rendering and installed Tesseract,
  bounded raster size/output/deadline and configurable languages. WASM now supports
  PDF text/layout/tables; Node and Python expose layout and native OCR options.
  Python gains structured `extract_document_sync`.
- `just eval-pdf`: 20 authored PDF scenes across default/layout modes, including
  column, table, wrapped-cell, tagging and list expectations.
  **Breaking:** exhaustive Rust `MarkkitBuilder` literals must include `pdf_layout`,
  `pdf_remove_repeated_headers`, `pdf_ocr`, and `pdf_ocr_language`; builder methods
  and `..Default::default()` remain valid.

- Public WCXB and AgentDocBench evaluations through Mira (`just eval-public`), with
  pinned/verified corpora, a release-build baseline regression gate, per-type/format
  quality and conversion timings. PR/push runs use a fixed slice; nightly runs cover
  the full development selection after excluding 139 upstream dev/test duplicates.

- `markkit_qa` LLM eval (`just eval-llm`): models answer 23 questions about the eval pages from
  markkit markdown, main-content markdown or raw HTML, scored on correct answers with token usage
  per input. Targets: Meta Muse Spark 1.3 contributor via OpenRouter and Claude Sonnet 5.5;
  key-gated (`OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`, from Doppler).
- XLSB (Excel binary workbook) support in the `spreadsheet` feature, via a new bounds-checked
  reader: values, shared strings, dates and durations, hidden-sheet skipping, row/column caps and
  the workbook title. Previously XLSB returned `UnsupportedFormat`.
- `markkit mcp`: Model Context Protocol server over stdio exposing the `markkit` tool
  (`tools/list`, `tools/call`). URL fetching keeps the SSRF guard; `--no-url` keeps it offline,
  the `extract` limit flags and `--max-output-chars` bound each call.
- EPUB input (`epub` feature, implies `html`, in `all_formats`; `.epub`, `application/epub+zip`, sniffed
  from the `mimetype` entry): spine chapters through the HTML parser, OPF title, DRM-encrypted books
  rejected. New `Format::Epub`, `Error::EpubExtract`, `ExtractionStats::chapters`, `WarningCode::MissingChapter`.
- ODT input (`odt` feature, in `all_formats`; `.odt`, OpenDocument text content type, sniffed from the
  ODF `mimetype`): headings, Title style, bold/italic/strike, links, lists, tables, with the same
  bounded ZIP/XML reader as DOCX. New `Format::Odt`, `Error::OdtExtract`.
- Email input (`email` feature, in `all_formats`; `.eml`, `message/rfc822`): subject as title, From /
  To / Cc / Date, plain-text body (HTML alternative converted when there is no plain part) and an
  attachment list. New `Format::Eml`, `Error::EmailExtract`, `ExtractionStats::attachments`, `WarningCode::EncodingProblem`.
- Jupyter notebook input (`.ipynb`, `application/x-ipynb+json`, nbformat 4), always on: Markdown
  cells, code cells as fenced blocks tagged with the kernel language, text outputs and ANSI-free
  tracebacks; images/HTML outputs skipped. New `Format::Notebook`, `Error::NotebookExtract` and
  `ExtractionStats::cells`.
- CSV and TSV input (`text/csv`, `text/tab-separated-values`, `.csv`, `.tsv`), always on: one GFM
  table, RFC 4180 quoting, `;`/`|`/tab delimiter detection, bounded by `max_sheet_rows` /
  `max_sheet_cols` (`truncated_table` warning). New `Format::Tsv`.
- Plain text input (`text/plain`, `.txt`), always on: paragraphs and hard breaks through the IR,
  UTF-8/UTF-16 BOM decoding, control characters dropped, `invalid_utf8` warning on lossy decode.
- Markdown input (`markdown` feature, in `all_formats`; `text/markdown`, `.md`): re-parsed with
  pulldown-cmark and rendered back, so raw HTML never passes through. Front matter `title:` or the
  first `# ` heading becomes `Extraction::title`. Available in the CLI, Python, Node and WASM packages; `format` serializes as
  `"text"` and `"markdown"`.
- PPTX support behind the new `pptx` feature (included in `all_formats`, so in the CLI and the
  Python/Node bindings): one `## Slide N: <title>` section per slide with bullets, text boxes,
  tables, hyperlinks and speaker notes. Hidden slides are skipped with a `hidden_slide_skipped`
  warning unless `include_hidden_content(true)`. Legacy `.ppt` is detected as the new `Format::Ppt`
  and rejected explicitly. `Error::PptxExtract` reports malformed presentations.
- Nightly cargo-fuzz targets for every parser and the renderer (`crates/markkit/fuzz`, `just fuzz`,
  `.github/workflows/fuzz.yml`), each checking the output-safety oracle.
- HTML page metadata: `extract_document` fills `Extraction::title` (Open Graph, JSON-LD or
  `<title>`) and the new `Extraction::metadata` (description, author, published date, language,
  canonical URL, site name, lead image) from `<meta>`, Open Graph, `<link rel=canonical>` and
  JSON-LD. `markkit extract --json` includes `format`, `title` and `metadata`.
- IR v2: footnotes (`[^1]`), definition lists (`Term` / `:   definition`), task lists (`- [x]`),
  figures with captions, table column alignment (`:---:`) and `colspan`/`rowspan` (laid out on a
  grid; GFM has no spans). HTML maps GitHub and Pandoc footnote markup, `<dl>`, checkbox list items,
  `<figure>`/`<figcaption>` and table spans/alignment. Row-header `<th>` cells in table bodies are
  no longer dropped.
- `Document.ir_version` (`markkit::ir::IR_VERSION = 2`) is serialized with the IR JSON.
- PDF extraction (`pdf` feature, on in the CLI `all_formats` build and the Python/Node bindings):
  the text layer becomes paragraphs, font-size headings and bullet lists, with `/Title` as
  `Extraction::title` and `stats.pages`. Pure Rust (hayro-syntax), no OCR. Fonts map through
  `ToUnicode` CMaps, simple-font encodings and `/Differences`. New warnings `truncated_pdf`,
  `pdf_unmapped_font`, `pdf_no_text`. Encrypted PDFs return `UnsupportedFormat`.
- `Limits` fields `max_pdf_pages` (10 000), `max_pdf_stream_size` (64 MiB) and
  `max_pdf_decoded_size` (256 MiB), also on the builder, as CLI flags (`--max-pdf-pages`, ...),
  Python `Limits(...)` arguments and Node options (`maxPdfPages`, ...). PDF extraction also
  honours `timeout` and `max_output_size`.
- Relative URL resolution: links, images and metadata URLs resolve against the new
  `MarkkitBuilder::base_url` (CLI `--base-url`) and the page's `<base href>`; `extract_url` uses
  the final URL after redirects. Absolute and fragment-only URLs are left unchanged.
- Math: `` $`tex`$ `` and ` ```math ` blocks from MathML (`application/x-tex` annotation), KaTeX and MathJax output.
- IR transforms: `MarkkitBuilder::transform(..)` runs `Transform` passes after parsing and before
  rendering, for every format. Built-ins `transform::NormalizeHeadings` and `transform::DropImages`;
  `transform::from_fn` for closures; `Document::visit` / `visit_mut` to walk the tree.
- Declarative HTML element rules: `MarkkitBuilder::html_rule(".note", ElementAction::BlockQuote { .. })`
  maps elements by CSS selector to skip / unwrap / heading / paragraph / block quote (with title) /
  code / emphasis / text, before the built-in mapping. CLI: `markkit extract --rules rules.json`.
- Pluggable parsers: `MarkkitBuilder::parser(..)` registers a `registry::FormatParser` that handles
  detected formats (e.g. PDF or CSV) or claims inputs by content, before the built-ins. Its IR goes
  through transforms and the shared renderer; panics become the new `Error::Parser`.
- JSON Schema for the IR at `schema/ir.schema.json`; `json-schema` feature adds `markkit::ir::json_schema()`.
- Per-block provenance: `MarkkitBuilder::track_sources(true)` records a `Source` on each IR block
  (HTML element XPath, DOCX body block index, spreadsheet sheet and A1 range) for citations.
- `Markkit::parse_document` / `parse_document_sync` return the IR plus metadata (`ParsedDocument`)
  for any supported format; `ParsedDocument::render()` produces the `Extraction`.
- `tool` feature: `markkit::tool::MarkkitTool`, an LLM agent tool following the Everruns
  toolkit-library contract (builder, OpenAI tool definition, input/output schemas, `tower::Service`,
  single-use `ToolExecution`, `en-US`/`uk-UA` text). One call converts a `url`, `html` or base64
  document to Markdown, with output capped by `max_output_chars`. Example: `examples/agent_tool.rs`.
- `@everruns/markkit-wasm`: browser / edge WebAssembly package (`crates/markkit-wasm`), single-threaded,
  no special headers. `Markkit` class (HTML, DOCX, XLSX/XLS/ODS with validated camelCase options) and
  `MarkkitTool`. Built by `crates/markkit-wasm/scripts/build.sh`, published by `publish-wasm.yml`.
- Node (`@everruns/markkit`): every function takes an optional trailing `options` object with all
  builder settings (selectors, links/images, input, archive and sheet limits) and the URL policy
  (`allowPrivateNetworks`, `allowedHosts`, `maxRedirects`, `maxProcessingSecs`). New
  `extractDocument` / `extractDocumentSync` return Markdown with title, format, warnings, stats and
  page metadata.
- `Markkit::extract_url_document`: `extract_url` with format, title, warnings and stats.
- Main-content detection: `MarkkitBuilder::main_content(true)` (CLI `--main-content`) keeps only
  the article body of a web page, Readability-style, dropping navigation, sidebars, comments, share
  bars and related-link blocks. Off by default; include selectors take precedence; falls back to the
  full page when no article-like block is found.
- Every resource limit is configurable outside Rust: CLI flags (`--max-output-size`, `--timeout`,
  `--max-nesting-depth`, `--max-nodes`, archive / sheet / redirect flags; `--max-size` kept as an
  alias of `--max-input-size`), Python `markkit.Limits(...)` passed as `limits=` to every function,
  and flat Node.js and WASM option keys (`maxOutputSize`, `maxNodes`, `maxNestingDepth`, plus
  `timeout` in Node.js).
- Node.js and WASM options gain `baseUrl` and `mainContent`; Python `extract_html_sync_with_options`
  gains `base_url=` and `main_content=`, matching the core builder.

### Security

- Resource limits on every aspect, in one `markkit::Limits` struct (`MarkkitBuilder::limits(..)` or
  per-field setters). New: `timeout` (default 60 s) now bounds parsing and rendering, not just URL
  fetch; `max_output_size` (128 MiB) stops output amplification (e.g. one wide table row padding
  thousands of rows); `max_nodes` (5 000 000) caps parsed HTML DOM / DOCX XML nodes;
  `max_nesting_depth` (256) is configurable, with a hard ceiling of 512 that keeps deep input off
  the host stack. Violations return `Error::ResourceLimit` naming the limit.
- PDF decompression bombs: every stream in the file is decoded under the PDF size limits before
  the parser runs (object streams included), interpreted content is budgeted so reused form
  XObjects cannot multiply work, and stream filters that cannot be verified are refused.

- `extract_url` (CLI, Python and Node `extract_url` too) now refuses non-public destinations by default:
  loopback, private, link-local / cloud metadata and other reserved addresses, checked on the URL,
  after DNS resolution and on every redirect. Only `http`/`https` are fetched. Redirects are capped
  (`max_redirects`, default 5), the body is bounded by `max_input_size` while streaming, and the whole
  fetch by `max_processing_secs`. New builder options `allow_private_networks(true)` and `allow_host(..)`;
  refusals return the new `Error::UrlBlocked`.
- Markdown output is now escaped: text from documents can no longer emit raw HTML (`<img onerror>`),
  links, emphasis, headings or list markers; code blocks use a fence longer than any backtick run
  inside. Links with schemes other than `http`, `https`, `mailto`, `tel`, `ftp` or relative URLs
  (e.g. `javascript:`) and images other than `http`/`https`/relative/raster `data:image/*` are
  dropped, keeping their text. URLs percent-encode `( ) < > \` and spaces.
- Markdown structure from documents can no longer break out of its container: code blocks in table
  cells and headings are flattened to one line, list item bodies are indented by the marker width
  (nested content under `1.` items now nests correctly), and nested links render as text.
- The JSON IR of DOCX and spreadsheet tables now holds raw text (pipes were pre-escaped before).
- Math TeX (taken from page markup) renders as code, GitHub's `` $`tex`$ `` and ` ```math `
  forms, instead of `$tex$` / `$$`, so it can no longer emit raw HTML or links in plain GFM.
- XLS files with truncated or inconsistent BIFF records (found by fuzzing) are rejected with an
  error instead of aborting the process inside calamine. Formula token streams are ignored
  (cached values were already the only thing rendered).
- Hidden content is skipped by default as a prompt-injection defence: HTML elements with `hidden`,
  `aria-hidden="true"` or inline `display:none` / `visibility:hidden` / `opacity:0` / `font-size:0`,
  `<template>`, and DOCX hidden (`w:vanish`) runs (warning `hidden_content_skipped`). Opt back in
  with `include_hidden_content(true)`.

### Added

- `markkit-bench` harness (`just bench`): per-case latency, ops/s, throughput, heap allocations and
  peak heap, plus process peak RSS, over a generated HTML/DOCX/XLSX/ODS corpus. Runs are saved as
  JSON + Markdown in `crates/markkit-bench/results/` and committed.

### Changed

- **Breaking:** `Error::ResourceLimit` carries a `LimitExceeded { kind: LimitKind, detail }` instead of
  a `String`. `LimitKind` names the `Limits` field (`MaxInputSize`, `Timeout`, `MaxArchiveEntrySize`,
  ...); `Error::limit_kind()` returns it. `ResourceLimit(_)` patterns and the error message are unchanged.
- DOCX uses far less memory: body blocks are converted while `document.xml` is parsed and freed
  right after, and the XML tree is compact (interned names and values, exact-size lists). A 1.5 MB
  `document.xml` peaks at 3.9 MiB instead of 18.5 MiB, with half the allocations. Markdown
  rendering allocates less for every format.
- HTML peak memory down about 35% and allocations about halved on large pages (DOM arena
  pre-sized, inline node lists sized to their content, no copy of text before whitespace
  collapsing).
- Spreadsheets make a third fewer allocations per cell (XLSX values are formatted without an
  intermediate copy and trimmed in place).
- Dependencies: `tokio` is optional, pulled in only by `http_client` and `tool`, so default and
  `docx,spreadsheet` builds no longer link it. CI checks both trees. `serde_json` stays required
  (always-on `.ipynb` input).
- **Breaking**: limit fields moved from `MarkkitBuilder` to `MarkkitBuilder::limits`
  (`config().max_input_size` → `config().limits.max_input_size`); `max_processing_secs` field is
  now `limits.timeout: Duration`. Builder setters are unchanged, plus new `timeout`,
  `max_output_size`, `max_nodes`, `max_nesting_depth`, `limits`. HTML nesting now flattens at depth
  256 (was 200).
- **Breaking (features):** `http_client` is no longer a default feature; the default build pulls in
  no HTTP/TLS stack. Library users calling `extract_url` add `features = ["http_client"]`. The CLI and
  the Python/Node packages still enable it, so their `extract_url` is unchanged.
- **Breaking:** `Error` is `#[non_exhaustive]` (new `Error::Transform`); matches need a `_` arm.
- **Breaking:** `Extraction::warnings` and `ParsedDocument::warnings` are `Vec<Warning>`
  (`code: WarningCode` + `detail: String`) instead of `"code: detail"` strings, so callers can match
  on the code. `Warning`'s `Display` keeps the old string form; JSON serializes
  `{"code": "truncated_sheet", "detail": "..."}`. The agent tool output is unchanged.
  Node and WASM `extractDocument` return `warnings` as `{ code, detail }` objects too.
- `Markkit` implements `Clone` and `Debug`.
- **Breaking (IR API):** `Node`, `Document`, `ListItem` and the new IR structs are `#[non_exhaustive]`;
  matches need a `_` arm and structs are built with constructors. `Node::Table` cells are now
  `TableCell` (`children`, `colspan`, `rowspan`) with an `alignments` field. Block variants gain a
  `source` field (use `..` in patterns, `Node::paragraph`/`Node::heading` to construct). DOCX `gridSpan` is
  carried as `colspan`.
- `markkit-eval` is now a [mira](https://github.com/everruns/mira) eval study. `just eval` runs
  `markkit_extract`, an offline extraction-quality eval over ten realistic HTML pages scored for
  completeness, accuracy, formatting and noise (needs `cargo install mira-cli`). A `mode` axis
  compares default extraction with `main_content`; dated results are committed in
  `crates/markkit-eval/results/`.
- Design docs moved from `specs/` to an OKF v0.2 knowledge bundle in `knowledge/`, validated in CI.
- CI workflows declare read-only default permissions and do not persist checkout credentials.
- CI runs every example; criterion benchmarks run with `just bench-criterion`.
- README, SECURITY and binding docs corrected: Python module is `markkit`.
- Dependencies: drop unused `async-trait`, `futures`, `regex`, `unicode-segmentation`, `encoding_rs`,
  `base64`, `mime`, `lol_html` (core) and `tracing-subscriber`, plus unused deps of the CLI, bindings
  and stub crates. Upgrade scraper 0.29, html5ever 0.40, quick-xml 0.42 (now a single version shared
  with calamine), pyo3 0.30, criterion 0.8. The `logging` feature is reserved and enables only `tracing`.

### Fixed

- HTML: deeply nested input no longer costs quadratic time. 687 KiB of nested `<div>`s took
  12.6 s and 292 KiB of unclosed nested tables ran past the 60 s timeout; tags nested past
  `max_nesting_depth` are now dropped (text kept) before html5ever parses, so both take
  milliseconds.
- HTML: rows of nested tables are no longer copied into every enclosing table (output grew 4x
  per nesting level).
- HTML: text flattened past `max_nesting_depth` no longer includes `<script>`, `<style>`