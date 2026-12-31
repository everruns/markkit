//! Minimal, bounded RFC 5322 / MIME reader for `.eml` extraction.
//!
//! Decisions:
//! - Own reader (replaced `mail-parser`, ~26k lines with 113 `unsafe` blocks
//!   and no way to poll the deadline). Markkit needs a part tree, the RFC 8621
//!   body/attachment split, a few decoded headers and decoded text bodies;
//!   nothing else is implemented.
//! - Part bodies are borrowed slices of the input; only text bodies are
//!   decoded. Attachment sizes are computed without decoding them.
//! - Multipart nesting stops at [`MAX_DEPTH`]; deeper containers become opaque
//!   leaves (listed as attachments). Parts count against `max_nodes`, and the
//!   deadline is polled per part, so the cost is linear in the input times the
//!   (capped) depth.
//! - Nested `message/rfc822` parts are never parsed beyond their headers.
//! - Lenient like mail clients: LF or CRLF, missing closing boundaries, unknown
//!   charsets (UTF-8, lossy), stray bytes in headers. Transfer-decoding
//!   problems (invalid base64) are reported, never fatal.
//! - Charsets go through `encoding_rs` (WHATWG labels: UTF-*, ISO-8859-*,
//!   windows-*, KOI8, CJK multi-byte).

use crate::error::Error;
use crate::limits::Budget;

/// Containers nested deeper than this are not descended into.
pub(crate) const MAX_DEPTH: usize = 50;

/// One MIME part. `body` is the raw (still transfer-encoded) content.
pub(crate) struct Part<'a> {
    pub headers: Vec<(String, &'a [u8])>,
    pub ctype: ContentType,
    pub body: &'a [u8],
    pub children: Vec<Part<'a>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContentType {
    /// Lowercased `type`.
    pub main: String,
    /// Lowercased `subtype` (empty when missing).
    pub sub: String,
    /// Lowercased names, decoded values (RFC 2231 joined).
    pub params: Vec<(String, String)>,
}

impl ContentType {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn is(&self, main: &str, sub: &str) -> bool {
        self.main == main && self.sub == sub
    }

    pub fn full(&self) -> String {
        if self.sub.is_empty() {
            self.main.clone()
        } else {
            format!("{}/{}", self.main, self.sub)
        }
    }
}

impl<'a> Part<'a> {
    /// Raw value of the last header with this (lowercase) name (later
    /// duplicates win, matching common mail clients).
    pub fn header(&self, name: &str) -> Option<&'a [u8]> {
        self.headers
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| *v)
    }

    /// Header as text: unfolded, RFC 2047 words decoded.
    pub fn header_text(&self, name: &str) -> Option<String> {
        self.header(name).map(|v| decode_words(&unfold_bytes(v)))
    }

    fn disposition(&self) -> Option<ContentType> {
        self.header("content-disposition").map(|v| {
            // Parsed like Content-Type; the disposition lands in `main`.
            parse_content_type(&unfold(v), "")
        })
    }

    pub fn is_attachment_disposition(&self) -> bool {
        self.disposition().is_some_and(|d| d.main == "attachment")
    }

    /// File name: Content-Disposition `filename`, else Content-Type `name`.
    pub fn file_name(&self) -> Option<String> {
        self.disposition()
            .and_then(|d| d.param("filename").map(str::to_string))
            .or_else(|| self.ctype.param("name").map(str::to_string))
            .map(|n| decode_words(n.as_bytes()))
            .filter(|n| !n.trim().is_empty())
    }

    fn encoding(&self) -> String {
        self.header("content-transfer-encoding")
            .map(|v| unfold(v).trim().to_ascii_lowercase())
            .unwrap_or_default()
    }

    /// Transfer-decoded bytes and whether decoding hit a problem.
    pub fn decoded(&self) -> (Vec<u8>, bool) {
        match self.encoding().as_str() {
            "base64" => base64(self.body),
            "quoted-printable" => (quoted_printable(self.body), false),
            _ => (self.body.to_vec(), false),
        }
    }

    /// Decoded size without materializing the content.
    pub fn decoded_len(&self) -> usize {
        match self.encoding().as_str() {
            "base64" => {
                let n = self
                    .body
                    .iter()
                    .take_while(|&&b| b != b'=')
                    .filter(|&&b| b64_value(b).is_some())
                    .count();
                n / 4 * 3 + [0, 0, 1, 2][n % 4]
            }
            "quoted-printable" => quoted_printable(self.body).len(),
            _ => self.body.len(),
        }
    }

    /// Text body decoded to UTF-8 via the part's charset.
    pub fn text(&self) -> (String, bool) {
        let (bytes, problem) = self.decoded();
        (decode_charset(&bytes, self.ctype.param("charset")), problem)
    }
}

/// Parse a message into its part tree.
pub(crate) fn parse<'a>(bytes: &'a [u8], budget: &Budget) -> Result<Part<'a>, Error> {
    if bytes.iter().all(|b| b.is_ascii_whitespace() || *b == 0) {
        return Err(Error::EmailExtract("not an RFC 5322 message".into()));
    }
    let (headers, body) = split_headers(bytes);
    let mut count = 0usize;
    let root = build(headers, body, 0, budget, &mut count, &default_type())?;
    budget.add_nodes(count)?;
    Ok(root)
}

