use serde::Serialize;

use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::format::{DocumentHint, Format};
use crate::ir::Document;
use crate::limits::Budget;

/// Result of [`Markkit::extract_document`]: Markdown plus metadata.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Extraction {
    /// Optional PDF source geometry (enable with `pdf_layout(true)`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::layout::PdfLayout>,
    /// Rendered Markdown. Non-empty output always ends with exactly one `\n`
    /// (POSIX text convention, safe to concatenate); empty documents render `""`.
    pub markdown: String,
    /// Document title when known: HTML `og:title` / JSON-LD / `<title>`; DOCX
    /// core properties or `Title` style; XLSX `docProps/core.xml`, ODS
    /// `meta.xml`, XLS `SummaryInformation`; PDF `/Info /Title`;
    /// Markdown front matter `title:` or first `# ` heading.
    pub title: Option<String>,
    /// Format the document was parsed as.
    pub format: Format,
    /// Non-fatal issues, each with a stable [`WarningCode`].
    pub warnings: Vec<Warning>,
    /// Format-specific counters.
    pub stats: ExtractionStats,
    /// Document metadata (HTML `<meta>`, Open Graph, JSON-LD); empty when unknown.
    pub metadata: Metadata,
    /// Retrieval chunks when [`MarkkitBuilder::chunk_words`] is set; empty otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<crate::chunk::Chunk>,
    /// Per-page Markdown in extraction order (PDF with `split_pages(true)`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<Vec<PageOutput>>,
}

/// Size of one extracted page (see [`ParsedDocument::pages`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct PageInfo {
    /// One-based page number in the original document.
    pub page: u32,
    /// Display width in points after cropping, rotation and UserUnit.
    pub width: f64,
    /// Display height in points.
    pub height: f64,
}

/// One page of [`Extraction::pages`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct PageOutput {
    /// One-based page number in the original document.
    pub page: u32,
    /// Display width in points after cropping, rotation and UserUnit.
    pub width: f64,
    /// Display height in points.
    pub height: f64,
    /// Markdown of the blocks that start on this page.
    pub markdown: String,
    /// Whether the page produced any text. A blank page, a scan without OCR
    /// or text in an unmapped font all give `false`.
    pub has_text: bool,
}

/// Stable code of a [`Warning`]. Serialized (and displayed) in `snake_case`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WarningCode {
    /// A sheet exceeded `max_sheet_rows` / `max_sheet_cols` and was cut.
    TruncatedSheet,
    /// A hidden sheet was skipped (`include_hidden_sheets` is off).
    HiddenSheetSkipped,
    /// A sheet could not be read; the other sheets still render.
    SheetError,
    /// A hidden slide was skipped (`include_hidden_content` is off).
    HiddenSlideSkipped,
    /// A slide could not be read; the other slides still render.
    SlideError,
    /// Hidden HTML elements or DOCX runs were skipped (`include_hidden_content` is off).
    HiddenContentSkipped,
    /// PDF pages past the page cap were not extracted.
    TruncatedPdf,
    /// A PDF font has no Unicode mapping; its text may be garbled or missing.
    PdfUnmappedFont,
    /// A PDF has no extractable text layer (scanned images, no OCR).
    PdfNoText,
    /// Right-to-left PDF lines whose source order had no evidence of their
    /// own; their order was inferred from the page or assumed visual.
    PdfRtlUncertain,
    /// Input was not valid UTF-8 and was decoded lossily.
    InvalidUtf8,
    /// A CSV/TSV row was malformed (ragged or unterminated quote).
    MalformedCsv,
    /// A CSV/TSV table exceeded the row/column caps and was cut.
    TruncatedTable,
    /// An email body part could not be fully decoded (bad charset or transfer encoding).
    EncodingProblem,
    /// An EPUB spine item is missing from the manifest or the archive.
    MissingChapter,
    /// Output was cut to a caller's size limit (agent tool `max_chars`).
    Truncated,
    /// Any other issue, e.g. from a custom [`crate::registry::FormatParser`].
    Other,
}

