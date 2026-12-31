use std::time::Duration;

use crate::extract::Markkit;
use crate::limits::Limits;

/// Local OCR implementation for textless PDF pages. Tesseract is the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PdfOcrBackend {
    #[default]
    Tesseract,
    /// Rust inference; requires `pdf-ocr-ocrs` and explicit local ONNX models.
    Ocrs,
}
impl std::str::FromStr for PdfOcrBackend {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "tesseract" => Ok(Self::Tesseract),
            "ocrs" => Ok(Self::Ocrs),
            _ => Err("OCR backend must be tesseract or ocrs".into()),
        }
    }
}

/// How PDF text is grouped into reading order, tables and paragraphs.
///
/// Decision: `Auto` is the full analyzer. The other modes switch off or
/// loosen individual passes; they never add work, so limits hold for all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PdfLayoutMode {
    /// Columns from vertical gutters, ruled tables, and borderless tables
    /// backed by numeric data or header styling.
    #[default]
    Auto,
    /// One line per baseline, top to bottom: no column or table inference.
    /// Use for rotated content, ragged tables or doubtful column order.
    Raw,
    /// Prose first: column reading order and ruled (drawn) tables only.
    Columns,
    /// Table first: aligned rows of three or more become tables without
    /// numeric or header evidence.
    Tables,
}
impl std::str::FromStr for PdfLayoutMode {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "raw" => Ok(Self::Raw),
            "columns" => Ok(Self::Columns),
            "tables" => Ok(Self::Tables),
            _ => Err("PDF layout mode must be auto, raw, columns or tables".into()),
        }
    }
}

/// One-based PDF page ranges in request order, e.g. `1,3-5`, `2-` (to the
/// last page) or `3,1` (reordered). Selecting a page twice is an error.
///
/// Decision: ranges are stored, never expanded, so `1-4000000000` costs no
/// memory; expansion stops at `max_pdf_pages`. The text form is capped at
/// [`PageSelection::MAX_LEN`] bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSelection(Vec<(u32, Option<u32>)>);

impl PageSelection {
    /// Longest accepted selection string, in bytes.
    pub const MAX_LEN: usize = 4096;

    /// Pages from `first` to `last` inclusive (`None` = the last page).
    pub fn range(first: u32, last: Option<u32>) -> Result<Self, String> {
        let mut s = Self(Vec::new());
        s.push(first, last)?;
        Ok(s)
    }

    fn push(&mut self, first: u32, last: Option<u32>) -> Result<(), String> {
        if first == 0 || last == Some(0) {
            return Err("PDF pages are numbered from 1".into());
        }
        if last.is_some_and(|l| l < first) {
            return Err(format!("reversed page range {first}-{}", last.unwrap()));
        }
        self.0.push((first, last));
        Ok(())
    }

    /// Zero-based page indexes for a document of `total` pages, at most
    /// `cap` of them. The flag is true when the selection had more.
    /// Errors when a page is past the end of the document.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(crate) fn resolve(&self, total: usize, cap: usize) -> Result<(Vec<usize>, bool), String> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for &(first, last) in &self.0 {
            let end = last.map_or(total, |l| l as usize);
            if first as usize > total || end > total {
                return Err(format!(
                    "page {} is out of range: the document has {total} page{}",
                    if first as usize > total {
                        first as usize
                    } else {
                        end
                    },
                    if total == 1 { "" } else { "s" }
                ));
            }
            for p in first as usize..=end {
                if out.len() == cap {
                    return Ok((out, true));
                }
                if !seen.insert(p) {
                    return Err(format!("page {p} is selected more than once"));
                }
                out.push(p - 1);
            }
        }
        Ok((out, false))
    }
}

impl std::str::FromStr for PageSelection {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.len() > Self::MAX_LEN {
            return Err(format!(
                "page selection is longer than {} bytes",
                Self::MAX_LEN
            ));
        }
        let num = |t: &str| -> Result<u32, String> {
            let t = t.trim();
            if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid page number {t:?}"));
            }
            t.parse::<u32>()
                .map_err(|_| format!("page number {t} is too large"))
        };
        let mut sel = Self(Vec::new());
        for item in value.split(',') {
            let item = item.trim();
            if item.is_empty() {
                return Err("empty item in page selection".into());
            }
            match item.split_once('-') {
                Some((a, b)) if b.trim().is_empty() => sel.push(num(a)?, None)?,
                Some((a, b)) => sel.push(num(a)?, Some(num(b)?))?,
                None => {
                    let n = num(item)?;
                    sel.push(n, Some(n))?;
                }
            }
        }
        Ok(sel)
    }
}

