//! Node.js bindings (`@everruns/markkit`).
//!
//! Decisions:
//! - Every entry point takes an optional trailing `options` object (camelCase
//!   builder fields), so existing calls keep working and one options shape is
//!   shared with `@everruns/markkit-wasm` and Python's keyword arguments.
//! - Selectors add to the defaults (as in Python and WASM).
//! - URL policy knobs (`allowPrivateNetworks`, `allowedHosts`, `maxRedirects`)
//!   are opt-in; defaults keep the SSRF guard on.

use napi::bindgen_prelude::Buffer;
use napi_derive::napi;

/// Extraction options; every field is optional and defaults to the Rust builder.
#[napi(object)]
#[derive(Default)]
pub struct MarkkitOptions {
    /// Maximum input size in bytes (default 50 MiB).
    pub max_input_size: Option<u32>,
    /// Wall-clock budget per call in whole seconds (default 60). Prefer `timeout`.
    pub max_processing_secs: Option<u32>,
    /// Wall-clock budget per call in seconds, fractions allowed (default 60);
    /// covers URL fetch, parsing and rendering. Wins over `maxProcessingSecs`.
    pub timeout: Option<f64>,
    /// Maximum Markdown output in bytes (default 128 MiB).
    pub max_output_size: Option<u32>,
    /// Maximum parsed nodes (default 5 000 000).
    pub max_nodes: Option<u32>,
    /// Maximum element nesting (default 256, capped at 512).
    pub max_nesting_depth: Option<u32>,
    /// Absolute URL relative links and images resolve against (`extractUrl`
    /// uses the final response URL).
    pub base_url: Option<String>,
    /// Keep only the detected main content (article body) of HTML pages.
    pub main_content: Option<bool>,
    /// HTML tree builder: `"tree"` (html5ever, default), `"streaming"`
    /// (one-pass builder; errors on input outside its subset) or `"auto"`
    /// (streaming when possible, same output as `"tree"`).
    pub html_renderer: Option<String>,
    /// Retain PDF page dimensions and positioned text runs in `Extraction.layout`.
    pub pdf_layout: Option<bool>,
    /// Drop running headers/footers: PDF margin text, and short paragraphs
    /// repeated first/last on PPTX, PPT, ODP and ODT pages (default false).
    pub remove_repeated_headers: Option<bool>,
    /// Split into retrieval chunks of at most this many words, 1-8192
    /// (`Extraction.chunks`; default 0 = off).
    pub chunk_words: Option<u32>,
    /// PDF pages to extract, in order: `"1,3-5"`, `"2-"` (to the end), `"3,1"`.
    pub pdf_pages: Option<String>,
    /// PDF reading order and tables: `"auto"` (default), `"raw"`, `"columns"`, `"tables"`.
    pub pdf_layout_mode: Option<String>,
    /// Add per-page Markdown, size and text flag in `Extraction.pages` (PDF).
    pub split_pages: Option<bool>,
    /// Render PPTX/PPT/ODP speaker notes under `### Notes` (default false).
    pub include_slide_notes: Option<bool>,
    /// OCR PDF pages that have no text layer (default false). Needs Tesseract
    /// and language data installed, or the `ocrs` backend.
    pub pdf_ocr: Option<bool>,
    /// Tesseract language codes, e.g. `"eng"` or `"eng+deu"` (default `"eng"`).
    pub pdf_ocr_language: Option<String>,
    /// `"tesseract"` (default) or `"ocrs"` (source builds with `pdf-ocr-ocrs`).
    pub pdf_ocr_backend: Option<String>,
    /// Local ONNX text-detection model path for the `ocrs` backend.
    pub pdf_ocr_detection_model: Option<String>,
    /// Local ONNX text-recognition model path for the `ocrs` backend.
    pub pdf_ocr_recognition_model: Option<String>,
    /// User or owner password for an encrypted PDF. Files with an empty user
    /// password open without it.
    pub pdf_password: Option<String>,
    /// Source order of right-to-left PDF text: `"auto"` (default), `"logical"`,
    /// `"visual-rtl"`, `"visual-ltr"` or `"preserve"`.
    pub pdf_rtl: Option<String>,
    /// Keep link URLs as `[text](url)` (default true); false keeps the text only.
    pub preserve_links: Option<bool>,
    /// Keep images as `![alt](src)` (default true); false drops them.
    pub preserve_images: Option<bool>,
    /// CSS selectors to include (empty = whole document).
    pub include_selectors: Option<Vec<String>>,
    /// CSS selectors to drop, added to nav/footer/header/script/style/noscript.
    pub exclude_selectors: Option<Vec<String>>,
    /// Maximum ZIP entries in DOCX/PPTX/XLSX/ODT/EPUB containers (default 10 000).
    pub max_archive_entries: Option<u32>,
    /// Maximum decompressed bytes per ZIP entry (default 64 MiB).
    pub max_archive_entry_size: Option<f64>,
    /// Maximum decompressed bytes per ZIP container (default 256 MiB).
    pub max_archive_total_size: Option<f64>,
    /// Rows rendered per sheet; extra rows are truncated with a warning (default 10 000).
    pub max_sheet_rows: Option<u32>,
    /// Columns rendered per sheet; extra columns are truncated with a warning (default 256).
    pub max_sheet_cols: Option<u32>,
    /// Maximum non-empty cells per workbook (default 4 000 000).
    pub max_spreadsheet_cells: Option<f64>,
    /// Render hidden and very hidden sheets (default false: skipped with a warning).
    pub include_hidden_sheets: Option<bool>,
    /// Let `extractUrl` reach loopback/private/link-local addresses. Trusted URLs only.
    pub allow_private_networks: Option<bool>,
    /// Hosts `extractUrl` may contact (checked on every redirect).
    pub allowed_hosts: Option<Vec<String>>,
    /// Maximum redirects `extractUrl` follows (default 5).
    pub max_redirects: Option<u32>,
    /// PDF pages rendered; later pages are truncated with a warning (default 10 000).
    pub max_pdf_pages: Option<u32>,
    /// Decoded bytes per PDF stream (default 64 MiB).
    pub max_pdf_stream_size: Option<f64>,
    /// Decoded PDF bytes in total, also bounds retained layout geometry (default 256 MiB).
    pub max_pdf_decoded_size: Option<f64>,
}