impl WarningCode {
    /// The `snake_case` code, e.g. `"truncated_sheet"`.
    pub fn as_str(&self) -> &'static str {
        match self {
            WarningCode::TruncatedSheet => "truncated_sheet",
            WarningCode::HiddenSheetSkipped => "hidden_sheet_skipped",
            WarningCode::SheetError => "sheet_error",
            WarningCode::HiddenSlideSkipped => "hidden_slide_skipped",
            WarningCode::SlideError => "slide_error",
            WarningCode::HiddenContentSkipped => "hidden_content_skipped",
            WarningCode::TruncatedPdf => "truncated_pdf",
            WarningCode::PdfUnmappedFont => "pdf_unmapped_font",
            WarningCode::PdfNoText => "pdf_no_text",
            WarningCode::PdfRtlUncertain => "pdf_rtl_uncertain",
            WarningCode::InvalidUtf8 => "invalid_utf8",
            WarningCode::MalformedCsv => "malformed_csv",
            WarningCode::TruncatedTable => "truncated_table",
            WarningCode::EncodingProblem => "encoding_problem",
            WarningCode::MissingChapter => "missing_chapter",
            WarningCode::Truncated => "truncated",
            WarningCode::Other => "other",
        }
    }
}

impl std::fmt::Display for WarningCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A non-fatal issue found while converting a document.
///
/// Match on [`Warning::code`]; `detail` is human-readable and may change.
/// `Display` renders `"<code>: <detail>"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Warning {
    pub code: WarningCode,
    pub detail: String,
}

impl Warning {
    pub fn new(code: WarningCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for Warning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

/// Document-level metadata. Every field is `None` when absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Metadata {
    /// Summary (`og:description`, `<meta name=description>`, JSON-LD `description`).
    pub description: Option<String>,
    /// Author name(s), comma-separated (`<meta name=author>`, JSON-LD `author`).
    pub author: Option<String>,
    /// Publication date as written in the source, typically ISO 8601.
    pub published: Option<String>,
    /// Content language (`<html lang>`, `Content-Language`, `og:locale`).
    pub language: Option<String>,
    /// Canonical URL (`<link rel=canonical>`, `og:url`, JSON-LD `url`).
    pub canonical_url: Option<String>,
    /// Site / publisher name (`og:site_name`, JSON-LD `publisher.name`).
    pub site_name: Option<String>,
    /// Lead image URL (`og:image`, `twitter:image`, JSON-LD `image`).
    pub image: Option<String>,
}

impl Metadata {
    /// True when no field is set.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Counters describing the extracted content; `None` when not applicable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ExtractionStats {
    /// Pages (paged formats).
    pub pages: Option<usize>,
    /// Sheets rendered (spreadsheets; empty and skipped sheets excluded).
    pub sheets: Option<usize>,
    /// Data rows rendered across all sheets / the CSV table (header rows excluded).
    pub rows: Option<usize>,
    /// Non-empty paragraphs, headings and list items (DOCX, ODT, plain text, Markdown).
    pub paragraphs: Option<usize>,
    /// Tables (DOCX, ODT, Markdown, CSV/TSV).
    pub tables: Option<usize>,
    /// Non-empty cells rendered (Jupyter notebooks).
    pub cells: Option<usize>,
    /// Attachments listed (email).
    pub attachments: Option<usize>,
    /// Chapters rendered (EPUB).
    pub chapters: Option<usize>,
}

/// Result of [`Markkit::parse_document`]: the IR plus metadata, not rendered.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ParsedDocument {
    /// Optional PDF source geometry, independent of semantic IR transforms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::layout::PdfLayout>,
    /// Canonical IR (blocks carry [`crate::ir::Source`] when
    /// [`MarkkitBuilder::track_sources`] is enabled).
    pub document: Document,
    /// Document title when known.
    pub title: Option<String>,
    /// Format the document was parsed as.
    pub format: Format,
    /// Non-fatal issues (see [`Extraction::warnings`]).
    pub warnings: Vec<Warning>,
    /// Format-specific counters.
    pub stats: ExtractionStats,
    /// Document metadata (see [`Extraction::metadata`]).
    pub metadata: Metadata,
    /// Extracted pages and sizes in output order (PDF with `split_pages(true)`).
    /// Top-level IR blocks carry [`crate::ir::Source::page`] to match them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<Vec<PageInfo>>,
}

impl ParsedDocument {
    /// IR plus format with empty metadata (for custom
    /// [`crate::registry::FormatParser`]s).
    pub fn new(document: Document, format: Format) -> Self {
        Self {
            layout: None,
            document,
            title: None,
            format,
            warnings: Vec::new(),
            stats: ExtractionStats::default(),
            metadata: Metadata::default(),
            pages: None,
        }
    }

