---
type: Subsystem Design
title: Format Support
description: Supported and planned formats, bytes-in API, format detection, DOCX, spreadsheet, PDF, plain text, Markdown, CSV/TSV, Jupyter notebook, email, ODT, EPUB and DocLang mapping.
tags:
  - markkit
  - formats
  - docx
  - spreadsheet
  - pdf
  - detection
  - markdown
  - csv
  - notebook
  - email
  - odt
  - epub
  - doclang
  - rtf
---

# Format Support

## Supported Formats

### Tier 1 (Core)
- **HTML/XHTML**: Full support via html5ever into markkit's own arena DOM and CSS selector matcher (`html` feature, default)
- **Plain text**: Always on, no dependencies (`text/plain`, `.txt`, `.text`)
- **Email** (`email`): `.eml` / `message/rfc822` via Markkit's own bounded MIME reader (`eml/mime.rs`; charsets via `encoding_rs`)
- **Jupyter notebooks**: Always on, serde_json (`application/x-ipynb+json`, `.ipynb`; nbformat 4)
- **CSV / TSV**: Always on, no dependencies (`text/csv`, `application/csv`, `.csv`; `text/tab-separated-values`, `.tsv`, `.tab`)

### Tier 2 (Feature-gated)
- **DOCX** (`docx`): Word documents via markkit's own bounded ZIP reader + `quick-xml` (no docx-rs)
- **PPTX/PPTM/PPSX/POTX** (`pptx`): presentations via the same direct reader
- **EPUB** (`epub`, implies `html`): EPUB 2/3 chapters through the HTML parser
- **ODT** (`odt`): OpenDocument text via the same bounded ZIP + `quick-xml` reader as DOCX
- **ODP/OTP** (`odt`): OpenDocument presentations through the ODT reader (same styles, paragraphs, lists, tables)
- **DocLang** (`doclang`): DocLang XML (`.dclg`, `.dclg.xml`, `application/vnd.doclang.document+xml`) via the bounded `quick-xml` tree
- **DOC** (`doc`): Word 97-2003 binary via markkit's own piece-table reader on the in-crate OLE2 reader (`ole.rs`); text first, windows-1252 pieces via `encoding_rs`
- **PPT** (`ppt`): PowerPoint 97-2003 binary via markkit's own bounds-checked record reader on the in-crate OLE2 reader; text first
- **RTF** (`rtf`): Rich Text Format (`.rtf`, `application/rtf`, `text/rtf`) via markkit's own tokenizer; code pages through `encoding_rs`
- **XLSX/XLSM, XLSB, XLS, ODS** (`spreadsheet`): Workbooks to Markdown tables via markkit's
  own readers (streamed SpreadsheetML, BIFF12, BIFF8/BIFF5 on the in-crate OLE2 reader, streamed ODS
  `content.xml`); no third-party spreadsheet crate
- **Markdown** (`markdown`): Re-parsed with pulldown-cmark into the IR and rendered back (`text/markdown`, `text/x-markdown`, `.md`, `.markdown`, `.mdown`, `.mkd`, `.mkdn`)
- **PDF** (`pdf`): Text/layout, reading order and tables via hayro-syntax (pure Rust); Standard-handler encryption (RC4, AES-128/256) decrypted with the empty or `pdf_password` password. Native OCR is opt-in with `pdf-ocr` and installed helpers

## Bytes-in API

```rust
pub struct DocumentHint<'a> { pub content_type: Option<&'a str>, pub file_name: Option<&'a str> }

impl Markkit {
    pub async fn extract_document(&self, bytes: &[u8], hint: DocumentHint<'_>) -> Result<Extraction>;
    pub fn extract_document_sync(&self, bytes: &[u8], hint: DocumentHint<'_>) -> Result<Extraction>;
}

pub struct Extraction {           // #[non_exhaustive]
    pub markdown: String,
    pub title: Option<String>,    // see "Document titles" below
    pub format: Format,
    pub warnings: Vec<Warning>,   // { code: WarningCode, detail: String }; Display "<code>: <detail>"
    pub stats: ExtractionStats,   // pages / sheets / rows / paragraphs / tables (Option each)
    pub metadata: Metadata,       // HTML page metadata, see HTML Extraction; empty otherwise
}
```

Non-empty `markdown` always ends with exactly one `\n` (POSIX text convention; outputs
concatenate cleanly); an empty document renders `""`. This is intended and stable.

### Document titles

| Format | Source |
|---|---|
| HTML | `og:title` / JSON-LD / `<title>` (see [HTML Extraction](html-extraction.md)) |
| DOCX | `docProps/core.xml` `dc:title` (via `_rels/.rels`), else the first `Title`-style paragraph |
| XLSX, XLSB | `docProps/core.xml` `dc:title` |
| ODS | `meta.xml` `dc:title` |
| PPTX | `docProps/core.xml` `dc:title`, else the first slide title |
| DOC | `\u{5}SummaryInformation` `PIDSI_TITLE` |
| PPT | `\u{5}SummaryInformation` `PIDSI_TITLE`, else the first slide title |
| XLS | `\u{5}SummaryInformation` property set, `PIDSI_TITLE` (code page aware: 1200 UTF-16, UTF-8, else Latin-1) |
| PDF | `/Info /Title` (UTF-16BE with BOM, else PDFDocEncoding) |

Whitespace is collapsed, titles are capped at 1024 characters, and a missing or
malformed property part yields `None` without failing the extraction.

`extract_bytes(bytes, content_type)` delegates to `extract_document_sync` and returns
only the Markdown. Parsing is CPU-bound; async callers should use the sync variant in
`spawn_blocking`.

Warning codes (`WarningCode`, serialized `snake_case`): `truncated_sheet`,
`hidden_sheet_skipped`, `sheet_error`, `hidden_slide_skipped`, `slide_error`, `truncated_pdf`,
`pdf_unmapped_font`, `pdf_no_text`, `pdf_rtl_uncertain`, `invalid_utf8`, `hidden_content_skipped`, `malformed_csv`,
`truncated_table`, `encoding_problem`, `missing_chapter`, `truncated` (agent tool only) and `other` (custom parsers). Callers match on
`code`; `detail` is for humans and may change.

`Markkit` is `Clone + Debug + Send + Sync` and holds only its configuration, so embedders can
clone it per task instead of wrapping it in an `Arc`.

## Format Detection

