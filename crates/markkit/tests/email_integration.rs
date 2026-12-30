//! Email (.eml) → Markdown integration and security tests.
#![cfg(feature = "email")]

use markkit::format::Format;
use markkit::{DocumentHint, Error, Markkit};

fn extract(raw: &str) -> markkit::Extraction {
    Markkit::builder()
        .build()
        .extract_document_sync(raw.as_bytes(), DocumentHint::file_name("mail.eml"))
        .unwrap()
}

const MULTIPART: &str = "From: \"Ada Lovelace\" <ada@example.com>\r\n\
To: bob@example.com, =?UTF-8?Q?Ren=C3=A9?= <rene@example.com>\r\n\
Cc: Team: carol@example.com;\r\n\
Date: Sat, 20 Nov 2021 14:22:01 -0800\r\n\
Subject: =?utf-8?q?Quarterly_report_=E2=98=95?=\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: multipart/alternative; boundary=\"alt\"\r\n\
\r\n\
--alt\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Hi Bob,\r\n\
\r\n\
Numbers are up =E2=80=94 see attached.\r\n\
--alt\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>HTML <b>version</b></p>\r\n\
--alt--\r\n\
--outer\r\n\
Content-Type: application/pdf; name=\"report.pdf\"\r\n\
Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--outer--\r\n";

#[test]
fn multipart_prefers_plain_text_and_lists_attachments() {
    let e = extract(MULTIPART);
    assert_eq!(e.format, Format::Eml);
    assert_eq!(e.title.as_deref(), Some("Quarterly report ☕"));
    assert_eq!(e.stats.attachments, Some(1));
    assert_eq!(
        e.markdown,
        "# Quarterly report ☕\n\n\
**From:** Ada Lovelace \\<ada@example.com>  \n\
**To:** bob@example.com, René \\<rene@example.com>  \n\
**Cc:** carol@example.com  \n\
**Date:** 2021-11-20T14:22:01-08:00\n\n\
Hi Bob,\n\n\
Numbers are up — see attached.\n\n\
## Attachments\n\n\
- report.pdf (application/pdf, 9 B)\n"
    );
    assert!(!e.markdown.contains("HTML"));
}

#[cfg(feature = "html")]
#[test]
fn html_only_body_goes_through_html_parser() {
    let raw = "From: a@example.com\r\nSubject: News\r\nContent-Type: text/html\r\n\r\n\
<html><body><h2>Hello</h2><p>See <a href=\"https://e.com\">this</a>.</p>\
<script>steal()</script><img src=x onerror=alert(1)></body></html>\r\n";
    let e = extract(raw);
    assert!(e.markdown.contains("## Hello"), "{}", e.markdown);
    assert!(
        e.markdown.contains("[this](https://e.com)"),
        "{}",
        e.markdown
    );
    for bad in ["<script", "steal()", "onerror", "<img"] {
        assert!(!e.markdown.contains(bad), "{bad}: {}", e.markdown);
    }
}

#[test]
fn simple_message_without_subject() {
    let e = extract("From: x@y.z\n\nJust a body.\n");
    assert_eq!(e.title, None);
    assert_eq!(e.markdown, "**From:** x@y.z\n\nJust a body.\n");
    assert_eq!(e.stats.attachments, Some(0));
}

#[test]
fn nested_message_listed_not_parsed() {
    let raw = "Subject: Fwd\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nSee below.\r\n\
--b\r\nContent-Type: message/rfc822\r\n\r\n\
Subject: Original\r\nContent-Type: text/plain\r\n\r\nInner body.\r\n\
--b--\r\n";
    let e = extract(raw);
    assert!(
        e.markdown.contains("- Original (message) (message/rfc822,"),
        "{}",
        e.markdown
    );
    assert!(!e.markdown.contains("Inner body"), "{}", e.markdown);
}

#[test]
fn detection() {
    assert_eq!(Format::from_extension("EML"), Format::Eml);
    assert_eq!(Format::from_content_type("message/rfc822"), Format::Eml);
}

// ─── Security (threat model T7) ─────────────────────────────────────