/// Headers of a nested `message/rfc822` body, without descending further.
pub(crate) fn nested_headers(body: &[u8]) -> Vec<(String, &[u8])> {
    split_headers(body).0
}

fn default_type() -> ContentType {
    ContentType {
        main: "text".into(),
        sub: "plain".into(),
        params: Vec::new(),
    }
}

fn build<'a>(
    headers: Vec<(String, &'a [u8])>,
    body: &'a [u8],
    depth: usize,
    budget: &Budget,
    count: &mut usize,
    default: &ContentType,
) -> Result<Part<'a>, Error> {
    if budget.expired() {
        return Err(budget.timeout_error());
    }
    *count += 1;
    let ctype = headers
        .iter()
        .rev()
        .find(|(n, _)| n == "content-type")
        .map(|(_, v)| parse_content_type(&unfold(v), ""))
        .filter(|c| !c.main.is_empty())
        .unwrap_or_else(|| default.clone());
    let mut part = Part {
        headers,
        ctype,
        body,
        children: Vec::new(),
    };
    if part.ctype.main == "multipart" && part.ctype.sub.is_empty() {
        part.ctype = default_type();
    }
    if part.ctype.main != "multipart" || depth >= MAX_DEPTH {
        return Ok(part);
    }
    let Some(boundary) = part.ctype.param("boundary").map(str::to_string) else {
        return Ok(part);
    };
    if boundary.is_empty() {
        return Ok(part);
    }
    // Parts of multipart/digest default to message/rfc822 (RFC 2046 5.1.5).
    let child_default = if part.ctype.sub == "digest" {
        ContentType {
            main: "message".into(),
            sub: "rfc822".into(),
            params: Vec::new(),
        }
    } else {
        default_type()
    };
    for chunk in split_multipart(body, boundary.as_bytes()) {
        let (h, b) = split_headers(chunk);
        part.children
            .push(build(h, b, depth + 1, budget, count, &child_default)?);
    }
    if part.children.is_empty() {
        // No delimiter found: the body is shown as text, as mail clients do.
        part.ctype = default_type();
    }
    Ok(part)
}

/// Body slices between `--boundary` delimiter lines (preamble/epilogue dropped).
fn split_multipart<'a>(body: &'a [u8], boundary: &[u8]) -> Vec<&'a [u8]> {
    let mut parts = Vec::new();
    let mut start: Option<usize> = None;
    let mut line_start = 0usize;
    while line_start <= body.len() {
        let line_end = body[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(body.len(), |i| line_start + i);
        let line = &body[line_start..line_end];
        if let Some(rest) = line
            .strip_prefix(b"--")
            .and_then(|l| l.strip_prefix(boundary))
        {
            let closing = rest.starts_with(b"--");
            let tail = if closing { &rest[2..] } else { rest };
            if tail.iter().all(|b| b.is_ascii_whitespace()) {
                if let Some(s) = start {
                    // The line break before the delimiter belongs to it.
                    let mut end = line_start.saturating_sub(1).max(s);
                    if end > s && body.get(end - 1) == Some(&b'\r') {
                        end -= 1;
                    }
                    parts.push(&body[s..end]);
                }
                if closing {
                    return parts;
                }
                start = Some((line_end + 1).min(body.len()));
            }
        }
        if line_end >= body.len() {
            break;
        }
        line_start = line_end + 1;
    }
    if let Some(s) = start
        && s < body.len()
    {
        // No closing delimiter line: accept one glued to the end of a line.
        let mut close = Vec::with_capacity(boundary.len() + 4);
        close.extend_from_slice(b"--");
        close.extend_from_slice(boundary);
        close.extend_from_slice(b"--");
        let rest = &body[s..];
        let end = rest
            .windows(close.len())
            .position(|w| w == close.as_slice())
            .unwrap_or(rest.len());
        parts.push(&rest[..end]);
    }
    parts
}