Priority order (`Format::detect`):
1. Content type (`DocumentHint::content_type`; parameters ignored). XLSB
   (`application/vnd.ms-excel.sheet.binary.macroEnabled.12`) is matched before the
   generic `ms-excel.sheet` → XLSX rule. `application/vnd.ms-powerpoint.*.macroEnabled.12`
   is PPTX; bare `application/vnd.ms-powerpoint` is legacy PPT. Generic types such as
   `application/octet-stream` map to `Unknown` and fall through.
2. File extension (`DocumentHint::file_name`; URL query/fragment ignored).
3. Magic bytes (`Format::sniff`):
   - `PK\x03\x04` ZIP: ODF/EPUB `mimetype` entry → ODS, ODT, ODP or EPUB; `word/document*` → DOCX;
     `xl/workbook.bin` → XLSB; `xl/workbook.*` → XLSX; `ppt/presentation.*` → PPTX (part names are stored
     uncompressed, so no archive parsing is needed for detection).
   - OLE2 (`D0 CF 11 E0`): UTF-16 `WordDocument` stream → DOC; `PowerPoint Document` →
     PPT; `Workbook`/`Book` → XLS.
   - `%PDF-` within the first 1 KiB → PDF.
   - `<!doctype html`, `<html`, `<head`, `<body` (after BOM/whitespace) → HTML.
   - Root `<doclang` after BOM, XML declaration, comments and whitespace (first 1 KiB) → DocLang.
   - `{\rtf` after BOM and whitespace → RTF.

Plain text, Markdown, CSV/TSV, notebooks and email are never sniffed: they need a content type or extension, so
unlabelled bytes stay `UnsupportedFormat` rather than rendering binary as text.

Spreadsheet parsing re-sniffs the container (XLSX vs XLS vs ODS), so a workbook
mislabelled as another Excel type still parses.

## Custom Parsers

`MarkkitBuilder::parser(p)` registers a `registry::FormatParser`
(`name`, `formats() -> &[Format]`, `claims(bytes, hint) -> bool`,
`parse(bytes, &MarkkitBuilder) -> Result<ParsedDocument>`). In
`parse_document` / `extract_document`, after the `max_input_size` check:

1. first registered parser whose `claims` is true (new formats without a
   `Format` variant), else
2. first registered parser listing the detected `Format` (fill PDF/CSV/... or
   replace a built-in), else
3. the built-in parser for the detected format.

A panic in a custom parser becomes `Error::Parser`; its errors pass through.
The deadline is checked when it returns and `max_output_size` bounds the render.
Transforms run on its IR and the shared renderer produces the Markdown.
Custom parsers see untrusted bytes and own their resource limits (they get
the builder, so they can honour the configured ones). `ParsedDocument::new`
is public for them.

## DOCX Mapping

| WordprocessingML | Markdown |
|---|---|
| `Title` style / `HeadingN` (id or name `heading n`, via `basedOn`) / `outlineLvl` | `#`..`######` (levels > 6 clamp to 6) |
| Paragraph | Paragraph (empty paragraphs dropped) |
| `w:b`, `w:i`, `w:strike`/`w:dstrike` (`w:val="0"/"false"` = off) | `**`, `*`, `~~`; adjacent identical runs merged, edge whitespace moved outside |
| `w:hyperlink` (`r:id` relationship target, or `w:anchor`) | `[text](url)` / `[text](#anchor)`; spaces → `%20` |
| `w:numPr` (direct or via style) + numbering.xml `numFmt` | `-` for `bullet`/`none`, `1.` otherwise; nested by `ilvl`; no numbering part → bullets |
| `w:tbl` | GFM table, first row = header, `gridSpan` pads empty cells, nested tables flattened, pipes escaped |
| `w:br` / `w:cr` | Hard line break (page/column breaks ignored); `w:tab` → space |
| `w:ins`, `w:sdt`, `w:smartTag`, `w:customXml`, `w:fldSimple` | Unwrapped |
| `m:oMathPara` alone in a paragraph / other `m:oMath` (Office Math) | `MathBlock` / inline `Math`, as TeX: `f`→`\frac`, `sSup`/`sSub`→`^{}`/`_{}`, `rad`→`\sqrt`, `nary`→`\sum`/`\int` with limits, `d`→`\left…\right`, `func`→`\sin …`, `m`→`matrix`, `eqArr`→`aligned`, accents/bars; Greek and operators → TeX commands; `m:nor` runs → `\text{}`; unknown elements keep their text; 64 KiB TeX cap per equation |
| `w:del`, `w:instrText`, drawings/text boxes, comments, headers/footers, footnotes | Skipped |
| Runs with direct `w:vanish` (hidden text) | Skipped with `hidden_content_skipped` unless `include_hidden_content(true)` |

The main part is located through `_rels/.rels` (fallback `word/document.xml`); styles and
numbering through the main part's relationships. Body blocks (`w:p`, `w:tbl`, ...) are
converted while the main part streams by (`xml::Pull`): no XML tree is built for any DOCX
part, so memory follows the IR being produced, not the markup. Only Office Math elements
are collected as small trees for the TeX converter. Limits are the same as the tree
builder's (nesting depth, `max_nodes` per start tag/text, deadline), and a differential
test checks that `Pull` and `xml::parse` agree on random input.

## PPTX Mapping

| PresentationML | Markdown |
|---|---|
| `p:sldIdLst` order (via `ppt/_rels/presentation.xml.rels`) | One `## Slide N: <title>` section per slide (`## Slide N` without a title) |
| Title / centered-title placeholder | Slide heading text (multi-paragraph titles joined with spaces) |
| Body / content placeholder (`ph` with `type="body"`, `obj` or no type) | Bulleted list, nested by `a:pPr@lvl` (0–8); `a:buNone` paragraphs stay paragraphs |
| Text box / other placeholders (subtitle, footer, ...) | Paragraphs; paragraphs with `a:buChar`/`a:buBlip` become bullets |
| `a:buAutoNum` (`startAt`) | Ordered list |
| `a:rPr` `b`, `i`, `strike` (≠ `noStrike`) | `**`, `*`, `~~` (shared run merging with DOCX) |
| `a:hlinkClick r:id` → external relationship | `[text](url)`; internal jumps (slide links) stay plain text |
| `a:br` | Hard line break |
| `a:tbl` in a graphic frame | GFM table, first row = header, `gridSpan`/`rowSpan` kept, `hMerge`/`vMerge` continuation cells dropped |
| `p:grpSp`, `mc:AlternateContent` | Walked in document order (first branch) |
| `mc:AlternateContent` in `a:p` whose `mc:Choice` holds `a14:m` Office Math | Inline `Math` (TeX, same mapping as DOCX); the picture fallback is dropped |
| Notes slide body placeholder | `### Notes` section after the slide, only with `include_slide_notes(true)` (default off: presenter-only text) |
| `p:sld@show="0"` | Skipped with `hidden_slide_skipped` unless `include_hidden_content(true)` |
| U+200B zero-width space, U+FEFF in run text | Dropped (PowerPoint leaves them at paragraph ends; invisible, break exact matching) |
| Pictures, charts, SmartArt, media, comments, masters/layouts | Skipped |