/// Format hints for `extractDocument`.
#[napi(object)]
#[derive(Default)]
pub struct DocumentHint {
    /// MIME type, e.g. from a `Content-Type` header.
    pub content_type: Option<String>,
    /// File name or URL path; only the extension is used.
    pub file_name: Option<String>,
}

/// Document counts; a field is absent when it does not apply to the format.
#[napi(object)]
pub struct ExtractionStats {
    /// PDF pages.
    pub pages: Option<u32>,
    /// Rendered spreadsheet sheets.
    pub sheets: Option<u32>,
    /// Rendered spreadsheet / CSV data rows.
    pub rows: Option<u32>,
    /// Paragraph blocks.
    pub paragraphs: Option<u32>,
    /// Tables.
    pub tables: Option<u32>,
}

/// Document metadata (HTML meta, Open Graph, JSON-LD); fields absent when unknown.
#[napi(object)]
pub struct Metadata {
    /// Page summary (`<meta name="description">`, `og:description`, JSON-LD).
    pub description: Option<String>,
    /// Author name.
    pub author: Option<String>,
    /// Publication date as written in the source (usually ISO 8601).
    pub published: Option<String>,
    /// Document language, e.g. `en` (from `<html lang>`).
    pub language: Option<String>,
    /// Canonical URL (`<link rel="canonical">`, `og:url`).
    pub canonical_url: Option<String>,
    /// Site name (`og:site_name`).
    pub site_name: Option<String>,
    /// Lead image URL (`og:image`).
    pub image: Option<String>,
}

/// Structured extraction warning.
#[napi(object)]
pub struct Warning {
    /// Stable machine code (`truncated_sheet`, `hidden_slide_skipped`, ...).
    pub code: String,
    /// Human-readable detail.
    pub detail: String,
}

