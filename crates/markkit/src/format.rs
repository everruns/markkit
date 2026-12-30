//! Format detection and content type handling.
//!
//! Decision: detection order is content type → file extension → magic bytes.
//! Generic types (`application/octet-stream`, `application/zip`, …) map to
//! [`Format::Unknown`] so they fall through to the next signal. Magic-byte
//! sniffing of ZIP/OLE2 containers scans raw bytes for well-known part / stream
//! names, so detection needs no archive dependency and works without any
//! format feature enabled. Parsers re-validate the container themselves.

use serde::{Deserialize, Serialize};

/// Detected document format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Format {
    Html,
    Pdf,
    /// Office Open XML word processing (`.docx`, `.docm`, `.dotx`).
    Docx,
    /// Legacy Word 97-2003 binary (`.doc`). Detected but not supported.
    Doc,
    /// EPUB e-book (`.epub`).
    Epub,
    /// OpenDocument text (`.odt`, `.ott`).
    Odt,
    /// OpenDocument presentation (`.odp`, `.otp`).
    Odp,
    /// DocLang XML (`.dclg`, `application/vnd.doclang.document+xml`).
    Doclang,
    /// Rich Text Format (`.rtf`, `application/rtf`, `text/rtf`).
    Rtf,
    /// Office Open XML spreadsheet (`.xlsx`, `.xlsm`, `.xltx`).
    Xlsx,
    /// Excel binary workbook (`.xlsb`).
    Xlsb,
    /// Legacy Excel 97-2003 binary (`.xls`).
    Xls,
    /// OpenDocument spreadsheet (`.ods`).
    Ods,
    /// Office Open XML presentation (`.pptx`, `.pptm`, `.ppsx`, `.potx`).
    Pptx,
    /// Legacy PowerPoint 97-2003 binary (`.ppt`). Detected but not supported.
    Ppt,
    /// Comma (or `;` / `|`) separated values (`.csv`).
    Csv,
    /// Tab separated values (`.tsv`, `.tab`).
    Tsv,
    /// Email message (`.eml`, `message/rfc822`).
    Eml,
    /// Jupyter notebook (`.ipynb`, nbformat 4). Serialized as `"ipynb"`.
    #[serde(rename = "ipynb")]
    Notebook,
    /// Plain text (`text/plain`, `.txt`). Never sniffed from bytes (nor CSV/TSV/Markdown).
    /// Serialized as `"text"`, same as `as_str`.
    #[serde(rename = "text")]
    PlainText,
    /// Markdown (`text/markdown`, `.md`), passed through normalized.
    Markdown,
    Unknown,
}

/// Optional hints that help identify a document's format.
///
/// Both fields are untrusted metadata (e.g. an HTTP `Content-Type` header and a
/// URL path or upload file name).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DocumentHint<'a> {
    /// MIME content type, parameters allowed (`text/html; charset=utf-8`).
    pub content_type: Option<&'a str>,
    /// File name or URL path; only the extension is used.
    pub file_name: Option<&'a str>,
}

impl<'a> DocumentHint<'a> {
    /// Hint with only a content type.
    pub fn content_type(content_type: &'a str) -> Self {
        Self {
            content_type: Some(content_type),
            file_name: None,
        }
    }

    /// Hint with only a file name / URL path.
    pub fn file_name(file_name: &'a str) -> Self {
        Self {
            content_type: None,
            file_name: Some(file_name),
        }
    }
}

const OLE2_MAGIC: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";
const ODS_MIMETYPE: &[u8] = b"mimetypeapplication/vnd.oasis.opendocument.spreadsheet";
const ODT_MIMETYPE: &[u8] = b"mimetypeapplication/vnd.oasis.opendocument.text";
const ODP_MIMETYPE: &[u8] = b"mimetypeapplication/vnd.oasis.opendocument.presentation";
const EPUB_MIMETYPE: &[u8] = b"mimetypeapplication/epub+zip";