A slide whose relationship is dangling or whose part is missing emits `slide_error`; the
other slides still render. `stats.pages` counts rendered slides, `stats.tables` tables.

## ODT Mapping

| OpenDocument text | Markdown |
|---|---|
| `text:h` (`outline-level`, default 1) / paragraph style with `default-outline-level` | `#`..`######` (clamped) |
| Paragraph style `Title` (name or display name, via parents) | `#`, and the title fallback after `meta.xml` `dc:title` |
| `text:p` | Paragraph (empty dropped) |
| `text:span` style: `font-weight` bold/≥600, `font-style` italic/oblique, `text-line-through-style` ≠ none | `**`, `*`, `~~`; adjacent equal runs merged, edge whitespace outside |
| `text:a xlink:href` | `[text](url)`, spaces → `%20` |
| `text:list` + `list-level-style-number` / `-bullet` | `1.` / `-`, nested by level; a directly following bullet list (or numbered list with `continue-numbering` / `continue-list`) continues the previous one, and an item holding only a nested list nests under the previous item |
| `table:table` (incl. header rows, row groups) | GFM table, first row header, covered cells empty, nested tables flattened, pipes escaped |
| `text:s c=N` (≤ 64), `text:tab`, `text:line-break` | Spaces, space, hard break |
| `text:section`, fields | Unwrapped |
| `draw:frame` > `draw:object` formula (embedded `Object N/content.xml` MathML, or inline `math:math`) | Inline math; a paragraph of formulas only → `MathBlock`s. MathML → TeX (`mathml.rs`; `application/x-tex` annotation preferred, StarMath annotation ignored); non-formula objects (charts) skipped |
| Notes, annotations, tracked changes, other frames/drawings, table of contents, bookmarks | Skipped |
| Hidden: style chain with `text:display="none"`, `text:section text:display="none"`, `text:hidden-text`, `text:hidden-paragraph` | Skipped with `hidden_content_skipped` unless `include_hidden_content(true)` |

Styles come from `styles.xml` and both automatic-style containers; parent chains stop after
16 hops (cycles terminate). Repeated columns/rows are capped by `max_sheet_cols` /
`max_sheet_rows`; trailing empty cells and rows (producers pad to 1024 columns and ~1M rows)
are dropped, and `truncated_table` is emitted only when a non-empty cell was cut. Text is
kept raw in the IR and escaped by the renderer (S17).

ODT and ODP parts stream through `xml::Pull`, like DOCX: no XML tree is built. `styles.xml`
is read first, then `content.xml` in one pass that collects its automatic styles and
converts the body when reached. A style defined after the body (non-conforming, but legal
XML) makes the body convert a second time with every style known, so output matches a
whole-document lookup; within a part the first definition of a name wins, and
`content.xml` styles override `styles.xml`. Embedded formula objects are read lazily when
a frame refers to them (still at most `MAX_FORMULA_OBJECTS`). Because `styles.xml` is read
before `content.xml`, a limit hit in both names `styles.xml`.

## DocLang Mapping

DocLang is the LF AI & Data XML document markup (spec and XSD:
github.com/doclang-project/doclang; read against v0.12). Producers are mostly
vision-language models, so input is lenient-read; decisions are at the top of
`src/doclang.rs`. Mapped onto existing IR nodes (no DocLang node in the IR):

| DocLang | IR |
|---|---|
| `heading` / `field_heading` (`level`, default 1) | `Heading` |
| `text`, virtual text, `chapter` | `Paragraph`; nested `text` with `href` → `Link` (`preserve_links`) |
| `bold` / `italic` / `strikethrough` | same; `underline`, `superscript`, `subscript`, `handwriting`, `rtl` keep text only |
| `code` / `formula` | `CodeBlock` (language from `label`) / `MathBlock`; inline inside a text block |
| `list` + `ldiv` (+ `marker`, `checkbox`) | `List` (ordered by `class`, start from first numeric marker, task items) |
| `table` / `index` / `tabular` (OTSL) | `Table`; `lcel`/`ucel` spans, first row header when it has `ched`/`corn` |
| `picture` (`src`, `description`, `caption`) | `Figure` with `Image` (`preserve_images`) and caption |
| `caption` on table/code/formula/list | `Figure` caption |
| `field_item` with `key`/`value`/`hint` | one paragraph: **key** value; value (hint) |
| `track` cues (`bdiv`, times, `voice`) | paragraph per turn: `[mm:ss–mm:ss] **voice**: text` |
| `footnote` | paragraphs (no reference syntax in DocLang) |
| `redaction` | its text, or `(redacted)` |
| `group`, `surface`, `field_region`, unknown elements | read through |