/// Split the header block from the body. Header names are lowercased; values
/// are raw (folded) bytes. Lines without a colon are skipped.
fn split_headers(bytes: &[u8]) -> (Vec<(String, &[u8])>, &[u8]) {
    fn close<'b>(
        bytes: &'b [u8],
        cur: &mut Option<(String, usize)>,
        end: usize,
        headers: &mut Vec<(String, &'b [u8])>,
    ) {
        if let Some((name, start)) = cur.take() {
            headers.push((name, &bytes[start..end.max(start)]));
        }
    }
    let mut headers: Vec<(String, &[u8])> = Vec::new();
    let mut pos = 0usize;
    let mut current: Option<(String, usize)> = None;
    while pos < bytes.len() {
        let end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |i| pos + i);
        let mut line = &bytes[pos..end];
        if let Some(l) = line.strip_suffix(b"\r") {
            line = l;
        }
        let next = (end + 1).min(bytes.len());
        if line.is_empty() {
            close(bytes, &mut current, pos, &mut headers);
            return (headers, &bytes[next..]);
        }
        let continuation = matches!(line[0], b' ' | b'\t') && current.is_some();
        if !continuation {
            // Lenient like mail clients: a stray indented line starts a header,
            // and lines without a usable name are skipped.
            close(bytes, &mut current, pos, &mut headers);
            let lead = line
                .iter()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count();
            let (line, pos) = (&line[lead..], pos + lead);
            match line.iter().position(|&b| b == b':') {
                Some(colon)
                    if colon > 0
                        && line[..colon]
                            .iter()
                            .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t')) =>
                {
                    let name = String::from_utf8_lossy(&line[..colon])
                        .trim()
                        .to_ascii_lowercase();
                    if !name.is_empty() && !name.contains(' ') {
                        current = Some((name, pos + colon + 1));
                    }
                }
                _ => {}
            }
        }
        pos = next;
        if end >= bytes.len() {
            break;
        }
    }
    close(bytes, &mut current, bytes.len(), &mut headers);
    (headers, &bytes[bytes.len()..])
}

/// Header bytes as one logical line (folding removed, bytes kept).
pub(crate) fn unfold_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    for (i, line) in raw.split(|&b| b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if i > 0 && !line.is_empty() && !matches!(line[0], b' ' | b'\t') {
            out.push(b' ');
        }
        out.extend_from_slice(line);
    }
    let start = out
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(out.len());
    let end = out
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |e| e + 1);
    out[start..end.max(start)].to_vec()
}

/// Header bytes as one logical line (folding removed, UTF-8 lossy).
pub(crate) fn unfold(raw: &[u8]) -> String {
    String::from_utf8_lossy(&unfold_bytes(raw)).into_owned()
}

// ─── Charsets and transfer encodings ────────────────────────────────

pub(crate) fn decode_charset(bytes: &[u8], charset: Option<&str>) -> String {
    let label = charset.map(str::trim).unwrap_or("");
    if label.eq_ignore_ascii_case("utf-7") {
        return utf7(bytes);
    }
    let enc = match label.to_ascii_lowercase().as_str() {
        "" | "us-ascii" | "ascii" | "utf8" | "unicode-1-1-utf-8" => encoding_rs::UTF_8,
        l => encoding_rs::Encoding::for_label(l.as_bytes()).unwrap_or(encoding_rs::UTF_8),
    };
    enc.decode_without_bom_handling(bytes).0.into_owned()
}

/// UTF-7 (RFC 2152), still used by old Outlook: `+` starts modified base64
/// UTF-16, `-` or any non-base64 byte ends it, `+-` is a literal `+`.
fn utf7(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'+' {
            out.push(if b < 0x80 { char::from(b) } else { '\u{fffd}' });
            i += 1;
            continue;
        }
        i += 1;
        if bytes.get(i) == Some(&b'-') {
            out.push('+');
            i += 1;
            continue;
        }
        let (mut acc, mut bits) = (0u32, 0u32);
        let mut units = Vec::new();
        while let Some(v) = bytes
            .get(i)
            .and_then(|&c| (c != b'-' && c != b'_').then(|| b64_value(c)).flatten())
        {
            acc = (acc << 6) | u32::from(v);
            bits += 6;
            if bits >= 16 {
                bits -= 16;
                units.push((acc >> bits) as u16);
                acc &= (1 << bits) - 1;
            }
            i += 1;
        }
        if bytes.get(i) == Some(&b'-') {
            i += 1;
        }
        out.extend(char::decode_utf16(units).map(|c| c.unwrap_or('\u{fffd}')));
    }
    out
}

fn b64_value(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Lenient base64: whitespace skipped, decoding stops at `=`; any other
/// character, or data after the padding, is a reported problem.
fn base64(data: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut problem = false;
    let mut padded = false;
    for &b in data {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            padded = true;
            continue;
        }
        match b64_value(b) {
            Some(v) if !padded => {
                acc = (acc << 6) | u32::from(v);
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    out.push((acc >> bits) as u8);
                    acc &= (1 << bits) - 1;
                }
            }
            _ => problem = true,
        }
    }
    (out, problem)
}

fn hex(b: u8) -> Option<u8> {
    char::from(b).to_digit(16).map(|d| d as u8)
}

/// Quoted-printable: `=XX` escapes, soft line breaks; malformed escapes kept.
fn quoted_printable(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if b != b'=' {
            out.push(b);
            i += 1;
            continue;
        }
        // Soft line break: `=` + optional trailing whitespace + (CR)LF.
        let mut j = i + 1;
        while j < data.len() && matches!(data[j], b' ' | b'\t') {
            j += 1;
        }
        if data.get(j) == Some(&b'\r') && data.get(j + 1) == Some(&b'\n') {
            i = j + 2;
        } else if data.get(j) == Some(&b'\n') {
            i = j + 1;
        } else if j >= data.len() {
            i = j;
        } else if let (Some(h), Some(l)) = (
            data.get(i + 1).copied().and_then(hex),
            data.get(i + 2).copied().and_then(hex),
        ) {
            out.push(h << 4 | l);
            i += 3;
        } else {
            out.push(b'=');
            i += 1;
        }
    }
    out
}