impl std::fmt::Display for PageSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, (a, b)) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            match b {
                Some(b) if b == a => write!(f, "{a}")?,
                Some(b) => write!(f, "{a}-{b}")?,
                None => write!(f, "{a}-")?,
            }
        }
        Ok(())
    }
}

/// Source order of right-to-left (Arabic, Hebrew, Persian, Urdu) text in a
/// PDF text layer. Markdown/IR text is returned in logical order; layout
/// spans and words keep the decoded strings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PdfRtl {
    /// Decide per line from word shapes (joining forms, word-final letters,
    /// function words, punctuation), then from the page, then assume visual
    /// order. Lines without their own evidence raise `pdf_rtl_uncertain`.
    #[default]
    Auto,
    /// The text layer is already logical: only expand presentation forms.
    Logical,
    /// Glyphs painted left to right in display order, RTL paragraphs.
    VisualRtl,
    /// Glyphs painted left to right in display order, LTR paragraphs with RTL spans.
    VisualLtr,
    /// Keep the decoded sequence and presentation forms.
    Preserve,
}

impl PdfRtl {
    /// The option spelling: `auto`, `logical`, `visual-rtl`, `visual-ltr`, `preserve`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Logical => "logical",
            Self::VisualRtl => "visual-rtl",
            Self::VisualLtr => "visual-ltr",
            Self::Preserve => "preserve",
        }
    }
}

impl serde::Serialize for PdfRtl {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for PdfRtl {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl std::str::FromStr for PdfRtl {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "logical" => Ok(Self::Logical),
            "visual-rtl" => Ok(Self::VisualRtl),
            "visual-ltr" => Ok(Self::VisualLtr),
            "preserve" => Ok(Self::Preserve),
            _ => Err(
                "PDF RTL order must be auto, logical, visual-rtl, visual-ltr or preserve".into(),
            ),
        }
    }
}

/// How HTML is turned into the element tree the converter walks. Every mode
/// gives the same Markdown for input the streaming builder accepts; `auto`
/// gives byte-identical output to `tree` for all input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HtmlRenderer {
    /// html5ever, the HTML spec's tree builder (handles every input).
    #[default]
    Tree,
    /// One-pass builder for in-body HTML (no doctype, comments, head,
    /// scripts, tables, forms or misnested formatting); other input fails
    /// with [`crate::Error::HtmlParse`] naming the construct.
    Streaming,
    /// Streaming when the input is in its subset, html5ever otherwise.
    Auto,
}

impl HtmlRenderer {
    /// The option spelling: `tree`, `streaming`, `auto`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tree => "tree",
            Self::Streaming => "streaming",
            Self::Auto => "auto",
        }
    }
}

impl std::str::FromStr for HtmlRenderer {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "tree" => Ok(Self::Tree),
            "streaming" => Ok(Self::Streaming),
            "auto" => Ok(Self::Auto),
            _ => Err("HTML renderer must be tree, streaming or auto".into()),
        }
    }
}