Skipped: element-head metadata (`location`, `label`, `thread`, `xref`,
`layer`, `summary`, `custom`), document `head`/`meta`, furniture
(`page_header`, `page_footer`, `layer` furniture/background), track media
(`cover`, `frame`, `audio`). Fragments sharing a `thread_id` merge when adjacent
after furniture and page breaks are skipped. `version` outside 0.x warns
(`other`). Stats: `pages` (with `page_break`s), `paragraphs`, `tables`. With
`track_sources`, top-level blocks carry `Source::index` (body element) and
`Source::page`. Native DocLang output and a DocLang-preserving IR (the closed
draft PR #92) were not adopted: IR stays format-neutral.

## DOC Mapping

`src/doc.rs`, per [MS-DOC]: FIB → table stream (`0Table`/`1Table` by `fWhichTblStm`) → CLX piece table; PAPX/CHPX FKPs for properties. A FIB with no CLX entry (bare `FibBase`, written by some generators) is read as the `fcMin..fcMac` byte range in the code page of `FibBase.lid` (Shift_JIS when only `fFarEast` is set), as plain paragraphs. No DOC crate. Rich-text helpers shared with RTF live in `richtext.rs`.

| DOC | IR / Markdown |
|---|---|
| Piece table, first `ccpText` characters | Main document text; footnotes, headers, comments, text boxes skipped |
| Compressed piece / UTF-16 piece | windows-1252 / UTF-16LE |
| `\r`, `\x0c` | Paragraph end (empty paragraphs dropped) |
| Style `sti` 1-9, or style named `Title` / `heading N`; else `sprmPOutLvl` 0-5 | Heading (level clamped to 6) |
| `sprmPIlfo` > 0, `sprmPIlvl` | Bulleted list item nested by level (numbering formats not read) |
| `\x07` cell mark; row mark (`sprmPFTtp`, or empty cell right after a cell mark); `sprmPFInTable` paragraphs join their cell | GFM table, first row header, 256 columns max |
| `\x13 HYPERLINK "url" \x14 result \x15` | Link; other fields keep only their result; nesting tracked to 16 |
| `sprmCFBold` / `sprmCFItalic` / `sprmCFStrike` | `**` / `*` / `~~` |
| `\x0b` / tab / `\x1e` | Hard break / space / `-`; other controls dropped |
| `sprmCFVanish` | Skipped with `hidden_content_skipped` unless `include_hidden_content(true)` |
| `fEncrypted`, `nFib` < 0xC1 (Word 6/95) | `DocExtract` error |
| Pictures, drawings, OLE objects, macros | Never read |

## PPT Mapping

`src/ppt.rs`, records per [MS-PPT] read from the `PowerPoint Document` stream; no PPT crate.

| PPT | IR / Markdown |
|---|---|
| `Current User` → `UserEditAtom` chain → `PersistDirectoryAtom`s (newest wins) → `DocumentContainer` | Slide lookup; broken chain → first top-level `DocumentContainer`, slide-list text only |
| `SlideListWithTextContainer` (instance 0) order | One `## Slide N: <title>` section per slide |
| Text type Title / CenterTitle (first one) | Slide title (paragraphs joined with spaces) |
| Text type Body / CenterBody / HalfBody / QuarterBody | Bulleted list, one item per paragraph (`\r`); level 0 (`StyleTextPropAtom` not read) |
| Other text (slide list or text boxes in the slide drawing) | Paragraphs |
| `SlideAtom.notesIdRef` → notes list → `NotesContainer` Notes text | `### Notes` paragraphs, only with `include_slide_notes(true)` |
| `TextCharsAtom` / `TextBytesAtom` | UTF-16LE / Latin-1; `\x0b` → hard break; controls dropped |
| `SlideShowSlideInfoAtom.fHidden` | Skipped with `hidden_slide_skipped` unless `include_hidden_content(true)` |
| `\u{5}SummaryInformation` title | Extraction title |
| Encrypted (`EncryptedSummary` stream or encrypted `CurrentUserAtom` token) | `PptExtract` error |
| Pictures, charts, tables (grouped shapes), OLE objects, macros, masters | Skipped |

## RTF Mapping

`src/rtf.rs`, a byte tokenizer (groups, control words, `\'hh`, `\uN`); no RTF crate.

| RTF | IR / Markdown |
|---|---|
| `\par`, `\sect` | Paragraph (empty ones dropped); `\pard` resets paragraph properties |
| `\outlinelevelN`, or `\sN` whose stylesheet name is `heading N` / `Title` | Heading (level N+1, clamped to 6) |
| `\ls` / `\ilvlN` (or `\pnlvl*`) | List item, nested by level; ordered when the `\listtext`/`\pntext` marker has a digit or a single letter |
| `\intbl` … `\cell` … `\row` | GFM table, first row header, rows padded, 256 columns max; `\nestcell` flattened to text |
| `{\field{\*\fldinst HYPERLINK "url" [\l "anchor"]}{\fldrslt …}}` | Link (`#anchor` for `\l` only) |
| `\b`, `\i`, `\strike`/`\striked`; `\plain` resets | `**`, `*`, `~~` |
| `\line` / `\tab` / `\~` | Hard break / space / space; `\emdash` `\endash` `\bullet` quotes → Unicode |
| `\'hh` | Byte in the current font's `\fcharset` code page (or `\cpgN`), else `\ansicpgN`, else windows-1252 (`\mac`, `\pc` honoured) |
| `\uN` (negative = UTF-16 unit + 65536) | Unicode char; the next `\ucN` (default 1) fallback chars skipped |
| `{\info{\title …}}` | Extraction title |
| `\v` hidden text | Skipped with `hidden_content_skipped` unless `include_hidden_content(true)` |
| Font/colour/style/list tables, `\pict`, `\object`, headers/footers, footnotes, annotations, bookmarks, unknown `\*` destinations | Skipped |

## ODP Mapping

Presentations go through the ODT reader (`odt.rs`, `OdfKind::Presentation`), so styles,
paragraphs, lists, tables, links, hidden text and limits behave as in ODT.

| OpenDocument presentation | Markdown |
|---|---|
| `draw:page` (document order) | One `## Slide N: <title>` section per page (`## Slide N` without a title), like PPTX |
| `draw:frame presentation:class="title"` | Slide heading text (paragraphs joined with spaces); first title is the document title fallback after `dc:title` |
| Other `draw:frame` > `draw:text-box` (outline, subtitle, free text) | Blocks as in ODT: `text:list` → lists (ordered by list style), `text:p` → paragraphs |
| `draw:frame` > `table:table` | GFM table, as in ODT |
| `draw:custom-shape`, `draw:rect`, `draw:ellipse`, ... with text | Paragraphs |
| `draw:g` | Walked in order (depth bounded by the XML cap) |
| `presentation:notes` > `notes` frame | `### Notes` section after the slide, only with `include_slide_notes(true)` |
| Page style with `presentation:visibility="hidden"` | Skipped with `hidden_slide_skipped` unless `include_hidden_content(true)` |
| U+200B zero-width space, U+FEFF in text (ODT too) | Dropped, as in PPTX |
| Header/footer/date/page-number placeholders, images, charts, media, master pages | Skipped |

`stats.pages` counts rendered slides, `stats.tables` tables. Errors are `Error::OdpExtract`.

## EPUB Mapping

- Package: `META-INF/container.xml` first rootfile, else the only `.opf` entry; OPF
  `dc:title` is the title.
- Spine order, `linear="no"` items (covers, notes) skipped, each document once (a spine
  repeating one item cannot multiply output); only (X)HTML manifest items are read.
- Each chapter goes through the HTML parser (same stripping and config as web pages);
  chapters are separated by `---`. `stats.chapters` counts rendered chapters. Package XML
  and all chapters share one `Limits` budget (nodes, timeout, depth); hidden-content
  rules (S20) apply per chapter.
- hrefs resolve against the OPF directory, percent-decoded; paths escaping the archive
  root are ignored. Missing manifest items or entries emit `missing_chapter`.
- A spine document listed in `META-INF/encryption.xml` (DRM) is `Error::EpubExtract`;
  font obfuscation alone is fine. Images, CSS, fonts, NCX/nav documents outside the spine
  are not read.

## Spreadsheet Mapping

- One `## <Sheet name>` section per non-empty worksheet, in workbook order, followed by a
  GFM table. The first non-empty row is the header; fully empty rows and leading empty
  columns are dropped. A sheet with a single non-empty row has no header: its columns
  are labelled with their Excel letters (`| C | D |`) and the row renders as data
  (counted in `stats.rows`).
- The XLSX workbook part comes from the `_rels/.rels` officeDocument relationship, falling
  back to `xl/workbook.xml` when it is missing or dangling (hand-built files).
- Every spreadsheet XML part streams through `xml::Pull` or `xmlstream` (no XML tree):
  workbook, styles, relationships and core properties keep the former tree lookups (first
  `workbook` in document order, else the top level; first `sheets`, `numFmts`, `cellXfs`),
  and malformed styles or relationships still read as empty.
- Only cached values render; formulas are never evaluated or decoded. XLS reads NUMBER,
  RK, MULRK, LABELSST, LABEL, RSTRING, BOOLERR and FORMULA results (BIFF3–8 record ids);
  BIFF5 text uses the workbook CODEPAGE. Encrypted XLS (FILEPASS) is an error.
- Cells: numbers without trailing `.0` for integers; booleans `true`/`false`; dates as
  `YYYY-MM-DD[ HH:MM:SS]`, durations `H:MM:SS`; errors as Excel shows them (`#DIV/0!`).
  Pipes are escaped (`\|`), line breaks flattened to spaces.
- Caps: `max_sheet_rows` (10 000 data rows) and `max_sheet_cols` (256); exceeding either
  emits a `truncated_sheet` warning.
- Hidden / very hidden sheets are skipped with `hidden_sheet_skipped` unless
  `include_hidden_sheets(true)`. Chart, dialog and macro sheets are skipped.
- XLSB: sheets from `xl/workbook.bin` (`BrtBundleSh`) resolved through
  `xl/_rels/workbook.bin.rels`; shared strings from `xl/sharedStrings.bin`; dates and
  durations from the cell XF's number format in `xl/styles.bin` (built-in date ids or custom
  codes with date/time tokens; `[h]`-style elapsed codes are durations). A missing or
  truncated sheet part emits `sheet_error` and the other sheets still render. Sheet data
  starts at `BrtBeginSheetData` or, when a writer omits it, at the first `BrtRowHdr`.