/// RFC 2047 `Q` encoding (`_` is a space).
fn q_decode(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' => match (
                b.get(i + 1).copied().and_then(hex),
                b.get(i + 2).copied().and_then(hex),
            ) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 3;
                }
                _ => {
                    out.push(b'=');
                    i += 1;
                }
            },
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// One `=?charset?enc?text?=` word at the start of `s`: (charset, bytes, len).
/// Works on bytes so raw 8-bit text inside a word (seen in the wild) survives.
fn encoded_word(s: &[u8]) -> Option<(String, Vec<u8>, usize)> {
    let rest = s.strip_prefix(b"=?")?;
    let q1 = rest.iter().position(|&b| b == b'?')?;
    let charset = &rest[..q1];
    let after = &rest[q1 + 1..];
    let q2 = after.iter().position(|&b| b == b'?')?;
    let enc = &after[..q2];
    let text_start = &after[q2 + 1..];
    let end = text_start.windows(2).position(|w| w == b"?=")?;
    let text = &text_start[..end];
    if charset.is_empty() || text.iter().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let bytes = match enc {
        b"B" | b"b" => base64(text).0,
        b"Q" | b"q" => q_decode(text),
        _ => return None,
    };
    // RFC 2231 language suffix: `utf-8*en`.
    let charset = String::from_utf8_lossy(charset);
    let charset = charset.split('*').next().unwrap_or("").to_string();
    Some((charset, bytes, 2 + q1 + 1 + q2 + 1 + end + 2))
}

/// Decode RFC 2047 encoded words; whitespace between adjacent words is
/// dropped, and adjacent words in one charset are joined before decoding so
/// a split multi-byte character survives. Other bytes are UTF-8 (lossy).
pub(crate) fn decode_words(s: &[u8]) -> String {
    if !s.windows(2).any(|w| w == b"=?") {
        return String::from_utf8_lossy(s).into_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut plain: Vec<u8> = Vec::new();
    let mut pending: Option<(String, Vec<u8>)> = None;
    let mut gap: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with(b"=?")
            && let Some((cs, bytes, len)) = encoded_word(&s[i..])
        {
            match &mut pending {
                Some((pcs, pb)) if pcs.eq_ignore_ascii_case(&cs) => pb.extend(bytes),
                _ => {
                    out.push_str(&String::from_utf8_lossy(&plain));
                    plain.clear();
                    if let Some((pcs, pb)) = pending.take() {
                        out.push_str(&decode_charset(&pb, Some(&pcs)));
                    }
                    pending = Some((cs, bytes));
                }
            }
            gap.clear();
            i += len;
            continue;
        }
        let b = s[i];
        if pending.is_some() && b.is_ascii_whitespace() {
            gap.push(b);
        } else {
            if let Some((pcs, pb)) = pending.take() {
                out.push_str(&decode_charset(&pb, Some(&pcs)));
            }
            plain.append(&mut gap);
            plain.push(b);
        }
        i += 1;
    }
    out.push_str(&String::from_utf8_lossy(&plain));
    if let Some((pcs, pb)) = pending.take() {
        out.push_str(&decode_charset(&pb, Some(&pcs)));
    }
    out.push_str(&String::from_utf8_lossy(&gap));
    out
}

// ─── Structured headers ─────────────────────────────────────────────