    /// Render to Markdown, keeping the metadata.
    pub fn render(mut self) -> Extraction {
        let markdown = crate::render::MarkdownRenderer::new().render(&self.document);
        let pages = self.pages.take().map(|info| {
            self.render_pages(info, |doc| {
                Ok(crate::render::MarkdownRenderer::new().render(doc))
            })
            .unwrap_or_default()
        });
        let mut out = self.into_extraction(markdown);
        out.pages = pages;
        out
    }

    /// [`ParsedDocument::render`] with `max_output_size` and the deadline
    /// enforced. With `chunk_words > 0` also chunks; chunk text shares the
    /// output budget with the Markdown.
    fn render_bounded(
        mut self,
        max_output: usize,
        chunk_words: usize,
        budget: &Budget,
    ) -> crate::Result<Extraction> {
        let markdown = crate::render::MarkdownRenderer::new().render_bounded(
            &self.document,
            max_output,
            budget,
        )?;
        let mut remaining = max_output - markdown.len();
        // Chunk before per-page rendering, which moves blocks out of the IR.
        let chunks = if chunk_words > 0 {
            let chunks =
                crate::chunk::chunk_bounded(&self.document, chunk_words, remaining, budget)?;
            remaining -= chunks.iter().map(|c| c.text.len()).sum::<usize>();
            chunks
        } else {
            Vec::new()
        };
        let pages = match self.pages.take() {
            Some(info) => Some(self.render_pages(info, |doc| {
                let md = crate::render::MarkdownRenderer::new()
                    .render_bounded(doc, remaining, budget)?;
                remaining -= md.len();
                Ok(md)
            })?),
            None => None,
        };
        let mut out = self.into_extraction(markdown);
        out.chunks = chunks;
        out.pages = pages;
        Ok(out)
    }

    /// Render each page's top-level blocks. Blocks move out of the IR (it is
    /// not returned), so no copy is made; a block without a page (added by a
    /// transform) stays with the page before it. Pages are unique, so a page
    /// number names one slot.
    fn render_pages(
        &mut self,
        info: Vec<PageInfo>,
        mut render: impl FnMut(&Document) -> crate::Result<String>,
    ) -> crate::Result<Vec<PageOutput>> {
        let slots: std::collections::HashMap<u32, usize> =
            info.iter().enumerate().map(|(i, p)| (p.page, i)).collect();
        let mut groups: Vec<Vec<crate::ir::Node>> = vec![Vec::new(); info.len()];
        let mut slot = 0;
        for node in std::mem::take(&mut self.document.nodes) {
            if let Some(i) = node
                .source()
                .and_then(|s| s.page)
                .and_then(|p| slots.get(&p))
            {
                slot = *i;
            }
            if let Some(g) = groups.get_mut(slot) {
                g.push(node);
            }
        }
        let mut out = Vec::with_capacity(info.len());
        for (p, nodes) in info.into_iter().zip(groups) {
            let markdown = render(&Document::new(nodes))?;
            out.push(PageOutput {
                page: p.page,
                width: p.width,
                height: p.height,
                has_text: !markdown.trim().is_empty(),
                markdown,
            });
        }
        Ok(out)
    }

    fn into_extraction(self, markdown: String) -> Extraction {
        Extraction {
            pages: None,
            layout: self.layout,
            markdown,
            title: self.title,
            format: self.format,
            warnings: self.warnings,
            stats: self.stats,
            metadata: self.metadata,
            chunks: Vec::new(),
        }
    }
}

/// Run a parser, converting a panic into an error (defence in depth for
/// third-party parsers; only effective when built with `panic = "unwind"`, which
/// markkit's own release profile uses).
fn guarded<T>(
    what: &str,
    make_err: fn(String) -> Error,
    f: impl FnOnce() -> crate::Result<T>,
) -> crate::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        Err(make_err(format!(
            "{what} parser panicked on malformed input"
        )))
    })
}

/// Core extraction engine.
///
/// Use [`MarkkitBuilder`] to create a configured instance. Holds only its
/// configuration: cloning is cheap enough to give each task its own copy, and
/// one instance can be shared across threads (`Send + Sync`).
#[derive(Debug, Clone)]
pub struct Markkit {
    config: MarkkitBuilder,
}

impl Markkit {
    /// Create a new Markkit instance with the given configuration.
    pub fn new(config: MarkkitBuilder) -> Self {
        Self { config }
    }

    /// Create a builder for configuring extraction.
    pub fn builder() -> MarkkitBuilder {
        MarkkitBuilder::default()
    }