- Only cached cell values are read: formulas are not evaluated, VBA/XLM macros are never
  executed or rendered.

## PDF Mapping

Text and spatial structure (`crates/markkit/src/pdf/`); optional native OCR. Base mappings:

| PDF | Markdown |
|---|---|
| `Tj` / `TJ` / `'` / `"` runs on one baseline, moving right | One line; gaps > 0.15 em and `TJ` adjustments < −200 become spaces |
| Consecutive lines | One paragraph, unless the vertical step exceeds 1.3× the page's most common line pitch, the text moves up (new column), or the size changes by > 15% |
| `letter-` at line end + lowercase next line; soft hyphen | Joined without the hyphen |
| Paragraph ≤ 3 lines, ≤ 200 chars, size ≥ 1.2× body size (size with most characters) | Heading; distinct heading sizes, largest first, map to `#`..`######` |
| Line starting `•`, `●`, `▪`, `◦`, `‣`, `∙`, `■` or `–` + space | Unordered list item (consecutive items merge) |
| Form XObjects (`Do`) | Followed with their matrix and resources; depth 8, cycles skipped |
| Pages | Paragraphs never cross pages; no page separators |
| `pdf_pages("1,3-5")` | Only those pages, in the order given (`2-` = to the end, `3,1` reorders); numbers stay the original ones in `Source::page` and layout. Past the end or a repeated page: `Error::PdfExtract`. Ranges are never expanded beyond `max_pdf_pages`; text form capped at 4 KiB |
| `split_pages(true)` | `Extraction::pages`: per page `page`, `width`, `height` (display points), `markdown` (top-level blocks starting on that page), `has_text`. Page Markdown shares `max_output_size` with the whole-document Markdown |
| `pdf_layout_mode` | `auto` (default): everything above. `raw`: one line per baseline top to bottom, no column or table inference. `columns`: column order and ruled tables only. `tables`: borderless/gutter tables without numeric or header evidence. Modes only switch passes off or loosen them, so limits are unchanged |
| `/Info /Title` | `Extraction::title` (UTF-16BE / PDFDocEncoding decoded) |
| `track_sources(true)` | `Source::page` (1-based) on each top-level block |
| `/Link` annotation with `/A << /S /URI >>` (`http`, `https`, `mailto` only) | Words whose centre lies in a `/QuadPoints` quad (else `/Rect`) become `[text](url)`; a link wrapped across lines stays one link |
| Other link actions (`GoTo`, `GoToR`, `Launch`, `JavaScript`, named), other schemes | Text kept plain; actions never executed |
| `/Outlines` item (explicit, `/Dests` or `/Names` name-tree destination) | A single line on the destination page equal to the title (whitespace/case-insensitive) becomes a heading at the outline depth (clamped to 6); tagged `/Hn` wins |
| Images, other annotations, form fields | Skipped |

Code length comes from the font: one byte in simple fonts; in Type0 fonts the codespace
of the `/Encoding` CMap (Identity: two bytes; embedded stream: its own ranges; with
`pdf-cjk`, a predefined Adobe CMap's ranges, or the `usecmap` base's when an embedded stream
has none). Real files declare wrong `ToUnicode` codespaces, so that one only counts for any
other encoding (unknown names, missing); without any, two bytes. Invalid
codes take the length of the range matching most leading bytes, then of the shortest.