impl serde::Serialize for HtmlRenderer {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for HtmlRenderer {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Password for encrypted PDFs. `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct PdfPassword(String);

impl PdfPassword {
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }
    /// The password text.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for PdfPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PdfPassword(<redacted>)")
    }
}

/// Builder for configuring a Markkit instance.
#[derive(Debug, Clone)]
pub struct MarkkitBuilder {
    /// Resource limits (input/output size, time, nesting, nodes, archives,
    /// spreadsheets, redirects). See [`Limits`].
    pub limits: Limits,
    /// Whether to preserve link URLs in output.
    pub preserve_links: bool,
    /// Whether to preserve image references in output.
    pub preserve_images: bool,
    /// Whether to extract content from code blocks.
    pub extract_code_blocks: bool,
    /// CSS selectors for content to include (empty = include all).
    pub include_selectors: Vec<String>,
    /// CSS selectors for content to exclude.
    pub exclude_selectors: Vec<String>,
    /// Render hidden / very hidden sheets. Default: false (skipped with a warning).
    pub include_hidden_sheets: bool,
    /// Render content a reader never sees: HTML `hidden`, `aria-hidden="true"`,
    /// inline `display:none` / `visibility:hidden` / `opacity:0` / `font-size:0`,
    /// and DOCX `w:vanish` runs. Default: false (prompt-injection vector, T9).
    pub include_hidden_content: bool,
    /// Let `extract_url` reach loopback, private, link-local and other
    /// non-public addresses. Default: false (SSRF protection).
    pub allow_private_networks: bool,
    /// Hosts `extract_url` may contact, matched exactly and case-insensitively
    /// on every hop (empty = any public host).
    pub allowed_hosts: Vec<String>,
    /// Absolute URL that relative HTML links, images and metadata URLs resolve
    /// against (a document `<base href>` applies on top). `extract_url` uses the
    /// final response URL instead. Default: none (relative URLs kept as is).
    pub base_url: Option<String>,
    /// Record per-block provenance ([`crate::ir::Source`]) in the IR:
    /// HTML element XPath, DOCX block index, spreadsheet sheet and range.
    /// Default: false (no cost, no `source` in IR JSON).
    pub track_sources: bool,
    /// Retain PDF page dimensions and positioned text runs. Default: false.
    /// Source geometry is separate from the semantic IR and Markdown output.
    pub pdf_layout: bool,
    /// Remove running headers and footers: PDF text repeated in page margins,
    /// and for PPTX, PPT, ODP and ODT a short paragraph repeated first or last
    /// on at least two thirds of three or more pages. Default: false.
    pub remove_repeated_headers: bool,
    /// Split extractions into retrieval chunks of at most this many words
    /// ([`crate::Extraction::chunks`], see [`crate::chunk`]); clamped to
    /// `1..=`[`crate::chunk::MAX_CHUNK_WORDS`]. Default: 0 (off).
    pub chunk_words: usize,
    /// PDF pages to extract, in this order. Default: none (every page, up
    /// to `max_pdf_pages`).
    pub pdf_pages: Option<PageSelection>,
    /// PDF reading-order and table strategy. Default: [`PdfLayoutMode::Auto`].
    pub pdf_layout_mode: PdfLayoutMode,
    /// Also return Markdown per page in `Extraction::pages` (PDF only).
    /// Default: false.
    pub split_pages: bool,
    /// Render presentation speaker notes (PPTX, PPT, ODP) under `### Notes`.
    /// Default: false: notes are presenter-only text an audience never sees.
    pub include_slide_notes: bool,
    /// Source order of right-to-left PDF text. Default: [`PdfRtl::Auto`].
    pub pdf_rtl: PdfRtl,
    /// Password for encrypted PDFs, tried as user then owner password.
    /// Default: none (the empty user password, which opens most encrypted
    /// PDFs, is always tried).
    pub pdf_password: Option<PdfPassword>,
    /// OCR textless PDF pages with Hayro rendering and the selected OCR backend (`pdf-ocr` feature).
    pub pdf_ocr: bool,
    /// Installed Tesseract language(s), e.g. `eng` or `eng+deu`.
    pub pdf_ocr_language: String,
    /// OCR backend; requires `pdf_ocr(true)`. Default: Tesseract.
    pub pdf_ocr_backend: PdfOcrBackend,
    /// Local ONNX text detection model, required by the ocrs backend.
    pub pdf_ocr_detection_model: Option<std::path::PathBuf>,
    /// Local ONNX text recognition model, required by the ocrs backend.
    pub pdf_ocr_recognition_model: Option<std::path::PathBuf>,
    /// IR passes run after parsing, before rendering (see [`crate::transform`]).
    pub transforms: crate::transform::TransformChain,
    /// Keep only the detected main content (article body) of HTML pages,
    /// Readability-style. Include selectors win; falls back to the full body when
    /// nothing scores. Default: false.
    pub main_content: bool,
    /// HTML tree builder. Default: [`HtmlRenderer::Tree`].
    pub html_renderer: HtmlRenderer,
    /// Declarative HTML element rules, tried in order before the built-in
    /// mapping (see [`crate::rules`]).
    pub html_rules: Vec<crate::rules::HtmlRule>,
    /// Custom format parsers, consulted before the built-ins (see [`crate::registry`]).
    pub parsers: crate::registry::ParserRegistry,
}

impl Default for MarkkitBuilder {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            preserve_links: true,
            preserve_images: true,
            extract_code_blocks: true,
            include_selectors: Vec::new(),
            exclude_selectors: vec![
                "nav".into(),
                "footer".into(),
                "header".into(),
                "aside".into(),
                "script".into(),
                "style".into(),
            ],
            include_hidden_sheets: false,
            include_hidden_content: false,
            allow_private_networks: false,
            allowed_hosts: Vec::new(),
            base_url: None,
            track_sources: false,
            pdf_layout: false,
            remove_repeated_headers: false,
            chunk_words: 0,
            pdf_pages: None,
            pdf_layout_mode: PdfLayoutMode::Auto,
            split_pages: false,
            include_slide_notes: false,
            pdf_rtl: PdfRtl::Auto,
            pdf_password: None,
            pdf_ocr: false,
            pdf_ocr_language: "eng".into(),
            pdf_ocr_backend: PdfOcrBackend::default(),
            pdf_ocr_detection_model: None,
            pdf_ocr_recognition_model: None,
            transforms: Default::default(),
            main_content: false,
            html_renderer: HtmlRenderer::Tree,
            html_rules: Vec::new(),
            parsers: Default::default(),
        }
    }
}