    /// Extract markdown from an HTML string.
    pub async fn extract_html(&self, html: &str) -> crate::Result<String> {
        self.extract_html_sync(html)
    }

    /// Synchronous HTML extraction (no async needed for parsing).
    pub fn extract_html_sync(&self, html: &str) -> crate::Result<String> {
        self.config.limits.check_input(html.len())?;

        #[cfg(feature = "html")]
        {
            let budget = Budget::new(&self.config.limits);
            let doc = self.parse_html_with(html, &budget)?;
            crate::render::MarkdownRenderer::new().render_bounded(
                &doc,
                self.config.limits.max_output_size,
                &budget,
            )
        }
        #[cfg(not(feature = "html"))]
        Err(Error::UnsupportedFormat(
            "HTML support requires the 'html' feature".to_string(),
        ))
    }

    /// Parse HTML into the IR without rendering.
    #[cfg(feature = "html")]
    pub fn parse_html(&self, html: &str) -> crate::Result<crate::ir::Document> {
        self.config.limits.check_input(html.len())?;
        self.parse_html_with(html, &Budget::new(&self.config.limits))
    }

    /// Parse HTML once for content picking and filtered rendering: walk
    /// [`crate::html::HtmlPage::events`], then render chosen nodes as
    /// Markdown, text or sanitized HTML with an [`crate::html::HtmlFilter`].
    /// Input size, node count and the nesting cap apply here
    /// ([`Error::ResourceLimit`]); each render gets a fresh deadline and the
    /// output cap. `base_url` overrides the builder's for this page; a
    /// `<base href>` in the page still applies on top of it.
    ///
    /// ```
    /// use markkit::html::{Action, RenderOptions};
    /// let page = markkit::Markkit::builder()
    ///     .build()
    ///     .parse_html_page("<nav>menu</nav><article><h1>T</h1><p>Body</p><p class=ad>Buy</p></article>", None)
    ///     .unwrap();
    /// let article = page
    ///     .events()
    ///     .find_map(|e| match e {
    ///         markkit::html::Event::Start(el) if el.name() == "article" => Some(el.key()),
    ///         _ => None,
    ///     })
    ///     .unwrap();
    /// let mut drop_ads = |el: &markkit::html::ElementView<'_>| {
    ///     if el.attr("class") == Some("ad") { Action::Skip } else { Action::Keep }
    /// };
    /// let md = page.markdown(Some(article), &RenderOptions::new(), &mut drop_ads).unwrap();
    /// assert_eq!(md, "# T\n\nBody\n");
    /// ```
    #[cfg(feature = "html")]
    pub fn parse_html_page(
        &self,
        html: &str,
        base_url: Option<&str>,
    ) -> crate::Result<crate::html::HtmlPage> {
        match base_url {
            Some(base) => {
                let mut config = self.config.clone();
                config.base_url = Some(base.to_string());
                crate::html::HtmlPage::parse(&config, html)
            }
            None => crate::html::HtmlPage::parse(&self.config, html),
        }
    }

    #[cfg(feature = "html")]
    fn parse_html_with(&self, html: &str, budget: &Budget) -> crate::Result<crate::ir::Document> {
        let mut doc = crate::html::HtmlParser::with_budget(&self.config, budget).parse(html)?;
        self.config.transforms.apply(&mut doc)?;
        Ok(doc)
    }

    /// Extract markdown from raw bytes, auto-detecting the format.
    ///
    /// Thin wrapper over [`Markkit::extract_document`] that returns only the Markdown.
    pub async fn extract_bytes(
        &self,
        bytes: &[u8],
        content_type: Option<&str>,
    ) -> crate::Result<String> {
        self.extract_document_sync(
            bytes,
            DocumentHint {
                content_type,
                file_name: None,
            },
        )
        .map(|e| e.markdown)
    }

    /// Convert a document (HTML, PDF, DOCX, PPTX, ODT, XLSX/XLSB/XLS/ODS, plain text, Markdown,
    /// CSV/TSV, Jupyter notebooks, email, EPUB) to Markdown with metadata.
    ///
    /// The format is detected from `hint.content_type`, then the extension of
    /// `hint.file_name`, then magic bytes. Parsing is CPU-bound and runs inline;
    /// see [`Markkit::extract_document_sync`] for use with `spawn_blocking`.
    pub async fn extract_document(
        &self,
        bytes: &[u8],
        hint: DocumentHint<'_>,
    ) -> crate::Result<Extraction> {
        self.extract_document_sync(bytes, hint)
    }