/// Markdown plus metadata, returned by `extractDocument` / `extractDocumentSync`.
#[napi(object)]
pub struct Extraction {
    /// PDF source geometry; present only with `pdfLayout: true` on PDF input.
    pub layout: Option<PdfLayout>,
    /// Per-page Markdown in extraction order; only with `splitPages: true` on PDF input.
    pub pages: Option<Vec<PageOutput>>,
    /// The extracted Markdown.
    pub markdown: String,
    /// Document title when the source declares one (HTML `<title>`, document properties).
    pub title: Option<String>,
    /// Detected format (`html`, `pdf`, `docx`, `pptx`, `xlsx`, `xlsb`, `xls`, `ods`, `text`, `markdown`, `csv`, `tsv`, `ipynb`, `eml`, `odt`, `odp`, `epub`, `doclang`, `rtf`, `ppt`, `doc`).
    pub format: String,
    /// Non-fatal issues: truncation, skipped hidden content, encoding problems.
    pub warnings: Vec<Warning>,
    /// Page, sheet, row, paragraph and table counts.
    pub stats: ExtractionStats,
    /// HTML page metadata; empty for other formats.
    pub metadata: Metadata,
    /// Retrieval chunks (with `chunkWords`); empty otherwise.
    pub chunks: Vec<Chunk>,
}

/// One retrieval chunk.
#[napi(object)]
pub struct Chunk {
    /// Content-addressed ID: 16 hex digits, `-N` suffix for the N-th repeat.
    pub id: String,
    /// 0-based position in the document.
    pub index: u32,
    /// 1-based page or slide where the chunk starts (paged formats).
    pub page: Option<u32>,
    /// Heading path in force at the chunk start, outermost first.
    pub headings: Vec<String>,
    /// Chunk Markdown.
    pub text: String,
    /// Word count.
    pub words: u32,
    /// A single unsplittable block exceeds the budget.
    pub oversize: bool,
    /// Starts with a piece of a block split across chunks.
    pub continued: bool,
}

/// One extracted page.
#[napi(object)]
pub struct PageOutput {
    /// One-based page number in the original PDF.
    pub page: u32,
    /// Display width in points.
    pub width: f64,
    /// Display height in points.
    pub height: f64,
    /// Markdown of the blocks that start on this page.
    pub markdown: String,
    /// False for a blank page, a scan without OCR or unmapped text.
    pub has_text: bool,
}

/// PDF source geometry; coordinates are display points, x right and y down.
#[napi(object)]
pub struct PdfLayout {
    pub version: u32,
    pub pages: Vec<PdfPageLayout>,
}

#[napi(object)]
pub struct PdfPageLayout {
    pub page: u32,
    pub width: f64,
    pub height: f64,
    pub rotation: u32,
    pub spans: Vec<PdfTextSpan>,
    pub blocks: Vec<PdfBlock>,
}

#[napi(object)]
pub struct PdfTextSpan {
    pub id: u32,
    pub text: String,
    /// Approximate em bounds: [left, top, right, bottom].
    pub bbox: Vec<f64>,
    pub baseline: Vec<Vec<f64>>,
    pub font: Option<String>,
    pub size: f64,
    pub angle: f64,
    pub words: Vec<PdfWord>,
    pub bold: bool,
    pub italic: bool,
    pub role: Option<String>,
    pub ocr: bool,
}

#[napi(object)]
pub struct PdfWord {
    pub text: String,
    pub bbox: Vec<f64>,
    pub baseline: Vec<Vec<f64>>,
}
#[napi(object)]
pub struct PdfLine {
    pub bbox: Vec<f64>,
    pub span_ids: Vec<u32>,
}
#[napi(object)]
pub struct PdfCell {
    pub row: u32,
    pub column: u32,
    pub rowspan: u32,
    pub colspan: u32,
    pub bbox: Vec<f64>,
    pub span_ids: Vec<u32>,
}
#[napi(object)]
pub struct PdfBlock {
    pub id: u32,
    pub kind: String,
    pub bbox: Vec<f64>,
    pub span_ids: Vec<u32>,
    pub lines: Vec<PdfLine>,
    pub cells: Vec<PdfCell>,
}
fn js_ids(ids: Vec<usize>) -> Vec<u32> {
    ids.into_iter()
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
        .collect()
}