Unicode per font, in order: `ToUnicode` CMap (`bfchar`, `bfrange` incl. arrays); simple fonts: `/Encoding` (WinAnsi, MacRoman, Standard)
+ `/Differences` glyph names (AGL subset, `uniXXXX`, `uXXXX`, `a_b` ligatures, `.suffix`
stripped); otherwise WinAnsi. Type0 fonts map codes to CIDs through their `/Encoding`
(Identity; embedded `cidrange`/`cidchar`; with `pdf-cjk` any of the 65 predefined Adobe CMaps
bundled in `pdf/cmaps.bin`, e.g. `90ms-RKSJ-H`, `GB-EUC-H`, `ETen-B5-H`, `KSC-EUC-H`,
`UniGB-UCS2-H`, also as an embedded stream's `usecmap`). Codes `ToUnicode` lacks (or all, if
it is absent) map CID → Unicode through `Adobe-{Japan1,GB1,CNS1,Korea1}-UCS2` (`pdf-cjk`): the
predefined CMap's own collection, else the descendant's `/CIDSystemInfo`. Unknown CMap names,
`Adobe-Identity` and other orderings are not mapped; CIDs absent from the table (later
Supplements, .notdef) yield no text. Type0 fonts with neither are skipped with
`pdf_unmapped_font` (no CID guessing). CID widths (`/W`) are keyed by CID, not code.
Untrusted input only selects a bundled CMap by name; embedded CMap streams are parsed by
markkit's own bounded parser (≤ 65,536 cid entries). The tables are markkit's own deflated copy
of the Adobe CMap resources (`pdf/cjk.rs`, generated from and checked code-by-code against
hayro-cmap, a dev-dependency); a font naming an `Adobe-*-UCS2` ordering as its encoding gets no
CIDs. `pdf-cjk` is in `all_formats` (CLI, Python, Node) but not in WASM (~400 KB of tables). Ligature presentation forms are expanded
(`ﬁ` → `fi`); control characters are dropped. Text render mode is ignored, so invisible
OCR layers (mode 3) are extracted. A page set with no text emits `pdf_no_text`.

Encrypted documents (Standard security handler, V1/V2/V4/V5, R2–R6: RC4 40–128,
AES-128, AES-256) are decrypted by hayro-syntax with the empty user password, or
`pdf_password` (CLI `--pdf-password`, Python `pdf_password`, Node/WASM
`pdfPassword`) tried as user then owner password. Permission flags are not
enforced (text extraction only). A supplied password is never swapped for the
empty one. Failure modes: no password fits → `Error::PdfPassword` (message never
contains the password; `PdfPassword` redacts `Debug`); other handlers (PubSec),
unknown crypt methods, or encryption parameters given indirectly → `UnsupportedFormat`.
The agent tool and MCP server take no password.

Spatial extraction (`pdf/analyze.rs`) uses glyph-derived words normalized to the
page's dominant orientation. Repeated gutters define XY cuts; spanning headings
and tables divide bands, with columns read top-to-bottom, left-to-right. Single
rows without column evidence remain lines. Lines form paragraphs, styled inline
content and numbered/bullet lists. Heading sizes rank levels; tagged heading roles
(including structure-tree MCIDs/RoleMap) take precedence. Marked-content ActualText
replaces enclosed glyph text once; recursion, role lengths and retained bytes are
bounded. Optional `remove_repeated_headers` removes text repeated in the outer
8% margins of at least two pages and 60% of the extracted page set (PPTX, PPT,
ODP and ODT use the IR pass in [Retrieval Chunks](chunking.md)).

Right-to-left text (`pdf/rtl.rs`, tables generated by `scripts/gen_rtl_tables.py`
from Unicode 15.1): words are sorted by x, so a row arrives as its display (visual)
string; a word whose glyphs advance leftwards is flipped first. `pdf_rtl`
(`PdfRtl`, CLI `--pdf-rtl`, Python `pdf_rtl`, Node/WASM `pdfRtl`) names the source
order: `auto` (default) votes per row on word shapes (presentation-form joining
position, word-final-only letters ך ם ן ף ץ ة ى ے ں ۃ, leading `ال` vs trailing `لا`,
Arabic/Persian/Urdu/Hebrew function words, sentence punctuation at the left end),
then the page total, then assumes visual. Rows without their own votes on a page
whose votes differ by < 2 are counted in one `pdf_rtl_uncertain` warning (lines and
pages). Visual rows are reordered at text time (each row of a cell/paragraph alone,
after table/column geometry): UBA L2 over levels from a simplified W/N/I pass
(W4/W5 separators/terminators, W7 for numbers after Latin in RTL paragraphs; numbers
in an LTR paragraph rise only before RTL text). Paragraph direction: matching strong
ends, else the page's majority. Clusters (base + marks/joiners, also marks shown as
their own glyph runs) move as units; odd-level brackets are mirrored; a glyph mapped
to lam + alef stays one ligature. `logical` only expands presentation forms
(U+FB1D–FDFF, U+FE70–FEFC, NFKC); `visual-rtl` / `visual-ltr` force the paragraph
direction; `preserve` keeps sequence and forms. Rows with bidi controls or > 64 KiB
keep sequence (flagged). OCR words and layout spans/words keep their strings. XY cuts
read the right column first on pages whose strong characters are mostly RTL. Table
columns stay in page order. Known-answer set: `benchmarks/study/rtl.py` (`just bench pdf_rtl`) (ReportLab +
FriBidi, after Blood AnyDoc's RTL cases), 184/188 lines, the 4 misses are flagged
isolated logical words; results in `benchmarks/results/pdf_rtl/2026-12-31.md`.

Tables: axis-aligned vector rulings form connected grids. Missing internal borders
infer rectangular merged cells (row/column spans); nonrectangular ambiguous merges
fall back to text. Borderless candidates need >=3 aligned logical rows and numeric
data or explicit bold/TH headers; wrapped first-column continuations stay in their
cell. A second, gutter-based pass catches borderless tables whose rows do not
line up one fragment per column (wrapped multi-line headers, empty cells): columns
come from the vertical gutters of the block's most common row width; rows before
the first data row merge into one header row; needs >=3 rows, >=2 data rows (a
numeric cell outside the first column) making up a third of the rows, short cells,
a grid at least 40% filled and few math-like cells (operators, Greek, lone
letters), so display equations stay text. Long non-numeric fragments (8+ words, a
prose column beside the table) never join it, and a table can be one side of a
column cut. A ruled band holding several unruled data rows (rules every few rows,
as in tax tables) splits into rows when every cell has the same y-aligned lines
and at least half of them are numeric. Ordinary prose columns remain prose. The first logical row becomes the
header; bounds/row/column/span metadata are retained. IR uses the existing Table /
TableCell representation. `stats.tables` counts detected tables.

`pdf_layout(true)` returns a version-1 `layout::PdfLayout` sidecar on parse and
extraction results; otherwise omitted. Pages contain source runs/words in drawing
order and semantic blocks/lines/cells in reading order. Every block has a page-local
ID, type, bounds, source span IDs and line geometry; table cells include row/column,
rowspan/colspan and bounds. IR Source.page + Source.layout_block link back to blocks
when layout is requested (independent of track_sources). Geometry remains source
data if IR transforms rewrite nodes. Coordinates are display points from the
intersected crop/media top-left, x right, y down after rotation/UserUnit. Font bounds
use 0.8 em ascent / 0.2 em descent, not outlines; OCR uses recognized word bounds.
OCR spans are the engine's text lines (Tesseract block/paragraph/line, ocrs
lines), each holding its words; the span baseline follows the line's skew and
analysis groups OCR words by their span, so a skewed scan keeps whole lines.
Span size is the tallest word box, ignoring boxes over 1.5x the line median.
Off-page text remains. Invalid/non-finite geometry fails explicitly. JSON remains
optional; `--layout` requires `--json`. Node/WASM recursively expose camelCase keys;
Python/Rust/CLI serialize snake_case keys.