    /// Synchronous [`Markkit::extract_document`].
    ///
    /// Errors: [`Error::ResourceLimit`] when any [`Limits`](crate::Limits) value is
    /// exceeded, [`Error::UnsupportedFormat`] for unknown formats or formats whose
    /// feature is disabled, and a format-specific variant for malformed input.
    pub fn extract_document_sync(
        &self,
        bytes: &[u8],
        hint: DocumentHint<'_>,
    ) -> crate::Result<Extraction> {
        self.extract_document_with(bytes, hint, &Budget::new(&self.config.limits))
    }

    fn extract_document_with(
        &self,
        bytes: &[u8],
        hint: DocumentHint<'_>,
        budget: &Budget,
    ) -> crate::Result<Extraction> {
        let (parsed, _) = self.parse_document_paged(bytes, hint, budget)?;
        parsed.render_bounded(
            self.config.limits.max_output_size,
            self.config.chunk_words,
            budget,
        )
    }

    /// Parse a document (HTML, PDF, DOCX, PPTX, XLSX/XLSB/XLS/ODS, plain text, Markdown) into the IR without
    /// rendering. Same detection and errors as [`Markkit::extract_document`].
    pub async fn parse_document(
        &self,
        bytes: &[u8],
        hint: DocumentHint<'_>,
    ) -> crate::Result<ParsedDocument> {
        self.parse_document_sync(bytes, hint)
    }

    /// Synchronous [`Markkit::parse_document`].
    pub fn parse_document_sync(
        &self,
        bytes: &[u8],
        hint: DocumentHint<'_>,
    ) -> crate::Result<ParsedDocument> {
        self.parse_document_with(bytes, hint, &Budget::new(&self.config.limits))
    }

    fn parse_document_with(
        &self,
        bytes: &[u8],
        hint: DocumentHint<'_>,
        budget: &Budget,
    ) -> crate::Result<ParsedDocument> {
        let (mut parsed, forced) = self.parse_document_paged(bytes, hint, budget)?;
        if forced {
            // Pages were recorded only for chunking / header removal.
            parsed.document.visit_mut(&mut |n| n.clear_source());
        }
        Ok(parsed)
    }

    /// Parse, recording page provenance for paged formats when chunking or
    /// header removal needs it (second value: it was forced on), then drop
    /// running headers and footers for paged formats without PDF geometry.
    fn parse_document_paged(
        &self,
        bytes: &[u8],
        hint: DocumentHint<'_>,
        budget: &Budget,
    ) -> crate::Result<(ParsedDocument, bool)> {
        self.config.limits.check_input(bytes.len())?;

        let format = Format::detect(bytes, hint);
        if let Some(p) = self.config.parsers.select(bytes, hint, format) {
            return Ok((self.parse_custom(p, bytes, budget)?, false));
        }
        let paged = matches!(
            format,
            Format::Pdf | Format::Pptx | Format::Ppt | Format::Odp | Format::Odt
        );
        let wants_pages = self.config.chunk_words > 0 || self.config.remove_repeated_headers;
        // PDF records pages anyway when keeping layout or splitting pages.
        let has_pages = self.config.track_sources
            || (format == Format::Pdf && (self.config.pdf_layout || self.config.split_pages));
        let forced = paged && wants_pages && !has_pages;
        let owned;
        let this = if forced {
            let mut config = self.config.clone();
            config.track_sources = true;
            owned = Markkit::new(config);
            &owned
        } else {
            self
        };
        let mut parsed = this.parse_builtin(format, bytes, hint, budget)?;
        if self.config.remove_repeated_headers && paged && format != Format::Pdf {
            crate::transform::remove_repeated_page_blocks(&mut parsed.document);
        }
        Ok((parsed, forced))
    }