/// Drop RFC 5322 comments `( ... )` outside quoted strings.
fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for c in s.chars() {
        if escaped {
            escaped = false;
            if depth == 0 {
                out.push(c);
            }
            continue;
        }
        match c {
            '\\' if quoted || depth > 0 => {
                escaped = true;
                if depth == 0 {
                    out.push(c);
                }
            }
            '"' if depth == 0 => {
                quoted = !quoted;
                out.push(c);
            }
            '(' if !quoted => depth += 1,
            ')' if !quoted && depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// `type/subtype; a=b; c="d"` with RFC 2231 continuations and charsets.
/// For Content-Disposition `default_sub` is empty and `main` is the disposition.
pub(crate) fn parse_content_type(raw: &str, default_sub: &str) -> ContentType {
    let s = strip_comments(raw);
    let mut segs = split_params(&s).into_iter();
    let head = segs.next().unwrap_or_default();
    // `type/sub name=value` without the `;` is accepted.
    let head = head.trim();
    let (head, extra) = match head.split_once(char::is_whitespace) {
        Some((h, rest)) if rest.contains('=') => (h, Some(rest.to_string())),
        _ => (head, None),
    };
    let segs = extra.into_iter().chain(segs);
    let (main, sub) = match head.split_once('/') {
        Some((m, s)) => (m.trim().to_ascii_lowercase(), s.trim().to_ascii_lowercase()),
        None => (head.trim().to_ascii_lowercase(), default_sub.to_string()),
    };
    // name -> (sections, extended?) collected for RFC 2231 joining.
    let mut plain: Vec<(String, String)> = Vec::new();
    let mut sections: Vec<(String, u32, bool, String)> = Vec::new();
    for seg in segs {
        let Some((k, v)) = seg.split_once('=') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        let v = unquote(v.trim());
        if let Some((name, rest)) = k.split_once('*') {
            let (idx, ext) = match rest {
                "" => (0, true),
                r => match r.strip_suffix('*') {
                    Some(n) => (n.parse().unwrap_or(0), true),
                    None => (r.parse().unwrap_or(0), false),
                },
            };
            if sections.len() < 1024 {
                sections.push((name.to_string(), idx, ext, v));
            }
        } else {
            plain.push((k, v));
        }
    }
    sections.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    let mut params: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < sections.len() {
        let name = sections[i].0.clone();
        let mut charset: Option<String> = None;
        let mut bytes = Vec::new();
        while i < sections.len() && sections[i].0 == name {
            let (_, idx, ext, v) = &sections[i];
            let mut v = v.as_str();
            if *ext {
                if *idx == 0
                    && let Some((cs, rest)) = v.split_once('\'')
                    && let Some((_lang, value)) = rest.split_once('\'')
                {
                    charset = Some(cs.to_string());
                    v = value;
                }
                bytes.extend(percent_decode(v));
            } else {
                bytes.extend_from_slice(v.as_bytes());
            }
            i += 1;
        }
        params.push((name, decode_charset(&bytes, charset.as_deref())));
    }
    for (k, v) in plain {
        if !params.iter().any(|(n, _)| *n == k) {
            params.push((k, v));
        }
    }
    ContentType { main, sub, params }
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (
                b.get(i + 1).copied().and_then(hex),
                b.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(h << 4 | l);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// Split on `;` outside quoted strings.
fn split_params(s: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for c in s.chars() {
        let cur = out.last_mut().expect("non-empty");
        if escaped {
            escaped = false;
            cur.push(c);
            continue;
        }
        match c {
            '\\' if quoted => {
                escaped = true;
                cur.push(c);
            }
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => out.push(String::new()),
            _ => cur.push(c),
        }
    }
    out
}

fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"') else {
        return s.to_string();
    };
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// One mailbox: display name and address (either may be empty).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Mailbox {
    pub name: String,
    pub address: String,
}

/// RFC 5322 address list; groups are flattened, comments become the name
/// when there is no display name. Walks bytes (delimiters are ASCII).
pub(crate) fn addresses(raw: &[u8]) -> Vec<Mailbox> {
    fn trim(b: &[u8]) -> &[u8] {
        let s = b
            .iter()
            .position(|c| !c.is_ascii_whitespace())
            .unwrap_or(b.len());
        let e = b
            .iter()
            .rposition(|c| !c.is_ascii_whitespace())
            .map_or(s, |e| e + 1);
        &b[s..e.max(s)]
    }
    fn flush(
        phrase: &mut Vec<u8>,
        comment: &mut Vec<u8>,
        address: &mut Option<Vec<u8>>,
        out: &mut Vec<Mailbox>,
    ) {
        let p = decode_words(trim(phrase)).trim().to_string();
        let c = decode_words(trim(comment)).trim().to_string();
        let mb = match address.take() {
            Some(a) => Mailbox {
                name: match (p.is_empty(), c.is_empty()) {
                    (true, _) => c,
                    (false, true) => p,
                    (false, false) => format!("{p} ({c})"),
                },
                address: String::from_utf8_lossy(trim(&a)).into_owned(),
            },
            None if p.contains('@') => Mailbox {
                name: c,
                address: p.split_whitespace().collect::<Vec<_>>().join(""),
            },
            None => Mailbox {
                name: if p.is_empty() { c } else { p },
                address: String::new(),
            },
        };
        if !mb.name.is_empty() || !mb.address.is_empty() {
            out.push(mb);
        }
        phrase.clear();
        comment.clear();
    }
    let mut out = Vec::new();
    let mut phrase = Vec::new();
    let mut comment = Vec::new();
    let mut address: Option<Vec<u8>> = None;
    let mut it = raw.iter().copied();
    while let Some(c) = it.next() {
        match c {
            b'"' => {
                // Quoted string: kept verbatim (encoded words decoded later).
                let mut escaped = false;
                for q in it.by_ref() {
                    if escaped {
                        phrase.push(q);
                        escaped = false;
                    } else if q == b'\\' {
                        escaped = true;
                    } else if q == b'"' {
                        break;
                    } else {
                        phrase.push(q);
                    }
                }
            }
            b'(' => {
                let mut depth = 1usize;
                let mut text = Vec::new();
                for q in it.by_ref() {
                    match q {
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    text.push(q);
                }
                if !comment.is_empty() {
                    comment.push(b' ');
                }
                comment.extend(text);
            }
            b'<' => {
                let mut a = Vec::new();
                for q in it.by_ref() {
                    if q == b'>' {
                        break;
                    }
                    a.push(q);
                }
                // Source routes `<@a,@b:user@host>`.
                let start = a.iter().rposition(|&b| b == b':').map_or(0, |i| i + 1);
                address = Some(a[start..].to_vec());
            }
            b':' if address.is_none() => {
                // Group name: dropped, its members are listed.
                phrase.clear();
                comment.clear();
            }
            b',' | b';' => flush(&mut phrase, &mut comment, &mut address, &mut out),
            _ => phrase.push(c),
        }
    }
    flush(&mut phrase, &mut comment, &mut address, &mut out);
    out
}

/// RFC 5322 date as RFC 3339 (`Z` for +00:00), `None` when unparseable.
pub(crate) fn rfc3339(raw: &str) -> Option<String> {
    let s = strip_comments(raw);
    let s = s.split_once(',').map_or(s.as_str(), |(_, r)| r);
    let mut tok = s.split(char::is_whitespace).filter(|t| !t.is_empty());
    let first = tok.next()?;
    let (day, month): (u32, u32) = if let Ok(d) = first.parse() {
        (d, month_of(tok.next()?)?)
    } else {
        // `Mon Jan 2 ...` / `Jan 2 ...` orders.
        let m = month_of(first).or_else(|| month_of(tok.next()?))?;
        (tok.next()?.parse().ok()?, m)
    };
    let year_tok = tok.next()?;
    let mut year: i32 = year_tok.parse().ok()?;
    if year_tok.len() <= 2 {
        year += if year < 50 { 2000 } else { 1900 };
    } else if year_tok.len() == 3 {
        year += 1900;
    }
    let time = tok.next().unwrap_or("00:00:00");
    let mut hms = time.split(':').map(|p| p.parse::<u32>());
    let hour = hms.next()?.ok()?;
    let minute = hms.next().unwrap_or(Ok(0)).ok()?;
    let second = hms.next().unwrap_or(Ok(0)).ok()?;
    let zone = tok.next().unwrap_or("+0000");
    let (sign, zh, zm) = match zone.as_bytes().first() {
        Some(b'+' | b'-') if zone.len() >= 5 => {
            let h: u32 = zone.get(1..3)?.parse().ok()?;
            let m: u32 = zone.get(3..5)?.parse().ok()?;
            (if zone.starts_with('-') { '-' } else { '+' }, h, m)
        }
        _ => match zone.to_ascii_uppercase().as_str() {
            "EDT" => ('-', 4, 0),
            "EST" | "CDT" => ('-', 5, 0),
            "CST" | "MDT" => ('-', 6, 0),
            "MST" | "PDT" => ('-', 7, 0),
            "PST" => ('-', 8, 0),
            _ => ('+', 0, 0),
        },
    };
    if !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
        || zh > 23
        || zm > 59
        || !(0..=9999).contains(&year)
    {
        return None;
    }
    let tz = if zh == 0 && zm == 0 {
        "Z".to_string()
    } else {
        format!("{sign}{zh:02}:{zm:02}")
    };
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{tz}"
    ))
}

fn month_of(s: &str) -> Option<u32> {
    const M: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let l = s.get(..3)?.to_ascii_lowercase();
    M.iter().position(|m| *m == l).map(|i| i as u32 + 1)
}

// ─── RFC 8621 body structure ────────────────────────────────────────

/// `textBody` and attachments per RFC 8621 section 4.1.4, with the "still
/// needed" flags scoped to each container as mail clients (and mail-parser)
/// do, so a nested HTML-only branch does not discard an earlier text part.
pub(crate) fn body_structure<'p, 'a>(root: &'p Part<'a>) -> (Vec<&'p Part<'a>>, Vec<&'p Part<'a>>) {
    let mut lists = Lists::default();
    walk(
        std::slice::from_ref(root),
        "",
        false,
        true,
        true,
        &mut lists,
    );
    (lists.text, lists.attachments)
}

#[derive(Default)]
struct Lists<'p, 'a> {
    text: Vec<&'p Part<'a>>,
    html: Vec<&'p Part<'a>>,
    attachments: Vec<&'p Part<'a>>,
}

fn is_media(p: &Part) -> bool {
    matches!(p.ctype.main.as_str(), "image" | "audio" | "video")
}

fn walk<'p, 'a>(
    parts: &'p [Part<'a>],
    multipart_type: &str,
    in_alternative: bool,
    mut need_text: bool,
    mut need_html: bool,
    lists: &mut Lists<'p, 'a>,
) {
    let (text_len, html_len) = (lists.text.len(), lists.html.len());
    for (i, part) in parts.iter().enumerate() {
        if !part.children.is_empty() {
            let sub = part.ctype.sub.as_str();
            walk(
                &part.children,
                sub,
                in_alternative || sub == "alternative",
                need_text,
                need_html,
                lists,
            );
            continue;
        }
        let plain = part.ctype.is("text", "plain");
        let html = part.ctype.is("text", "html");
        let media = is_media(part);
        let is_inline = (plain || html || media)
            && !part.is_attachment_disposition()
            && (i == 0 || (multipart_type != "related" && (media || part.file_name().is_none())));
        if !is_inline {
            lists.attachments.push(part);
            continue;
        }
        if multipart_type == "alternative" {
            if plain {
                if need_text {
                    lists.text.push(part);
                }
            } else if html {
                if need_html {
                    lists.html.push(part);
                }
            } else {
                lists.attachments.push(part);
            }
            continue;
        }
        if in_alternative {
            if plain {
                need_html = false;
            }
            if html {
                need_text = false;
            }
        }
        if need_text {
            lists.text.push(part);
        }
        if need_html {
            lists.html.push(part);
        }
        if media && !(need_text && need_html) {
            lists.attachments.push(part);
        }
    }
    if multipart_type == "alternative" && need_text && need_html {
        // Missing text/plain: fall back to the HTML parts, and vice versa.
        if lists.text.len() == text_len && lists.html.len() != html_len {
            let extra: Vec<_> = lists.html[html_len..].to_vec();
            lists.text.extend(extra);
        } else if lists.html.len() == html_len && lists.text.len() != text_len {
            let extra: Vec<_> = lists.text[text_len..].to_vec();
            lists.html.extend(extra);
        }
    }
}