Native `pdf-ocr` adds opt-in `pdf_ocr(true)` (CLI --ocr, Node pdfOcr, Python
pdf_ocr). Only pages without text are recognized, so text layers are never doubled.
Hayro renders the displayed crop box in Rust at max 1800×1800 pixels onto white,
then exports bounded grayscale PGM. Installed Tesseract emits TSV words using one
OpenMP thread. Languages are validated installed codes, default eng; callers can
set pdf_ocr_language / CLI --ocr-language. Tesseract uses private temporary files,
direct argv, size/deadline polling and kill+reap on expiry. Hayro rendering is a
non-interruptible third-party step: deadlines are checked before and after it.
Hosts must provide CPU/memory isolation for hostile documents. OCR can need longer
deadlines, e.g. --timeout 300. WASM has no native process OCR.

Optional `pdf-ocr-ocrs` adds `PdfOcrBackend::Ocrs`, selected by
pdf_ocr_backend / CLI --ocr-backend / Node pdfOcrBackend. Tesseract remains the
default; missing compiled support fails explicitly. Rust, Node and Python accept
pdf_ocr_detection_model / pdf_ocr_recognition_model (camelCase in Node): explicit
local ONNX paths. Both are required only when a textless page needs recognition.
Models load once per document; input file bytes together obey max_pdf_decoded_size.
The core never fetches models or falls back to a different engine. The default
Latin model currently requires language eng; alternate language codes fail.

`prepare_ocr_models.py` verifies the pinned official example pair from
`scripts/ocr_models.json`, including size/SHA256, and records CC-BY-SA 4.0 model
attribution beside the files. These weights are not embedded in packages. RTen
and ocrs execute in Rust and emit character-derived word rectangles, converted
to the same OCR spans/IR/layout as Tesseract. Output storage/nodes obey the same
limits. Deadline checks surround model loading, preprocessing, detection, line
analysis and recognition batches (max 20 lines); individual inference operations
are non-interruptible. Trusted models and host CPU/memory quotas remain required.
RTEN_NUM_THREADS and RAYON_NUM_THREADS control process-level pools. Native bindings
expose the knobs; their optional Cargo feature must be enabled when building.
Markkit WASM still exposes text-layer PDF extraction rather than OCR.

OCR rendering conservatively supports JPEG, header-bounded JPEG2000 and
generic-filter (Flate/LZW) images, including PNG/TIFF predictors in DecodeParms,
which Hayro undoes in place on the bounded output. Codec DecodeParms (DCT,
JBIG2 globals, CCITT), inline images, JBIG2 and CCITT are refused explicitly until their
internal allocations can be bounded. Per-image working storage is estimated at
16 bytes per source pixel against the stream cap; cumulative RGBA storage is
charged at four bytes per pixel against the decoded cap. Huge or indirect
dimensions fail closed. PGM has no DPI metadata, so Tesseract receives the displayed
page resolution explicitly. This is a working-storage estimate, not a hard
heap quota on Hayro. See [Native Dependencies](../security/native-dependencies.md)
for provenance and remaining C/C++ components.

PDF source geometry/rules count against max_nodes; retained layout storage and
pairwise analysis work are separately bounded by max_pdf_decoded_size. Grids obey
max_sheet_rows/max_sheet_cols/max_spreadsheet_cells before expansion. Layout JSON is
counted without allocating a second JSON copy against max_output_size, including
parse-only callers. Markdown has its own cap at that same setting, excluding JSON
wrapper/pretty-print overhead. OCR raster/TSV bytes use PDF stream/decoded caps.

Heuristic limits: irregular/nonrectangular tables, nested tables, vertical scripts,
rotated individual cells and incomplete tagging may fall back to text; OCR accuracy
depends on source resolution and installed languages. Images are not exported.

## Plain Text and Markdown

Shared decoding: UTF-8 (BOM stripped); UTF-16 LE/BE only with a BOM; otherwise lossy UTF-8
with an `invalid_utf8` warning. CRLF/CR become LF; C0 controls other than tab/newline, and
DEL, are dropped (no terminal escapes or NULs in output).

Plain text goes through the IR: blank lines separate paragraphs (`stats.paragraphs`),
single newlines become hard breaks (`  \n`), trailing whitespace is trimmed, text stays
`Node::Text`. No title.

Markdown is parsed, not passed through:

| Markdown | Output |
|---|---|
| CommonMark blocks and inlines | Same construct via the IR (`*` bullets become `-`, setext headings become ATX) |
| GFM tables (with `:---:` alignment), `~~strike~~`, task lists `[x]` | IR v2 `Table.alignments`, `Strikethrough`, `ListItem::checked` |
| Footnotes `[^n]`, definition lists (`Term` / `: def`) | IR v2 `FootnoteReference` / `FootnoteDefinition`, `DefinitionList` |
| Soft line break | Space (paragraphs reflow); hard breaks kept |
| YAML front matter | Not rendered; `title:` becomes `Extraction::title` (else first `# ` heading) |
| HTML block | Through the HTML parser when `html` is on (scripts, styles, handlers stripped), else dropped |
| Inline HTML tag | Dropped; text between tags kept |
| Math, wikilinks, other extensions | Not enabled (literal text) |