impl Format {
    /// Short lowercase name (`"docx"`, `"xlsx"`, …).
    pub fn as_str(&self) -> &'static str {
        match self {
            Format::Html => "html",
            Format::Pdf => "pdf",
            Format::Docx => "docx",
            Format::Doc => "doc",
            Format::Odt => "odt",
            Format::Odp => "odp",
            Format::Doclang => "doclang",
            Format::Rtf => "rtf",
            Format::Epub => "epub",
            Format::Xlsx => "xlsx",
            Format::Xlsb => "xlsb",
            Format::Xls => "xls",
            Format::Ods => "ods",
            Format::Pptx => "pptx",
            Format::Ppt => "ppt",
            Format::Csv => "csv",
            Format::Tsv => "tsv",
            Format::Notebook => "ipynb",
            Format::Eml => "eml",
            Format::PlainText => "text",
            Format::Markdown => "markdown",
            Format::Unknown => "unknown",
        }
    }

    /// Detect format from a MIME content type string.
    pub fn from_content_type(content_type: &str) -> Self {
        let ct = content_type.to_lowercase();
        let ct = ct.split(';').next().unwrap_or("").trim();
        if ct.contains("text/html") || ct.contains("application/xhtml") {
            Format::Html
        } else if ct.contains("application/pdf") {
            Format::Pdf
        } else if ct.contains("wordprocessingml") || ct.contains("ms-word.document") {
            Format::Docx
        } else if ct.contains("msword") {
            Format::Doc
        } else if ct.contains("ms-excel.sheet.binary") {
            Format::Xlsb
        } else if ct.contains("spreadsheetml") || ct.contains("ms-excel.sheet") {
            Format::Xlsx
        } else if ct.contains("ms-excel") {
            Format::Xls
        } else if ct.contains("epub") {
            Format::Epub
        } else if ct.contains("vnd.doclang.document") {
            Format::Doclang
        } else if ct == "application/rtf" || ct == "text/rtf" || ct == "application/x-rtf" {
            Format::Rtf
        } else if ct.contains("opendocument.text") {
            Format::Odt
        } else if ct.contains("opendocument.presentation") {
            Format::Odp
        } else if ct.contains("opendocument.spreadsheet") {
            Format::Ods
        } else if ct.contains("presentationml") || ct.contains("ms-powerpoint.") {
            // `ms-powerpoint.presentation.macroEnabled.12` & co. are OOXML.
            Format::Pptx
        } else if ct.contains("message/rfc822") {
            Format::Eml
        } else if ct.contains("x-ipynb") {
            Format::Notebook
        } else if ct.contains("ms-powerpoint") {
            Format::Ppt
        } else if ct.contains("tab-separated-values") {
            Format::Tsv
        } else if ct.contains("text/csv") || ct.contains("application/csv") {
            Format::Csv
        } else if ct.contains("text/plain") {
            Format::PlainText
        } else if ct.contains("text/markdown") || ct.contains("text/x-markdown") {
            Format::Markdown
        } else {
            Format::Unknown
        }
    }

    /// Detect format from a file extension (without the dot).
    pub fn from_extension(ext: &str) -> Self {
        match ext.to_lowercase().as_str() {
            "html" | "htm" | "xhtml" => Format::Html,
            "pdf" => Format::Pdf,
            "docx" | "docm" | "dotx" | "dotm" => Format::Docx,
            "doc" | "dot" => Format::Doc,
            "xlsx" | "xlsm" | "xltx" | "xltm" => Format::Xlsx,
            "xlsb" => Format::Xlsb,
            "xls" | "xlt" => Format::Xls,
            "ods" => Format::Ods,
            "odt" | "ott" => Format::Odt,
            "odp" | "otp" => Format::Odp,
            "dclg" => Format::Doclang,
            "rtf" => Format::Rtf,
            "epub" => Format::Epub,
            "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => Format::Pptx,
            "ppt" | "pps" | "pot" => Format::Ppt,
            "csv" => Format::Csv,
            "tsv" | "tab" => Format::Tsv,
            "ipynb" => Format::Notebook,
            "eml" => Format::Eml,
            "txt" | "text" => Format::PlainText,
            "md" | "markdown" | "mdown" | "mkd" | "mkdn" => Format::Markdown,
            _ => Format::Unknown,
        }
    }

    /// Detect format from a file name or URL path (query/fragment ignored).
    pub fn from_file_name(name: &str) -> Self {
        let path = name.split(['?', '#']).next().unwrap_or("");
        let base = path.rsplit(['/', '\\']).next().unwrap_or("");
        // `.dclg.xml` is DocLang's documented alternative extension.
        if base.len() > 9 && base.to_ascii_lowercase().ends_with(".dclg.xml") {
            return Format::Doclang;
        }
        match base.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => Self::from_extension(ext),
            _ => Format::Unknown,
        }
    }

    /// Detect format from magic bytes / container contents.
    pub fn sniff(bytes: &[u8]) -> Self {
        if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
            return sniff_zip(bytes);
        }
        if bytes.starts_with(OLE2_MAGIC) {
            return sniff_ole2(bytes);
        }
        // PDF header may be preceded by junk within the first 1 KiB.
        if contains(&bytes[..bytes.len().min(1024)], b"%PDF-") {
            return Format::Pdf;
        }
        if looks_like_html(bytes) {
            return Format::Html;
        }
        if looks_like_doclang(bytes) {
            return Format::Doclang;
        }
        if looks_like_rtf(bytes) {
            return Format::Rtf;
        }
        Format::Unknown
    }

    /// Detect format: content type, then file extension, then magic bytes.
    pub fn detect(bytes: &[u8], hint: DocumentHint<'_>) -> Self {
        if let Some(ct) = hint.content_type {
            let f = Self::from_content_type(ct);
            if f != Format::Unknown {
                return f;
            }
        }
        if let Some(name) = hint.file_name {
            let f = Self::from_file_name(name);
            if f != Format::Unknown {
                return f;
            }
        }
        Self::sniff(bytes)
    }
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn sniff_zip(bytes: &[u8]) -> Format {
    // ODF stores an uncompressed `mimetype` entry first; OOXML part names are
    // stored uncompressed in local and central directory headers.
    let head = &bytes[..bytes.len().min(256)];
    if contains(head, ODS_MIMETYPE) {
        Format::Ods
    } else if contains(head, ODT_MIMETYPE) {
        Format::Odt
    } else if contains(head, ODP_MIMETYPE) {
        Format::Odp
    } else if contains(head, EPUB_MIMETYPE) {
        Format::Epub
    } else if contains(bytes, b"word/document") {
        Format::Docx
    } else if contains(bytes, b"xl/workbook.bin") {
        Format::Xlsb
    } else if contains(bytes, b"xl/workbook.") {
        Format::Xlsx
    } else if contains(bytes, b"ppt/presentation.") {
        Format::Pptx
    } else if contains(bytes, ODS_MIMETYPE) {
        Format::Ods
    } else {
        Format::Unknown
    }
}

