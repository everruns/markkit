//! Email (`.eml`, RFC 5322 / MIME) input via the in-crate reader in `mime.rs`.
//!
//! Decisions:
//! - Behind the `email` feature (charsets via `encoding_rs`, QP/base64,
//!   RFC 2047 words, RFC 2231 parameters). Selected by `message/rfc822` or
//!   `.eml`, never sniffed.
//! - Output: `# Subject`, a header paragraph (From, To, Cc, Date as RFC 3339),
//!   then the body, then an `## Attachments` list (name, type, size). The body
//!   follows RFC 8621 `textBody`: text/plain when present, otherwise the HTML
//!   alternative. Plain parts go through the plain-text path; HTML parts
//!   through the HTML parser (`html` feature) or a tag-stripping fallback.
//! - Attachments, including nested `message/rfc822`, are listed, never parsed,
//!   so extraction cost does not compound with nesting.
//! - Header values are text: control characters dropped and newlines folded.
//! - Shares the call's `Budget`: the deadline is polled per MIME part and per
//!   attachment; parts count as nodes; body parts use the same budget.

mod mime;

use crate::config::MarkkitBuilder;
use crate::error::Error;
use crate::extract::{Warning, WarningCode};
use crate::ir::{Document, ListItem, Node};
use crate::limits::Budget;

/// Parsed email.
pub(crate) struct EmailOutput {
    pub doc: Document,
    pub title: Option<String>,
    pub warnings: Vec<Warning>,
    pub attachments: usize,
}

/// Parse raw message bytes into the IR.
pub(crate) fn parse(
    bytes: &[u8],
    config: &MarkkitBuilder,
    budget: &Budget,
) -> Result<EmailOutput, Error> {
    let root = mime::parse(bytes, budget)?;
    budget.check_time()?;
    let mut nodes = Vec::new();
    let mut warnings = Vec::new();

    let title = root
        .header_text("subject")
        .map(|s| header_text(&s))
        .filter(|s| !s.is_empty());
    if let Some(subject) = &title {
        nodes.push(Node::heading(1, vec![Node::Text(subject.clone())]));
    }

    let list = |name: &str| root.header(name).map(|v| addresses(&mime::unfold_bytes(v)));
    let mut header = Vec::new();
    for (label, value) in [
        ("From", list("from")),
        ("To", list("to")),
        ("Cc", list("cc")),
        (
            "Date",
            root.header("date")
                .and_then(|v| mime::rfc3339(&mime::unfold(v))),
        ),
    ] {
        let Some(value) = value.filter(|v| !v.is_empty()) else {
            continue;
        };
        if !header.is_empty() {
            header.push(Node::LineBreak);
        }
        header.push(Node::Bold {
            children: vec![Node::Text(format!("{label}:"))],
        });
        header.push(Node::Text(format!(" {value}")));
    }
    if !header.is_empty() {
        nodes.push(Node::paragraph(header));
    }

    let (text_body, attachment_parts) = mime::body_structure(&root);
    for part in text_body {
        if budget.expired() {
            return Err(budget.timeout_error());
        }
        let is_plain = part.ctype.is("text", "plain");
        if !is_plain && !part.ctype.is("text", "html") {
            continue;
        }
        let (text, problem) = part.text();
        if problem {
            warnings.push(Warning::new(
                WarningCode::EncodingProblem,
                "a body part could not be fully decoded",
            ));
        }
        if is_plain {
            let decoded = crate::text::decode(text.as_bytes());
            nodes.extend(crate::text::plain_to_ir(&decoded.text, budget)?.0.nodes);
        } else {
            nodes.extend(html_nodes(&text, config, budget)?);
        }
    }

    let mut items = Vec::new();
    for part in attachment_parts {
        if budget.expired() {
            return Err(budget.timeout_error());
        }
        let nested_subject = part.ctype.is("message", "rfc822").then(|| {
            let body = part.decoded().0;
            mime::nested_headers(&body)
                .into_iter()
                .rev()
                .find(|(n, _)| n == "subject")
                .map(|(_, v)| header_text(&mime::decode_words(&mime::unfold_bytes(v))))
        });
        let name = nested_subject
            .flatten()
            .filter(|s| !s.is_empty())
            .map(|s| format!("{s} (message)"))
            .or_else(|| part.file_name().map(|n| header_text(&n)))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "unnamed".to_string());
        let ctype = Some(header_text(&part.ctype.full()))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "application/octet-stream".into());
        items.push(ListItem::new(vec![Node::Text(format!(
            "{name} ({ctype}, {})",
            human_size(part.decoded_len())
        ))]));
    }
    let attachments = items.len();
    if !items.is_empty() {
        nodes.push(Node::heading(2, vec![Node::Text("Attachments".into())]));
        nodes.push(Node::List {
            ordered: false,
            start: None,
            items,
            source: None,
        });
    }

    Ok(EmailOutput {
        doc: Document::new(nodes),
        title,
        warnings,
        attachments,
    })
}

#[cfg(feature = "html")]
fn html_nodes(html: &str, config: &MarkkitBuilder, budget: &Budget) -> Result<Vec<Node>, Error> {
    Ok(crate::html::HtmlParser::with_budget(config, budget)
        .parse(html)?
        .nodes)
}

#[cfg(not(feature = "html"))]
fn html_nodes(html: &str, _config: &MarkkitBuilder, budget: &Budget) -> Result<Vec<Node>, Error> {
    let text = mime::html_to_text(html);
    Ok(
        crate::text::plain_to_ir(&crate::text::decode(text.as_bytes()).text, budget)?
            .0
            .nodes,
    )
}

/// Header text: controls dropped, line breaks folded, trimmed.
fn header_text(s: &str) -> String {
    let t = crate::text::decode(s.as_bytes()).text;
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn addresses(raw: &[u8]) -> String {
    mime::addresses(raw)
        .into_iter()
        .map(|m| {
            let name = Some(header_text(&m.name)).filter(|n| !n.is_empty());
            let address = Some(header_text(&m.address)).filter(|a| !a.is_empty());
            match (name, address) {
                (Some(n), Some(a)) if n != a => format!("{n} <{a}>"),
                (_, Some(a)) => a,
                (Some(n), None) => n,
                (None, None) => String::new(),
            }
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn human_size(bytes: usize) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn header_folding() {
        assert_eq!(header_text(" a\r\n\tb\u{7} c "), "a b c");
    }
}