/// Plain text from HTML for builds without the `html` feature: tags dropped,
/// `script`/`style` skipped, block ends become line breaks, basic entities.
#[cfg(not(feature = "html"))]
pub(crate) fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&entities(&rest[..lt]));
        let after = &rest[lt + 1..];
        let Some(gt) = after.find('>') else {
            rest = "";
            break;
        };
        let tag = after[..gt].trim_start_matches('/').to_ascii_lowercase();
        let name: String = tag
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        rest = &after[gt + 1..];
        if matches!(name.as_str(), "script" | "style" | "head") && !after.starts_with('/') {
            let close = format!("</{name}");
            let lower = rest.to_ascii_lowercase();
            rest = match lower.find(&close) {
                Some(i) => rest[i..].find('>').map_or("", |j| &rest[i + j + 1..]),
                None => "",
            };
            continue;
        }
        if matches!(
            name.as_str(),
            "br" | "p"
                | "div"
                | "li"
                | "tr"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "table"
                | "ul"
                | "ol"
                | "blockquote"
                | "pre"
                | "hr"
        ) {
            out.push('\n');
        }
    }
    out.push_str(&entities(rest));
    out
}

#[cfg(not(feature = "html"))]
fn entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let end = after.find(';').filter(|&e| e <= 10);
        let decoded = end.and_then(|e| {
            let ent = &after[..e];
            let c = match ent {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                _ => {
                    let n = ent.strip_prefix('#')?;
                    let v = match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok()?,
                        None => n.parse().ok()?,
                    };
                    char::from_u32(v)?
                }
            };
            Some((c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> Budget {
        Budget::new(&crate::Limits::default())
    }

    #[test]
    fn headers_and_folding() {
        let (h, b) = split_headers(b"Subject: a\r\n b\r\nX-Y:z\r\n\r\nbody");
        assert_eq!(h.len(), 2);
        assert_eq!(unfold(h[0].1), "a b");
        assert_eq!(h[1].0, "x-y");
        assert_eq!(b, b"body");
        let (h, b) = split_headers(b"garbage\n Subject: x\nSub ject: y\n\nbody");
        assert_eq!(h.len(), 1);
        assert_eq!(unfold(h[0].1), "x");
        assert_eq!(b, b"body");
    }

    #[test]
    fn encoded_words() {
        assert_eq!(decode_words(b"=?utf-8?q?caf=C3=A9_x?="), "café x");
        assert_eq!(
            decode_words(b"=?UTF-8?B?SGk=?= =?UTF-8?B?IHRoZXJl?="),
            "Hi there"
        );
        // A multi-byte character split across two words.
        assert_eq!(decode_words(b"=?utf-8?q?=E2=98?= =?utf-8?q?=95?="), "☕");
        assert_eq!(decode_words(b"a =?iso-8859-1?q?=E9?= b"), "a é b");
        assert_eq!(decode_words(b"=?bogus?x?y?="), "=?bogus?x?y?=");
        assert_eq!(decode_words(b"=?koi8-r?b?8NLJ18XU?="), "Привет");
        // Raw 8-bit bytes inside a word, decoded with the word's charset.
        assert_eq!(decode_words(b"=?iso-8859-1?Q?Fr\xF6sche?="), "Fr\u{f6}sche");
        assert_eq!(decode_words(b"=?utf-7?Q?Fr+APY-sche?="), "Fr\u{f6}sche");
    }

    #[test]
    fn content_type_params() {
        let ct = parse_content_type(r#"Text/HTML; charset="UTF-8" (c); name="a\"b""#, "");
        assert_eq!((ct.main.as_str(), ct.sub.as_str()), ("text", "html"));
        assert_eq!(ct.param("charset"), Some("UTF-8"));
        assert_eq!(ct.param("name"), Some("a\"b"));
        let cd = parse_content_type(
            "attachment; filename*0*=utf-8''%C3%A9t; filename*1=e.txt",
            "",
        );
        assert_eq!(cd.main, "attachment");
        assert_eq!(cd.param("filename"), Some("éte.txt"));
    }

    #[test]
    fn address_lists() {
        let a = addresses(br#""Ada, L." <ada@x.com>, bob@y.com (Bob), Team: c@z.com, d@z.com;, =?utf-8?q?Ren=C3=A9?= <r@x>, g: (note);"#);
        let pairs: Vec<_> = a
            .iter()
            .map(|m| (m.name.as_str(), m.address.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("Ada, L.", "ada@x.com"),
                ("Bob", "bob@y.com"),
                ("", "c@z.com"),
                ("", "d@z.com"),
                ("René", "r@x"),
                ("note", ""),
            ]
        );
    }

    #[test]
    fn dates() {
        assert_eq!(
            rfc3339("Sat, 20 Nov 2021 14:22:01 -0800").as_deref(),
            Some("2021-11-20T14:22:01-08:00")
        );
        assert_eq!(
            rfc3339("1 Jan 99 00:00 GMT").as_deref(),
            Some("1999-01-01T00:00:00Z")
        );
        assert_eq!(
            rfc3339("Mon, 2 Jan 2006 15:04:05 PST").as_deref(),
            Some("2006-01-02T15:04:05-08:00")
        );
        assert_eq!(rfc3339("garbage"), None);
        assert_eq!(rfc3339("32 Jan 2020 10:00"), None);
    }

    #[test]
    fn transfer_encodings() {
        assert_eq!(base64(b"SGVs\r\nbG8="), (b"Hello".to_vec(), false));
        assert!(base64(b"SGVsbG8=%%%").1);
        assert_eq!(quoted_printable(b"a=3Db=\r\nc=ZZ="), b"a=bc=ZZ");
    }

    #[test]
    fn multipart_tree_and_body_structure() {
        let raw = b"Content-Type: multipart/mixed; boundary=o\r\n\r\npre\r\n--o\r\n\
Content-Type: multipart/alternative; boundary=a\r\n\r\n--a\r\nContent-Type: text/plain\r\n\r\nplain\r\n\
--a\r\nContent-Type: text/html\r\n\r\n<p>h</p>\r\n--a--\r\n--o\r\n\
Content-Type: application/pdf\r\nContent-Disposition: attachment; filename=r.pdf\r\n\r\nPDF\r\n--o--\r\nepilogue";
        let root = parse(raw, &budget()).unwrap();
        assert_eq!(root.children.len(), 2);
        let (text, att) = body_structure(&root);
        assert_eq!(text.len(), 1);
        assert_eq!(text[0].body, b"plain");
        assert_eq!(att.len(), 1);
        assert_eq!(att[0].file_name().as_deref(), Some("r.pdf"));
        assert_eq!(att[0].body, b"PDF");
    }

    #[test]
    fn html_only_alternative_falls_back() {
        let raw = b"Content-Type: multipart/alternative; boundary=a\n\n--a\nContent-Type: text/html\n\n<b>x</b>\n--a--\n";
        let root = parse(raw, &budget()).unwrap();
        let (text, att) = body_structure(&root);
        assert_eq!(text.len(), 1);
        assert!(text[0].ctype.is("text", "html"));
        assert!(att.is_empty());
    }

    #[test]
    fn unterminated_and_deep_multipart() {
        let raw = b"Content-Type: multipart/mixed; boundary=b\n\n--b\n\nunterminated";
        let root = parse(raw, &budget()).unwrap();
        assert_eq!(root.children.len(), 1);
        assert_eq!(root.children[0].body, b"unterminated");
        let mut deep = String::new();
        for i in 0..200 {
            deep.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=b{i}\n\n--b{i}\n"
            ));
        }
        let root = parse(deep.as_bytes(), &budget()).unwrap();
        let mut d = 0;
        let mut p = &root;
        while let Some(c) = p.children.first() {
            p = c;
            d += 1;
        }
        assert_eq!(d, MAX_DEPTH);
    }

    #[test]
    fn attachment_size_without_decoding() {
        let raw = b"Content-Type: application/x\nContent-Transfer-Encoding: base64\n\nSGVs\nbG8=\n";
        let p = parse(raw, &budget()).unwrap();
        assert_eq!(p.decoded_len(), 5);
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_input_never_panics(data in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..1024)) {
            if let Ok(root) = parse(&data, &budget()) {
                let (text, att) = body_structure(&root);
                for p in text.iter().chain(att.iter()) {
                    let _ = p.text();
                    let _ = p.decoded_len();
                    let _ = p.file_name();
                }
                for h in ["from", "to", "date", "subject"] {
                    if let Some(v) = root.header_text(h) {
                        let _ = addresses(v.as_bytes());
                        let _ = rfc3339(&v);
                    }
                }
            }
        }

        #[test]
        fn header_text_never_panics(s in "\\PC{0,80}") {
            let _ = decode_words(s.as_bytes());
            let _ = addresses(s.as_bytes());
            let _ = rfc3339(&s);
            let _ = parse_content_type(&s, "");
        }
    }
}
