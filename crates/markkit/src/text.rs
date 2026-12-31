//! Plain text input, plus the text decoding shared with Markdown input.
//!
//! Decisions:
//! - Always compiled (no dependencies, no feature gate); selected only by a
//!   content type (`text/plain`) or extension (`.txt`). Bytes are never
//!   sniffed as text, so unknown binaries stay `UnsupportedFormat` instead
//!   of rendering as mojibake.
//! - Decoding: UTF-8 (BOM stripped), UTF-16 LE/BE when a BOM is present;
//!   anything else is decoded lossily with an `invalid_utf8` warning.
//! - C0 control characters other than tab/newline, and DEL, are dropped so
//!   terminal escapes and NULs never reach the output; CRLF/CR become LF.
//! - Plain text goes through the IR: blank lines separate paragraphs, single
//!   newlines become hard breaks, text stays `Node::Text` so renderer-level
//!   escaping applies uniformly.

use crate::ir::{Document, Node};
use crate::limits::Budget;

/// Decoded text plus non-fatal warnings.
pub(crate) struct Decoded {
    pub text: String,
    pub warnings: Vec<crate::extract::Warning>,
}

/// Decode bytes to normalized text (see module docs).
pub(crate) fn decode(bytes: &[u8]) -> Decoded {
    let mut warnings = Vec::new();
    let raw = if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        utf8(rest, &mut warnings)
    } else if let Some(rest) = bytes.strip_prefix(b"\xFF\xFE") {
        utf16(rest, u16::from_le_bytes, &mut warnings)
    } else if let Some(rest) = bytes.strip_prefix(b"\xFE\xFF") {
        utf16(rest, u16::from_be_bytes, &mut warnings)
    } else {
        utf8(bytes, &mut warnings)
    };
    Decoded {
        text: if needs_normalize(&raw) {
            normalize(&raw)
        } else {
            raw
        },
        warnings,
    }
}

fn utf8(bytes: &[u8], warnings: &mut Vec<crate::extract::Warning>) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            warnings.push(crate::extract::Warning::new(
                crate::extract::WarningCode::InvalidUtf8,
                "invalid UTF-8 sequences replaced with U+FFFD",
            ));
            String::from_utf8_lossy(bytes).into_owned()
        }
    }
}

fn utf16(
    bytes: &[u8],
    read: fn([u8; 2]) -> u16,
    warnings: &mut Vec<crate::extract::Warning>,
) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|c| read(*c));
    let mut lossy = !bytes.len().is_multiple_of(2);
    let s: String = char::decode_utf16(units)
        .map(|r| {
            r.unwrap_or_else(|_| {
                lossy = true;
                char::REPLACEMENT_CHARACTER
            })
        })
        .collect();
    if lossy {
        warnings.push(crate::extract::Warning::new(
            crate::extract::WarningCode::InvalidUtf8,
            "invalid UTF-16 sequences replaced with U+FFFD",
        ));
    }
    s
}

/// Whether [`normalize`] would change `s` (CR or an ASCII control other than
/// tab and LF); a byte scan, so clean input is not copied twice.
fn needs_normalize(s: &str) -> bool {
    s.bytes()
        .any(|b| (b < 0x20 && b != b'\t' && b != b'\n') || b == 0x7F)
}

/// CRLF/CR → LF; drop C0 controls (except `\t`, `\n`) and DEL.
fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\t' | '\n' => out.push(c),
            c if c.is_ascii_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Plain text → IR. Returns the document and the paragraph count.
/// Every line ticks the call's deadline and counts against `max_nodes`.
pub(crate) fn plain_to_ir(text: &str, budget: &Budget) -> crate::Result<(Document, usize)> {
    let mut nodes = Vec::new();
    let mut para: Vec<Node> = Vec::new();
    let flush = |para: &mut Vec<Node>, nodes: &mut Vec<Node>| {
        if !para.is_empty() {
            nodes.push(Node::paragraph(std::mem::take(para)));
        }
    };
    for line in text.split('\n') {
        if budget.expired() {
            return Err(budget.timeout_error());
        }
        budget.add_nodes(1)?;
        let line = line.trim_end();
        if line.is_empty() {
            flush(&mut para, &mut nodes);
            continue;
        }
        if !para.is_empty() {
            para.push(Node::LineBreak);
        }
        para.push(Node::Text(line.to_string()));
    }
    flush(&mut para, &mut nodes);
    let count = nodes.len();
    Ok((Document::new(nodes), count))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ir(text: &str) -> (Document, usize) {
        plain_to_ir(text, &Budget::new(&crate::Limits::default())).unwrap()
    }

    #[test]
    fn max_nodes_is_enforced() {
        let budget = Budget::new(&crate::Limits::default().max_nodes(5));
        let err = plain_to_ir(&"a\n".repeat(10), &budget).unwrap_err();
        assert!(matches!(err, crate::Error::ResourceLimit(_)), "{err}");
    }

    #[test]
    fn decode_strips_bom_and_controls() {
        let d = decode(b"\xEF\xBB\xBFa\r\nb\rc\x00\x1b[31m\x7f\td");
        assert_eq!(d.text, "a\nb\nc[31m\td");
        assert!(d.warnings.is_empty());
    }

    #[test]
    fn decode_utf16() {
        let mut le = b"\xFF\xFE".to_vec();
        le.extend("hé".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode(&le).text, "hé");
        let mut be = b"\xFE\xFF".to_vec();
        be.extend("hé".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(decode(&be).text, "hé");
        // Odd length and lone surrogate are lossy, never panic.
        let d = decode(b"\xFF\xFE\x00\xD8a");
        assert!(d.text.contains('\u{FFFD}'));
        assert_eq!(d.warnings.len(), 1);
    }

    #[test]
    fn decode_invalid_utf8_warns() {
        let d = decode(b"ok \xFF\xFE!");
        assert_eq!(d.text, "ok \u{FFFD}\u{FFFD}!");
        assert_eq!(d.warnings[0].code, crate::extract::WarningCode::InvalidUtf8);
    }

    #[test]
    fn plain_paragraphs_and_breaks() {
        let (doc, n) = ir("a\nb  \n\n\n c\n");
        assert_eq!(n, 2);
        assert_eq!(
            doc.nodes[0],
            Node::paragraph(vec![
                Node::Text("a".into()),
                Node::LineBreak,
                Node::Text("b".into())
            ])
        );
        assert_eq!(ir("\n \n").1, 0);
    }

    #[test]
    fn needs_normalize_agrees_with_normalize() {
        for s in [
            "",
            "plain",
            "tab\tand\nlf",
            "crlf\r\n",
            "cr\r",
            "nul\0",
            "del\x7f",
            "esc\x1b[0m",
            "unicode é — \u{85}",
            "\u{2028}",
        ] {
            assert_eq!(needs_normalize(s), normalize(s) != s, "{s:?}");
        }
    }
}