impl MarkkitBuilder {
    /// Retain PDF source geometry in `ParsedDocument::layout` and
    /// `Extraction::layout`. Has no effect on other formats or Markdown.
    pub fn pdf_layout(mut self, enabled: bool) -> Self {
        self.pdf_layout = enabled;
        self
    }

    /// Remove running headers and footers (see the field docs).
    pub fn remove_repeated_headers(mut self, enabled: bool) -> Self {
        self.remove_repeated_headers = enabled;
        self
    }

    /// Emit retrieval chunks of at most `words` words; 0 turns chunking off.
    pub fn chunk_words(mut self, words: usize) -> Self {
        self.chunk_words = words;
        self
    }

    /// Extract only these PDF pages, in the given order. A page past the end
    /// of the document fails the extraction.
    pub fn pdf_pages(mut self, pages: PageSelection) -> Self {
        self.pdf_pages = Some(pages);
        self
    }

    /// PDF reading-order and table strategy (see [`PdfLayoutMode`]).
    pub fn pdf_layout_mode(mut self, mode: PdfLayoutMode) -> Self {
        self.pdf_layout_mode = mode;
        self
    }

    /// Return per-page Markdown, size and text flag in `Extraction::pages`
    /// (PDF only). Page Markdown counts against `max_output_size` together
    /// with the whole-document Markdown.
    pub fn split_pages(mut self, enabled: bool) -> Self {
        self.split_pages = enabled;
        self
    }

    /// Render speaker notes of PPTX, PPT and ODP slides. Default: false.
    pub fn include_slide_notes(mut self, yes: bool) -> Self {
        self.include_slide_notes = yes;
        self
    }

    /// HTML tree builder: `Auto` takes the faster one-pass builder whenever
    /// the input allows, with identical output (see [`HtmlRenderer`]).
    pub fn html_renderer(mut self, renderer: HtmlRenderer) -> Self {
        self.html_renderer = renderer;
        self
    }

    /// Source order of right-to-left PDF text (Arabic, Hebrew, Persian, Urdu).
    pub fn pdf_rtl(mut self, order: PdfRtl) -> Self {
        self.pdf_rtl = order;
        self
    }

    /// Password for an encrypted PDF (user or owner password). Files encrypted
    /// with an empty user password open without one.
    pub fn pdf_password(mut self, password: impl Into<String>) -> Self {
        self.pdf_password = Some(PdfPassword::new(password));
        self
    }

    pub fn pdf_ocr(mut self, enabled: bool) -> Self {
        self.pdf_ocr = enabled;
        self
    }

    pub fn pdf_ocr_language(mut self, language: impl Into<String>) -> Self {
        self.pdf_ocr_language = language.into();
        self
    }

    pub fn pdf_ocr_backend(mut self, backend: PdfOcrBackend) -> Self {
        self.pdf_ocr_backend = backend;
        self
    }
    pub fn pdf_ocr_detection_model(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.pdf_ocr_detection_model = Some(path.into());
        self
    }
    pub fn pdf_ocr_recognition_model(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.pdf_ocr_recognition_model = Some(path.into());
        self
    }

    pub fn max_input_size(mut self, size: usize) -> Self {
        self.limits.max_input_size = size;
        self
    }