    fn parse_builtin(
        &self,
        format: Format,
        bytes: &[u8],
        hint: DocumentHint<'_>,
        budget: &Budget,
    ) -> crate::Result<ParsedDocument> {
        match format {
            Format::Html => self.parse_html_doc(bytes, budget),
            Format::Pdf => self.parse_pdf(bytes, budget),
            Format::Docx => self.parse_docx(bytes, budget),
            Format::Xlsx | Format::Xlsb | Format::Xls | Format::Ods => {
                self.parse_spreadsheet(bytes, budget)
            }
            Format::PlainText => self.parse_plain_text(bytes, budget),
            Format::Markdown => self.parse_markdown(bytes, budget),
            Format::Csv | Format::Tsv => self.parse_csv(bytes, format, budget),
            Format::Notebook => self.parse_notebook(bytes, budget),
            Format::Eml => self.parse_email(bytes, budget),
            Format::Odt => self.parse_odt(bytes, budget),
            Format::Odp => self.parse_odp(bytes, budget),
            Format::Doclang => self.parse_doclang(bytes, budget),
            Format::Rtf => self.parse_rtf(bytes, budget),
            Format::Epub => self.parse_epub(bytes, budget),
            Format::Doc => self.parse_doc(bytes, budget),
            Format::Pptx => self.parse_pptx(bytes, budget),
            Format::Ppt => self.parse_ppt(bytes, budget),
            other => Err(Error::UnsupportedFormat(match hint.content_type {
                Some(ct) => format!("{ct} ({other})"),
                None => other.to_string(),
            })),
        }
    }

    fn parse_custom(
        &self,
        p: &dyn crate::registry::FormatParser,
        bytes: &[u8],
        budget: &Budget,
    ) -> crate::Result<ParsedDocument> {
        let mut parsed = guarded(p.name(), Error::Parser, || p.parse(bytes, &self.config))?;
        // Custom parsers are not interruptible: check the deadline afterwards.
        budget.check_time()?;
        self.config.transforms.apply(&mut parsed.document)?;
        Ok(parsed)
    }