#[test]
fn security_empty_or_garbage_never_panics() {
    let m = Markkit::builder().build();
    for bytes in [
        &b""[..],
        b"\0\0\0",
        b"\xff\xfe",
        b"::::\r\n\r\n",
        b"Subject: x",
    ] {
        match m.extract_document_sync(bytes, DocumentHint::file_name("a.eml")) {
            Ok(_) | Err(Error::EmailExtract(_)) => {}
            Err(e) => panic!("{bytes:?}: {e:?}"),
        }
    }
}

#[test]
fn security_header_injection_folded() {
    // Encoded words can smuggle newlines and control characters into headers.
    let raw = "Subject: =?utf-8?q?Hi=0A#_Fake_heading=1B[2J?=\r\nFrom: =?utf-8?q?Eve=0D=0A**To:**_x?= <eve@e.com>\r\n\r\nbody\r\n";
    let e = extract(raw);
    let first = e.markdown.lines().next().unwrap();
    assert_eq!(first, "# Hi # Fake heading\\[2J");
    assert!(
        !e.markdown.lines().any(|l| l.starts_with("**To:**")),
        "{}",
        e.markdown
    );
    assert!(
        !e.markdown
            .chars()
            .any(|c| c.is_ascii_control() && c != '\n'),
        "{:?}",
        e.markdown
    );
}

#[test]
fn security_deep_multipart_nesting() {
    let depth = 5_000;
    let mut raw = String::from("Subject: deep\r\n");
    for i in 0..depth {
        raw.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=b{i}\r\n\r\n--b{i}\r\n"
        ));
    }
    raw.push_str("Content-Type: text/plain\r\n\r\nleaf\r\n");
    let e = Markkit::builder()
        .build()
        .extract_document_sync(raw.as_bytes(), DocumentHint::file_name("a.eml"));
    assert!(matches!(e, Ok(_) | Err(Error::EmailExtract(_))));
}

#[test]
fn security_many_attachments_bounded_by_input() {
    let mut raw =
        String::from("Subject: many\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n");
    for i in 0..20_000 {
        raw.push_str(&format!(
            "--b\r\nContent-Type: application/octet-stream; name=f{i}\r\nContent-Disposition: attachment\r\n\r\nx\r\n"
        ));
    }
    raw.push_str("--b--\r\n");
    let e = extract(&raw);
    // Output stays proportional to input (one short line per attachment).
    assert!(e.markdown.len() < raw.len());
}

#[test]
fn security_input_size_limit() {
    let m = Markkit::builder().max_input_size(8).build();
    let err = m
        .extract_document_sync(MULTIPART.as_bytes(), DocumentHint::file_name("a.eml"))
        .unwrap_err();
    assert!(matches!(err, Error::ResourceLimit(_)));
}

#[test]
fn security_limits_apply() {
    let r = Markkit::builder()
        .timeout(std::time::Duration::ZERO)
        .build()
        .extract_document_sync(MULTIPART.as_bytes(), DocumentHint::file_name("a.eml"));
    assert!(
        matches!(&r, Err(e) if e.limit_kind() == Some(markkit::LimitKind::Timeout)),
        "{r:?}"
    );
    let body = "<p>a</p>".repeat(500);
    let raw = format!("Subject: x\r\nContent-Type: text/html\r\n\r\n{body}");
    let r = Markkit::builder()
        .max_nodes(100)
        .build()
        .extract_document_sync(raw.as_bytes(), DocumentHint::file_name("a.eml"));
    assert!(
        matches!(&r, Err(e) if e.limit_kind() == Some(markkit::LimitKind::MaxNodes)),
        "{r:?}"
    );
    let raw = format!("Subject: x\r\n\r\n{}", "line\n\n".repeat(5000));
    let r = Markkit::builder()
        .max_output_size(1000)
        .build()
        .extract_document_sync(raw.as_bytes(), DocumentHint::file_name("a.eml"));
    assert!(
        matches!(&r, Err(e) if e.limit_kind() == Some(markkit::LimitKind::MaxOutputSize)),
        "{r:?}"
    );
}