fn invalid(field: &str) -> napi::Error {
    napi::Error::from_reason(format!(
        "invalid options: `{field}` must be a non-negative integer"
    ))
}

/// JS numbers above 2^32 arrive as f64; accept only whole, non-negative values.
fn to_u64(v: f64, field: &str) -> napi::Result<u64> {
    if v.is_finite() && v >= 0.0 && v.fract() == 0.0 && v <= u64::MAX as f64 {
        Ok(v as u64)
    } else {
        Err(invalid(field))
    }
}

/// Seconds as a JS number; non-negative (values too large for `Duration` mean no deadline).
fn to_duration(v: f64) -> napi::Result<std::time::Duration> {
    std::time::Duration::try_from_secs_f64(v).or_else(|_| {
        if v.is_nan() || v < 0.0 {
            Err(napi::Error::from_reason(
                "invalid options: `timeout` must be a non-negative number of seconds",
            ))
        } else {
            Ok(std::time::Duration::MAX)
        }
    })
}

fn markkit(options: Option<MarkkitOptions>) -> napi::Result<markkit::Markkit> {
    let o = options.unwrap_or_default();
    let mut b = markkit::Markkit::builder();
    if let Some(v) = o.max_input_size {
        b = b.max_input_size(v as usize);
    }
    if let Some(v) = o.max_processing_secs {
        b = b.max_processing_secs(v.into());
    }
    if let Some(v) = o.timeout {
        b = b.timeout(to_duration(v)?);
    }
    if let Some(v) = o.max_output_size {
        b = b.max_output_size(v as usize);
    }
    if let Some(v) = o.max_nodes {
        b = b.max_nodes(v as usize);
    }
    if let Some(v) = o.max_nesting_depth {
        b = b.max_nesting_depth(v as usize);
    }
    if let Some(v) = o.base_url {
        b = b.base_url(v);
    }
    if let Some(v) = o.main_content {
        b = b.main_content(v);
    }
    if let Some(v) = o.html_renderer {
        b = b.html_renderer(v.parse().map_err(napi::Error::from_reason)?);
    }
    if let Some(v) = o.remove_repeated_headers {
        b = b.remove_repeated_headers(v);
    }
    if let Some(v) = o.chunk_words {
        b = b.chunk_words(v as usize);
    }
    if let Some(v) = o.pdf_pages {
        b = b.pdf_pages(v.parse().map_err(napi::Error::from_reason)?);
    }
    if let Some(v) = o.pdf_layout_mode {
        b = b.pdf_layout_mode(v.parse().map_err(napi::Error::from_reason)?);
    }
    if let Some(v) = o.split_pages {
        b = b.split_pages(v);
    }
    if let Some(v) = o.include_slide_notes {
        b = b.include_slide_notes(v);
    }
    if let Some(v) = o.pdf_ocr {
        b = b.pdf_ocr(v);
    }
    if let Some(v) = o.pdf_ocr_backend {
        b = b.pdf_ocr_backend(v.parse().map_err(napi::Error::from_reason)?);
    }
    if let Some(v) = o.pdf_ocr_detection_model {
        b = b.pdf_ocr_detection_model(v);
    }
    if let Some(v) = o.pdf_ocr_recognition_model {
        b = b.pdf_ocr_recognition_model(v);
    }
    if let Some(v) = o.pdf_password {
        b = b.pdf_password(v);
    }
    if let Some(v) = o.pdf_rtl {
        b = b.pdf_rtl(v.parse().map_err(napi::Error::from_reason)?);
    }
    if let Some(v) = o.pdf_ocr_language {
        b = b.pdf_ocr_language(v);
    }
    if let Some(v) = o.pdf_layout {
        b = b.pdf_layout(v);
    }
    if let Some(v) = o.preserve_links {
        b = b.preserve_links(v);
    }
    if let Some(v) = o.preserve_images {
        b = b.preserve_images(v);
    }
    for s in o.include_selectors.unwrap_or_default() {
        b = b.include_selector(s);
    }
    for s in o.exclude_selectors.unwrap_or_default() {
        b = b.exclude_selector(s);
    }
    if let Some(v) = o.max_archive_entries {
        b = b.max_archive_entries(v as usize);
    }
    if let Some(v) = o.max_archive_entry_size {
        b = b.max_archive_entry_size(to_u64(v, "maxArchiveEntrySize")?);
    }
    if let Some(v) = o.max_archive_total_size {
        b = b.max_archive_total_size(to_u64(v, "maxArchiveTotalSize")?);
    }
    if let Some(v) = o.max_sheet_rows {
        b = b.max_sheet_rows(v as usize);
    }
    if let Some(v) = o.max_sheet_cols {
        b = b.max_sheet_cols(v as usize);
    }
    if let Some(v) = o.max_spreadsheet_cells {
        b = b.max_spreadsheet_cells(to_u64(v, "maxSpreadsheetCells")?);
    }
    if let Some(v) = o.include_hidden_sheets {
        b = b.include_hidden_sheets(v);
    }
    if let Some(v) = o.allow_private_networks {
        b = b.allow_private_networks(v);
    }
    for h in o.allowed_hosts.unwrap_or_default() {
        b = b.allow_host(h);
    }
    if let Some(v) = o.max_redirects {
        b = b.max_redirects(v as usize);
    }
    if let Some(v) = o.max_pdf_pages {
        b = b.max_pdf_pages(v as usize);
    }
    if let Some(v) = o.max_pdf_stream_size {
        b = b.max_pdf_stream_size(to_u64(v, "maxPdfStreamSize")? as usize);
    }
    if let Some(v) = o.max_pdf_decoded_size {
        b = b.max_pdf_decoded_size(to_u64(v, "maxPdfDecodedSize")? as usize);
    }
    Ok(b.build())
}