    #[cfg(feature = "html")]
    fn parse_html_doc(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        // `str::from_utf8` has a word-at-a-time ASCII path that
        // `from_utf8_lossy` lacks (~7 instructions/byte on a 344 KB page);
        // fall back to lossy only for invalid input.
        let text = std::str::from_utf8(bytes).map_or_else(
            |_| String::from_utf8_lossy(bytes),
            std::borrow::Cow::Borrowed,
        );
        let parser = crate::html::HtmlParser::with_budget(&self.config, budget);
        let (mut doc, page) = parser.parse_page(&text)?;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Html);
        p.title = page.title;
        p.metadata = page.metadata;
        Ok(p)
    }

    #[cfg(not(feature = "html"))]
    fn parse_html_doc(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "HTML support requires the 'html' feature".to_string(),
        ))
    }

    fn parse_plain_text(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let decoded = crate::text::decode(bytes);
        budget.check_time()?;
        let (mut doc, paragraphs) = crate::text::plain_to_ir(&decoded.text, budget)?;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::PlainText);
        p.warnings = decoded.warnings;
        p.stats.paragraphs = Some(paragraphs);
        Ok(p)
    }

    fn parse_csv(
        &self,
        bytes: &[u8],
        format: Format,
        budget: &Budget,
    ) -> crate::Result<ParsedDocument> {
        let decoded = crate::text::decode(bytes);
        budget.check_time()?;
        let out = crate::csv::parse(&decoded.text, format == Format::Tsv, &self.config, budget)?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, format);
        p.warnings = decoded.warnings;
        p.warnings.extend(out.warnings);
        p.stats.rows = Some(out.rows);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(feature = "epub")]
    fn parse_epub(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("EPUB", Error::EpubExtract, || {
            crate::epub::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Epub);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.chapters = Some(out.chapters);
        Ok(p)
    }

    #[cfg(not(feature = "epub"))]
    fn parse_epub(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "EPUB support requires the 'epub' feature".to_string(),
        ))
    }

    #[cfg(feature = "odt")]
    fn parse_odt(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("ODT", Error::OdtExtract, || {
            crate::odt::parse(bytes, &self.config, budget, crate::odt::OdfKind::Text)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Odt);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.paragraphs = Some(out.paragraphs);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(not(feature = "odt"))]
    fn parse_odt(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "ODT support requires the 'odt' feature".to_string(),
        ))
    }

    #[cfg(feature = "odt")]
    fn parse_odp(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("ODP", Error::OdpExtract, || {
            crate::odt::parse(
                bytes,
                &self.config,
                budget,
                crate::odt::OdfKind::Presentation,
            )
            .map_err(|e| match e {
                Error::OdtExtract(m) => Error::OdpExtract(m),
                other => other,
            })
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Odp);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.pages = Some(out.slides);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(not(feature = "odt"))]
    fn parse_odp(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "ODP support requires the 'odt' feature".to_string(),
        ))
    }

    #[cfg(feature = "rtf")]
    fn parse_rtf(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("RTF", Error::RtfExtract, || {
            crate::rtf::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Rtf);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.paragraphs = Some(out.paragraphs);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(not(feature = "rtf"))]
    fn parse_rtf(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "RTF support requires the 'rtf' feature".to_string(),
        ))
    }

    #[cfg(feature = "doclang")]
    fn parse_doclang(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("DocLang", Error::DoclangExtract, || {
            crate::doclang::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Doclang);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.pages = out.pages;
        p.stats.paragraphs = Some(out.paragraphs);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(not(feature = "doclang"))]
    fn parse_doclang(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "DocLang support requires the 'doclang' feature".to_string(),
        ))
    }

    #[cfg(feature = "email")]
    fn parse_email(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("email", Error::EmailExtract, || {
            crate::eml::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Eml);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.attachments = Some(out.attachments);
        Ok(p)
    }

    #[cfg(not(feature = "email"))]
    fn parse_email(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "email support requires the 'email' feature".to_string(),
        ))
    }

    fn parse_notebook(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let decoded = crate::text::decode(bytes);
        budget.check_time()?;
        let out = crate::notebook::parse(&decoded.text, &self.config, budget)?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Notebook);
        p.title = out.title;
        p.warnings = decoded.warnings;
        p.stats.cells = Some(out.cells);
        Ok(p)
    }

    #[cfg(feature = "markdown")]
    fn parse_markdown(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let decoded = crate::text::decode(bytes);
        budget.check_time()?;
        let out = crate::markdown::parse(&decoded.text, &self.config, budget)?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Markdown);
        p.title = out.title;
        p.warnings = decoded.warnings;
        p.stats.paragraphs = Some(out.paragraphs);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(not(feature = "markdown"))]
    fn parse_markdown(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "Markdown support requires the 'markdown' feature".to_string(),
        ))
    }

    #[cfg(feature = "docx")]
    fn parse_docx(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("DOCX", Error::DocxExtract, || {
            crate::docx::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Docx);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.paragraphs = Some(out.paragraphs);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(not(feature = "docx"))]
    fn parse_docx(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "DOCX support requires the 'docx' feature".to_string(),
        ))
    }

    #[cfg(feature = "pptx")]
    fn parse_pptx(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("PPTX", Error::PptxExtract, || {
            crate::pptx::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Pptx);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.pages = Some(out.slides);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(not(feature = "pptx"))]
    fn parse_pptx(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "PPTX support requires the 'pptx' feature".to_string(),
        ))
    }

    #[cfg(feature = "doc")]
    fn parse_doc(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("DOC", Error::DocExtract, || {
            crate::doc::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Doc);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.paragraphs = Some(out.paragraphs);
        p.stats.tables = Some(out.tables);
        Ok(p)
    }

    #[cfg(not(feature = "doc"))]
    fn parse_doc(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "legacy Word (.doc) support requires the 'doc' feature".to_string(),
        ))
    }

    #[cfg(feature = "ppt")]
    fn parse_ppt(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("PPT", Error::PptExtract, || {
            crate::ppt::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, Format::Ppt);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.pages = Some(out.slides);
        Ok(p)
    }

    #[cfg(not(feature = "ppt"))]
    fn parse_ppt(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "legacy PowerPoint (.ppt) support requires the 'ppt' feature".to_string(),
        ))
    }

    #[cfg(feature = "spreadsheet")]
    fn parse_spreadsheet(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("spreadsheet", Error::SpreadsheetExtract, || {
            crate::spreadsheet::parse(bytes, &self.config, budget)
        })?;
        let mut doc = out.doc;
        self.config.transforms.apply(&mut doc)?;
        let mut p = ParsedDocument::new(doc, out.format);
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.sheets = Some(out.sheets);
        p.stats.rows = Some(out.rows);
        Ok(p)
    }

    #[cfg(not(feature = "spreadsheet"))]
    fn parse_spreadsheet(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "spreadsheet support requires the 'spreadsheet' feature".to_string(),
        ))
    }

    /// Fetch a URL and extract markdown from the response.
    ///
    /// Treats the URL as untrusted (threat model T3): only `http`/`https`;
    /// loopback, private, link-local and other non-public addresses are
    /// refused with [`Error::UrlBlocked`] on every hop (including after DNS
    /// resolution) unless [`MarkkitBuilder::allow_private_networks`] is set;
    /// [`MarkkitBuilder::allow_host`] restricts hosts; redirects capped by
    /// `max_redirects`; body capped by `max_input_size`; fetch, parse and render
    /// together capped by `limits.timeout` ([`Error::ResourceLimit`]).
    ///
    /// Relative links and images resolve against the final URL after redirects.
    #[cfg(feature = "http_client")]
    pub async fn extract_url(&self, url: &str) -> crate::Result<String> {
        self.extract_url_document(url).await.map(|e| e.markdown)
    }

    /// [`Markkit::extract_url`] with metadata (format, title, warnings, stats).
    ///
    /// The response `Content-Type` is the format hint; same URL policy and limits.
    /// Relative HTML URLs resolve against the final URL after redirects.
    #[cfg(feature = "http_client")]
    pub async fn extract_url_document(&self, url: &str) -> crate::Result<Extraction> {
        let start = std::time::Instant::now();
        let fetched = crate::fetch::fetch(url, &self.config).await?;
        // Fetch, parse and render share one `timeout` budget.
        let budget = Budget::starting_at(&self.config.limits, start);
        let mut config = self.config.clone();
        config.base_url = Some(fetched.url);
        Markkit::new(config).extract_document_with(
            &fetched.bytes,
            DocumentHint {
                content_type: fetched.content_type.as_deref(),
                file_name: None,
            },
            &budget,
        )
    }

    #[cfg(feature = "pdf")]
    fn parse_pdf(&self, bytes: &[u8], budget: &Budget) -> crate::Result<ParsedDocument> {
        let out = guarded("PDF", Error::PdfExtract, || {
            crate::pdf::parse(bytes, &self.config, budget)
        })?;
        let mut p = ParsedDocument::new(out.doc, Format::Pdf);
        p.layout = out.layout;
        self.config.transforms.apply(&mut p.document)?;
        p.title = out.title;
        p.warnings = out.warnings;
        p.stats.tables = Some(
            p.document
                .nodes
                .iter()
                .filter(|n| matches!(n, crate::ir::Node::Table { .. }))
                .count(),
        );
        p.stats.pages = Some(out.pages);
        if self.config.split_pages {
            p.pages = Some(out.page_sizes);
        }
        Ok(p)
    }

    #[cfg(not(feature = "pdf"))]
    fn parse_pdf(&self, _bytes: &[u8], _budget: &Budget) -> crate::Result<ParsedDocument> {
        Err(Error::UnsupportedFormat(
            "PDF support requires the 'pdf' feature".to_string(),
        ))
    }

    /// Access the current configuration.
    pub fn config(&self) -> &MarkkitBuilder {
        &self.config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_builder_defaults() {
        let m = Markkit::builder().build();
        assert_eq!(m.config().limits.max_input_size, 50 * 1024 * 1024);
        assert!(m.config().preserve_links);
    }

    #[test]
    fn markkit_is_clone_debug_send_sync() {
        fn assert_traits<T: Clone + std::fmt::Debug + Send + Sync + 'static>() {}
        assert_traits::<Markkit>();
        let m = Markkit::builder().max_sheet_rows(7).build();
        let c = m.clone();
        assert_eq!(c.config().limits.max_sheet_rows, 7);
        assert!(format!("{m:?}").contains("max_sheet_rows: 7"));
    }

    #[test]
    fn warnings_display_and_serialize_structured() {
        let w = Warning::new(
            WarningCode::TruncatedSheet,
            "sheet 'S' truncated to 10 rows",
        );
        assert_eq!(
            w.to_string(),
            "truncated_sheet: sheet 'S' truncated to 10 rows"
        );
        assert_eq!(
            serde_json::to_value(&w).unwrap(),
            serde_json::json!({"code": "truncated_sheet", "detail": "sheet 'S' truncated to 10 rows"})
        );
        for code in [
            WarningCode::TruncatedSheet,
            WarningCode::HiddenSheetSkipped,
            WarningCode::SheetError,
            WarningCode::HiddenSlideSkipped,
            WarningCode::SlideError,
            WarningCode::Truncated,
        ] {
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::Value::String(code.as_str().into())
            );
        }
    }

    #[tokio::test]
    async fn test_resource_limit() {
        let m = Markkit::builder().max_input_size(10).build();
        let result = m.extract_html("hello world!").await;
        assert!(matches!(result, Err(Error::ResourceLimit(_))));
    }
}