#[test]
fn security_transfer_decode_problem_is_reported() {
    let e = extract(
        "Subject: x\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8=%%%\r\n",
    );
    assert!(
        e.warnings
            .iter()
            .any(|w| w.code == markkit::WarningCode::EncodingProblem),
        "{:?}",
        e.warnings
    );
}

#[test]
fn security_short_and_vector_boundary_invalid_utf8() {
    let m = Markkit::builder().build();
    for size in 0..=130 {
        let mut raw =
            b"From: a@example.com\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n".to_vec();
        raw.extend(std::iter::repeat_n(b'x', size));
        raw.extend_from_slice(b"\xff\r\n--\0\x1b");
        let e = m
            .extract_document_sync(&raw, DocumentHint::file_name("boundary.eml"))
            .unwrap();
        assert!(
            !e.markdown
                .chars()
                .any(|c| c.is_ascii_control() && !matches!(c, '\n' | '\t')),
            "size={size}"
        );
        assert!(e.markdown.contains(&"x".repeat(size)));
    }
}

#[test]
fn legacy_encodings_in_headers_and_bodies() {
    // Raw 8-bit bytes inside an encoded word, UTF-7 (old Outlook) and a
    // multi-byte charset outside the single-byte set.
    let mut raw = b"Subject: =?iso-8859-1?Q?Fr".to_vec();
    raw.extend_from_slice(b"\xF6sche?=\r\nTo: =?utf-7?Q?J+APw-rgen?= <j@x.de>\r\n");
    raw.extend_from_slice(b"Content-Type: text/plain; charset=shift_jis\r\n\r\n\x83n\r\n");
    let e = Markkit::builder()
        .build()
        .extract_document_sync(&raw, DocumentHint::file_name("a.eml"))
        .unwrap();
    assert_eq!(e.title.as_deref(), Some("Frösche"));
    assert!(e.markdown.contains("Jürgen \\<j@x.de>"), "{}", e.markdown);
    assert!(e.markdown.contains('ハ'), "{}", e.markdown);
}

#[test]
fn digest_parts_default_to_messages() {
    let raw = "Subject: d\r\nContent-Type: multipart/digest; boundary=d\r\n\r\n\
--d\r\n\r\nSubject: first\r\n\r\nbody one\r\n--d--\r\n";
    let e = extract(raw);
    assert!(
        e.markdown.contains("- first (message) (message/rfc822,"),
        "{}",
        e.markdown
    );
    assert!(!e.markdown.contains("body one"), "{}", e.markdown);
}

#[test]
fn security_malformed_boundaries_keep_content() {
    // No delimiter at all: the body is shown, not silently dropped.
    let e = extract("Subject: x\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\nonly text\r\n");
    assert!(e.markdown.contains("only text"), "{}", e.markdown);
    // Close delimiter glued to the end of a line.
    let e = extract(
        "Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nend here--b--\r\n",
    );
    assert_eq!(e.markdown.trim(), "end here");
}

#[test]
fn security_header_line_noise_is_skipped() {
    let e = extract("Garbage line\r\n Subject: x\r\nFrom \t: last@x.com\r\n\r\nbody\r\n");
    assert!(e.markdown.starts_with("# x\n"), "{}", e.markdown);
    assert!(e.markdown.contains("last@x.com"), "{}", e.markdown);
}

#[test]
fn security_nested_message_only_headers_read() {
    // A base64-wrapped nested message: its subject is listed, its (huge)
    // body is never parsed or rendered.
    let inner = "Subject: inner\r\n\r\n".to_string() + &"<p>x</p>".repeat(10_000);
    let b64 = base64_encode(inner.as_bytes());
    let raw = format!(
        "Subject: outer\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\
Content-Type: message/rfc822\r\nContent-Transfer-Encoding: base64\r\n\r\n{b64}\r\n--b--\r\n"
    );
    let e = Markkit::builder()
        .max_nodes(50)
        .build()
        .extract_document_sync(raw.as_bytes(), DocumentHint::file_name("a.eml"))
        .unwrap();
    assert!(
        e.markdown.contains("- inner (message) (message/rfc822,"),
        "{}",
        e.markdown
    );
}

fn base64_encode(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(A[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}