Containers nested deeper than `max_nesting_depth` (256) are flattened into the deepest kept container
(explicit-stack builder, so neither the builder nor the recursive renderer can overflow).

## CSV / TSV Mapping

- Decoded like plain text (BOM, UTF-16, control characters, `invalid_utf8`).
- One GFM table, no heading. First non-empty record is the header; fully empty records
  dropped; short rows padded to the widest row.
- Delimiter: tab for TSV. For CSV, whichever of `,` `;` `\t` `|` occurs most outside quotes
  in the first record (ties prefer `,`), so European `;` files work.
- RFC 4180 quoting: quoted fields may span lines, `""` is a literal quote; a quote inside an
  unquoted field is literal; an unterminated quote takes the rest of the input and emits
  `malformed_csv`.
- Cells trimmed and kept raw in the IR; the renderer escapes pipes and flattens line breaks
  in table context, as for spreadsheet cells. Values are
  text: no type inference, formulas (`=…`) are plain strings.
- Caps reuse `max_sheet_rows` (data rows; reading stops at the cap) and `max_sheet_cols`
  (extra fields are never stored); either emits `truncated_table`. Each record ticks the call's `timeout`.
- Stats: `rows` (data rows), `tables` (0 or 1).

## Jupyter Notebook Mapping

| nbformat 4 | Markdown |
|---|---|
| Markdown cell | Markdown parser (`markdown` feature), else plain text paragraphs |
| Code cell | Fenced block tagged with `kernelspec.language` / `language_info.name` (sanitized to `[A-Za-z0-9+-_#.]`) |
| Raw cell | Untagged fenced block |
| `stream`, `text/plain` result | ```` ```text ```` block |
| `text/markdown` result | Markdown parser path |
| `error` output | ```` ```text ```` block: `ename: evalue` + traceback |
| Images, HTML, widgets, attachments | Skipped |

Text values may be strings or line arrays. ANSI escapes are stripped before the shared
control-character pass. Title: `metadata.title`, else the first level-1 heading.
`stats.cells` counts cells that rendered. nbformat < 4, invalid JSON and missing `cells`
are `Error::NotebookExtract`; serde_json's 128-level nesting limit turns hostile JSON into
an error. Unexpected value types are ignored.

## Email Mapping

```
# <Subject>

**From:** Name <addr>
**To:** a, b          (groups flattened)
**Cc:** …
**Date:** RFC 3339

<body>

## Attachments

- report.pdf (application/pdf, 1.2 MB)
```

- Body = RFC 8621 `textBody`: the text/plain alternative when present, else the HTML one.
  The "still needed" flags are scoped per container (as mail clients do), so an HTML-only
  nested branch does not discard an earlier text part. Plain parts use the plain-text
  path; HTML parts the HTML parser (`html` feature) or a tag-stripping fallback.
- MIME reader: lenient like mail clients (LF or CRLF, stray header lines skipped,
  later duplicate headers win, close delimiter glued to a line end accepted, missing
  delimiters show the body as text); `multipart/digest` parts default to
  `message/rfc822`; nesting deeper than 50 containers is not descended.
- Attachments (including nested `message/rfc822`, shown by subject) are listed, never
  parsed. `stats.attachments` counts them.
- Header values: RFC 2047 decoded (adjacent words joined before charset decoding, raw
  8-bit bytes inside words and UTF-7 accepted), RFC 2231 parameters joined, then control
  characters dropped and all
  whitespace (including encoded newlines) folded to single spaces, so headers cannot inject
  lines. `encoding_problem` when a body part could not be fully decoded.
- Charsets: every WHATWG label `encoding_rs` knows, including Shift-JIS, GB18030, Big5,
  EUC-KR, plus UTF-7; unknown labels decode as UTF-8 (lossy).

## Resource Limits

All formats enforce:
- Maximum input size (default: 50MB), checked before detection
- Maximum processing time (default: 60s) – configuration only, enforcement TBD
- Maximum output size (prevent markdown explosion) – bounded by the caps below

Office formats additionally enforce (see [Threat Model](../security/threat-model.md) T6):
- `max_archive_entries` (10 000), `max_archive_entry_size` (64 MiB decompressed),
  `max_archive_total_size` (256 MiB decompressed)
- `max_spreadsheet_cells` (4 000 000) non-empty cells a workbook may yield, summed over
  sheets, ODS repeat expansion included
- XML nesting depth 256 for DOCX and PPTX parts

PDF additionally enforces (T8): `max_pdf_pages` (10 000; truncate + `truncated_pdf`),
`max_pdf_stream_size` (64 MiB per decoded stream), `max_pdf_decoded_size` (256 MiB total
decoded in the pre-scan, and separately the total content interpreted, form reuse included).

## See also

- [HTML Extraction](html-extraction.md), the Tier 1 path
- [IR Specification](../foundations/ir.md), the shared output of every parser
- [Threat Model](../security/threat-model.md), T6 malicious office documents, T7 text and Markdown, T8 malicious PDFs

## Decoded email body views

The Rust `email::extract_body` API accepts provider-decoded text and HTML without
requiring callers to synthesize MIME. The `email-body` feature exposes this API
without a MIME dependency; the existing `email` feature includes it alongside
EML parsing. A Rust 1.96 consumer gate covers body-only and HTML alternatives. It prefers text, otherwise extracts HTML
without remote image loading. It returns both a full normalized representation
and a clean view with omission spans. Only conservative trailing quotes and exact
mobile signatures are removed; forwarded and interleaved content is retained.
Text stays plain text and must be displayed as text; HTML fallback requires `html`
and returns Markdown. Omission offsets are UTF-8 byte boundaries in the full view.
Combined input, output, node and time budgets apply, including forwarded and empty
bodies. This is deterministic noise
reduction, not authentication, a relevance judge or a prompt-injection defense.
See [implementation](../../crates/markkit/src/email.rs). Provider/raw MIME storage
and progressive disclosure belong to the caller; bindings retain their existing
EML APIs.