    /// Replace all limits at once.
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Wall-clock budget per call (fetch + parse + render).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.limits.timeout = timeout;
        self
    }

    /// [`MarkkitBuilder::timeout`] in whole seconds.
    pub fn max_processing_secs(mut self, secs: u64) -> Self {
        self.limits.timeout = Duration::from_secs(secs);
        self
    }

    pub fn max_output_size(mut self, bytes: usize) -> Self {
        self.limits.max_output_size = bytes;
        self
    }

    /// Clamped to [`crate::limits::HARD_MAX_NESTING_DEPTH`].
    pub fn max_nesting_depth(mut self, depth: usize) -> Self {
        self.limits.max_nesting_depth = depth;
        self
    }

    pub fn max_nodes(mut self, nodes: usize) -> Self {
        self.limits.max_nodes = nodes;
        self
    }

    pub fn preserve_links(mut self, yes: bool) -> Self {
        self.preserve_links = yes;
        self
    }

    pub fn preserve_images(mut self, yes: bool) -> Self {
        self.preserve_images = yes;
        self
    }

    /// Record per-block provenance in the IR (see [`MarkkitBuilder::track_sources`] field).
    pub fn track_sources(mut self, yes: bool) -> Self {
        self.track_sources = yes;
        self
    }

    /// Append an IR transform pass; passes run in registration order.
    pub fn transform(mut self, t: impl crate::transform::Transform + 'static) -> Self {
        self.transforms.push(t);
        self
    }

    /// Add an HTML element rule: elements matching `selector` become `action`.
    pub fn html_rule(
        mut self,
        selector: impl Into<String>,
        action: crate::rules::ElementAction,
    ) -> Self {
        self.html_rules
            .push(crate::rules::HtmlRule::new(selector, action));
        self
    }

    /// Register a custom format parser; it runs instead of the built-in one
    /// for the formats it handles or the inputs it claims.
    pub fn parser(mut self, p: impl crate::registry::FormatParser + 'static) -> Self {
        self.parsers.push(p);
        self
    }

    pub fn include_selector(mut self, selector: impl Into<String>) -> Self {
        self.include_selectors.push(selector.into());
        self
    }

    pub fn exclude_selector(mut self, selector: impl Into<String>) -> Self {
        self.exclude_selectors.push(selector.into());
        self
    }

    pub fn max_archive_entries(mut self, n: usize) -> Self {
        self.limits.max_archive_entries = n;
        self
    }

    pub fn max_archive_entry_size(mut self, bytes: u64) -> Self {
        self.limits.max_archive_entry_size = bytes;
        self
    }

    pub fn max_archive_total_size(mut self, bytes: u64) -> Self {
        self.limits.max_archive_total_size = bytes;
        self
    }

    pub fn max_sheet_rows(mut self, rows: usize) -> Self {
        self.limits.max_sheet_rows = rows;
        self
    }

    pub fn max_sheet_cols(mut self, cols: usize) -> Self {
        self.limits.max_sheet_cols = cols;
        self
    }

    pub fn max_spreadsheet_cells(mut self, cells: u64) -> Self {
        self.limits.max_spreadsheet_cells = cells;
        self
    }

    pub fn include_hidden_sheets(mut self, yes: bool) -> Self {
        self.include_hidden_sheets = yes;
        self
    }

    /// Render hidden content (HTML hidden elements, DOCX hidden runs) instead of
    /// skipping it. Hidden text is a prompt-injection vector; keep the default
    /// (`false`) for content fed to LLMs.
    pub fn include_hidden_content(mut self, yes: bool) -> Self {
        self.include_hidden_content = yes;
        self
    }

    /// Allow `extract_url` to reach non-public addresses (loopback, RFC 1918,
    /// link-local, cloud metadata, ...). Only for trusted URLs.
    pub fn allow_private_networks(mut self, yes: bool) -> Self {
        self.allow_private_networks = yes;
        self
    }

    /// Restrict `extract_url` to this host (repeatable). Checked on every redirect hop.
    pub fn allow_host(mut self, host: impl Into<String>) -> Self {
        self.allowed_hosts.push(host.into());
        self
    }

    pub fn max_redirects(mut self, n: usize) -> Self {
        self.limits.max_redirects = n;
        self
    }

    pub fn max_pdf_pages(mut self, n: usize) -> Self {
        self.limits.max_pdf_pages = n;
        self
    }

    pub fn max_pdf_stream_size(mut self, bytes: usize) -> Self {
        self.limits.max_pdf_stream_size = bytes;
        self
    }

    pub fn max_pdf_decoded_size(mut self, bytes: usize) -> Self {
        self.limits.max_pdf_decoded_size = bytes;
        self
    }

    /// Resolve relative HTML URLs against this absolute URL. Ignored when it
    /// does not parse or cannot be a base (`data:`, `javascript:`, ...).
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// Extract only the detected main content of HTML pages (drops sidebars,
    /// comments, share bars and other boilerplate).
    pub fn main_content(mut self, yes: bool) -> Self {
        self.main_content = yes;
        self
    }

    pub fn build(self) -> Markkit {
        Markkit::new(self)
    }
}