fn sniff_ole2(bytes: &[u8]) -> Format {
    let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    if contains(bytes, &utf16("WordDocument")) {
        Format::Doc
    } else if contains(bytes, &utf16("PowerPoint Document")) {
        Format::Ppt
    } else if contains(bytes, &utf16("Workbook")) || contains(bytes, &utf16("Book")) {
        Format::Xls
    } else {
        Format::Unknown
    }
}

/// `{\rtf` after optional BOM and whitespace.
pub(crate) fn looks_like_rtf(bytes: &[u8]) -> bool {
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let start = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    b[start..].starts_with(b"{\\rtf")
}

/// Root element `<doclang` after an optional BOM, XML declaration, comments
/// and whitespace, within the first 1 KiB.
fn looks_like_doclang(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    let mut head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    loop {
        let start = head
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(head.len());
        head = &head[start..];
        let end = if head.starts_with(b"<?") {
            head.windows(2).position(|w| w == b"?>").map(|i| i + 2)
        } else if head.starts_with(b"<!--") {
            head.windows(3).position(|w| w == b"-->").map(|i| i + 3)
        } else {
            break;
        };
        match end {
            Some(end) => head = &head[end..],
            None => return false,
        }
    }
    head.starts_with(b"<doclang")
        && head
            .get(8)
            .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
}

fn looks_like_html(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(512)];
    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = head
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(head.len());
    let head = head[start..].to_ascii_lowercase();
    [&b"<!doctype html"[..], b"<html", b"<head", b"<body"]
        .iter()
        .any(|p| head.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_name_matches_as_str() {
        for f in [
            Format::Html,
            Format::Pdf,
            Format::Docx,
            Format::Doc,
            Format::Xlsx,
            Format::Xls,
            Format::Ods,
            Format::Pptx,
            Format::Csv,
            Format::Tsv,
            Format::Notebook,
            Format::Eml,
            Format::Odt,
            Format::Odp,
            Format::Doclang,
            Format::Rtf,
            Format::Epub,
            Format::PlainText,
            Format::Markdown,
            Format::Unknown,
        ] {
            let json = serde_json::to_string(&f).unwrap();
            assert_eq!(json, format!("\"{}\"", f.as_str()));
            assert_eq!(serde_json::from_str::<Format>(&json).unwrap(), f);
        }
    }

    #[test]
    fn test_content_type_detection() {
        assert_eq!(
            Format::from_content_type("text/html; charset=utf-8"),
            Format::Html
        );
        assert_eq!(Format::from_content_type("application/pdf"), Format::Pdf);
        assert_eq!(Format::from_content_type("text/plain"), Format::PlainText);
        assert_eq!(
            Format::from_content_type("application/vnd.ms-excel.sheet.binary.macroEnabled.12"),
            Format::Xlsb
        );
        assert_eq!(
            Format::from_content_type("application/vnd.ms-excel.sheet.macroEnabled.12"),
            Format::Xlsx
        );
        assert_eq!(
            Format::from_content_type("application/vnd.ms-excel"),
            Format::Xls
        );
        assert_eq!(
            Format::from_content_type(
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            ),
            Format::Pptx
        );
        assert_eq!(
            Format::from_content_type("application/vnd.ms-powerpoint.presentation.macroEnabled.12"),
            Format::Pptx
        );
        assert_eq!(
            Format::from_content_type("application/vnd.ms-powerpoint"),
            Format::Ppt
        );
    }

    #[test]
    fn test_extension_detection() {
        assert_eq!(Format::from_extension("html"), Format::Html);
        assert_eq!(Format::from_extension("PDF"), Format::Pdf);
        assert_eq!(Format::from_extension("docx"), Format::Docx);
        assert_eq!(Format::from_extension("XLSB"), Format::Xlsb);
    }

    #[test]
    fn test_file_name_detection() {
        assert_eq!(Format::from_file_name("a/b/c.xlsx"), Format::Xlsx);
        assert_eq!(Format::from_file_name("https://x/y.ods?z=1"), Format::Ods);
        assert_eq!(Format::from_file_name(".docx"), Format::Unknown);
        assert_eq!(Format::from_file_name("noext"), Format::Unknown);
        assert_eq!(Format::from_file_name("dir.d/file"), Format::Unknown);
    }
}