fn err(e: markkit::Error) -> napi::Error {
    napi::Error::from_reason(e.to_string())
}

fn count(v: Option<usize>) -> Option<u32> {
    v.map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

fn to_js(e: markkit::Extraction) -> Extraction {
    Extraction {
        pages: e.pages.map(|pages| {
            pages
                .into_iter()
                .map(|p| PageOutput {
                    page: p.page,
                    width: p.width,
                    height: p.height,
                    markdown: p.markdown,
                    has_text: p.has_text,
                })
                .collect()
        }),
        layout: e.layout.map(|l| PdfLayout {
            version: l.version,
            pages: l
                .pages
                .into_iter()
                .map(|p| PdfPageLayout {
                    page: p.page,
                    width: p.width,
                    height: p.height,
                    rotation: p.rotation.into(),
                    blocks: p
                        .blocks
                        .into_iter()
                        .map(|b| PdfBlock {
                            id: b.id as u32,
                            kind: b.kind,
                            bbox: b.bbox.to_vec(),
                            span_ids: js_ids(b.span_ids),
                            lines: b
                                .lines
                                .into_iter()
                                .map(|l| PdfLine {
                                    bbox: l.bbox.to_vec(),
                                    span_ids: js_ids(l.span_ids),
                                })
                                .collect(),
                            cells: b
                                .cells
                                .into_iter()
                                .map(|c| PdfCell {
                                    row: c.row as u32,
                                    column: c.column as u32,
                                    rowspan: c.rowspan,
                                    colspan: c.colspan,
                                    bbox: c.bbox.to_vec(),
                                    span_ids: js_ids(c.span_ids),
                                })
                                .collect(),
                        })
                        .collect(),
                    spans: p
                        .spans
                        .into_iter()
                        .map(|s| PdfTextSpan {
                            id: u32::try_from(s.id).unwrap_or(u32::MAX),
                            text: s.text,
                            bbox: s.bbox.to_vec(),
                            baseline: s.baseline.into_iter().map(|p| p.to_vec()).collect(),
                            font: s.font,
                            size: s.size,
                            angle: s.angle,
                            words: s
                                .words
                                .into_iter()
                                .map(|w| PdfWord {
                                    text: w.text,
                                    bbox: w.bbox.to_vec(),
                                    baseline: w.baseline.into_iter().map(|p| p.to_vec()).collect(),
                                })
                                .collect(),
                            bold: s.bold,
                            italic: s.italic,
                            role: s.role,
                            ocr: s.ocr,
                        })
                        .collect(),
                })
                .collect(),
        }),
        markdown: e.markdown,
        title: e.title,
        format: e.format.as_str().to_string(),
        warnings: e
            .warnings
            .into_iter()
            .map(|w| Warning {
                code: w.code.as_str().to_string(),
                detail: w.detail,
            })
            .collect(),
        stats: ExtractionStats {
            pages: count(e.stats.pages),
            sheets: count(e.stats.sheets),
            rows: count(e.stats.rows),
            paragraphs: count(e.stats.paragraphs),
            tables: count(e.stats.tables),
        },
        metadata: Metadata {
            description: e.metadata.description,
            author: e.metadata.author,
            published: e.metadata.published,
            language: e.metadata.language,
            canonical_url: e.metadata.canonical_url,
            site_name: e.metadata.site_name,
            image: e.metadata.image,
        },
        chunks: e
            .chunks
            .into_iter()
            .map(|c| Chunk {
                id: c.id,
                index: u32::try_from(c.index).unwrap_or(u32::MAX),
                page: c.page,
                headings: c.headings,
                text: c.text,
                words: u32::try_from(c.words).unwrap_or(u32::MAX),
                oversize: c.oversize,
                continued: c.continued,
            })
            .collect(),
    }
}

fn document(
    data: &[u8],
    hint: Option<DocumentHint>,
    options: Option<MarkkitOptions>,
) -> napi::Result<Extraction> {
    let hint = hint.unwrap_or_default();
    markkit(options)?
        .extract_document_sync(
            data,
            markkit::DocumentHint {
                content_type: hint.content_type.as_deref(),
                file_name: hint.file_name.as_deref(),
            },
        )
        .map(to_js)
        .map_err(err)
}

/// Extract markdown from an HTML string (async).
#[napi]
pub async fn extract_html(html: String, options: Option<MarkkitOptions>) -> napi::Result<String> {
    markkit(options)?.extract_html(&html).await.map_err(err)
}

/// Extract markdown from an HTML string (synchronous).
#[napi]
pub fn extract_html_sync(html: String, options: Option<MarkkitOptions>) -> napi::Result<String> {
    markkit(options)?.extract_html_sync(&html).map_err(err)
}

/// Extract markdown from a URL. Non-public addresses are refused unless
/// `allowPrivateNetworks` is set.
#[napi]
pub async fn extract_url(url: String, options: Option<MarkkitOptions>) -> napi::Result<String> {
    markkit(options)?.extract_url(&url).await.map_err(err)
}

/// Extract Markdown from a buffer; the format is detected from `contentType`
/// and the bytes. Use `extractDocument` for title, warnings and stats.
#[napi]
pub async fn extract_bytes(
    data: Buffer,
    content_type: Option<String>,
    options: Option<MarkkitOptions>,
) -> napi::Result<String> {
    markkit(options)?
        .extract_bytes(&data, content_type.as_deref())
        .await
        .map_err(err)
}

/// Convert document bytes (HTML, PDF, DOCX, PPTX, XLSX/XLSB/XLS/ODS, ODT, EPUB,
/// EML, CSV/TSV, ipynb, Markdown, text) to Markdown plus title, format,
/// warnings, stats and metadata (async). The format is detected from
/// `hint.contentType`, then `hint.fileName`'s extension, then magic bytes.
#[napi]
pub async fn extract_document(
    data: Buffer,
    hint: Option<DocumentHint>,
    options: Option<MarkkitOptions>,
) -> napi::Result<Extraction> {
    document(&data, hint, options)
}

/// Synchronous `extractDocument`. CPU-bound: blocks the event loop while it runs.
#[napi]
pub fn extract_document_sync(
    data: Buffer,
    hint: Option<DocumentHint>,
    options: Option<MarkkitOptions>,
) -> napi::Result<Extraction> {
    document(&data, hint, options)
}
