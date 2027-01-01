//! Relative URL resolution for links, images and metadata URLs.
//!
//! Decisions:
//! - Base = `MarkkitBuilder::base_url` (or the final `extract_url` response URL), with the
//!   first document `<base href>` resolved on top, as browsers do. A page-supplied base is
//!   accepted only when the result is `http(s)`, so untrusted markup cannot rebase links onto
//!   `file:` or other local schemes. A caller base must parse and be able to act as a base
//!   (`data:` / `javascript:` cannot); otherwise it is ignored.
//! - Only scheme-less references are rewritten. Absolute URLs (any scheme, including
//!   `javascript:`) are returned byte-for-byte, so resolution never changes what a scheme
//!   filter downstream sees. Empty and fragment-only (`#id`) references stay in-document.
//! - Without a base nothing changes.
//! - Own resolver (replaced the `url` crate, whose IDNA stack pulled ~25 ICU4X crates into
//!   default and WASM builds): RFC 3986 section 5 reference resolution plus the WHATWG
//!   cleanups browsers apply (tab/newline removal, `\` as `/` in special schemes, lowercase
//!   scheme/host, default ports dropped, `/` path for empty http(s) paths, `%2e` dot
//!   segments, percent-encoding of spaces, quotes, angle brackets and non-ASCII).
//!   Divergence: non-ASCII hosts are kept as Unicode (lowercased), not Punycode; Markdown
//!   output is for readers, and nothing here fetches the result. Hosts with forbidden
//!   characters or bad ports fail resolution, which returns the reference unchanged.

use super::dom::Html;
use super::select::Selector;

/// An absolute URL, normalized and serialized once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Url {
    serialized: String,
    scheme_end: usize,
    /// `None` for URLs without an authority (`mailto:`, `data:`, `urn:`).
    authority: Option<String>,
    path: String,
    query: Option<String>,
}

/// Unparsed RFC 3986 parts of a reference (appendix B split).
struct Parts<'a> {
    authority: Option<&'a str>,
    path: &'a str,
    query: Option<&'a str>,
    fragment: Option<&'a str>,
}

fn is_special(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

fn default_port(scheme: &str) -> Option<&'static str> {
    match scheme {
        "http" | "ws" => Some("80"),
        "https" | "wss" => Some("443"),
        "ftp" => Some("21"),
        _ => None,
    }
}

/// Scheme before the first `:`, when the prefix is a valid RFC 3986 scheme.
fn scheme_of(s: &str) -> Option<&str> {
    let (scheme, _) = s.split_once(':')?;
    let mut chars = scheme.chars();
    (chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some(scheme)
}

/// RFC 3986 scheme: `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ) ":"`.
fn has_scheme(s: &str) -> bool {
    scheme_of(s).is_some()
}

/// WHATWG input cleanup: trim C0 controls and spaces, drop tabs and newlines.
fn clean(raw: &str) -> String {
    raw.trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect()
}

fn split(s: &str, special: bool) -> Parts<'_> {
    let (rest, fragment) = match s.split_once('#') {
        Some((a, f)) => (a, Some(f)),
        None => (s, None),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let rest = match scheme_of(rest) {
        Some(sc) => &rest[sc.len() + 1..],
        None => rest,
    };
    let slash = |c: char| c == '/' || (special && c == '\\');
    let (authority, path) = if rest.len() >= 2 && rest.chars().take(2).all(slash) {
        let after = &rest[2..];
        let end = after.find(slash).unwrap_or(after.len());
        (Some(&after[..end]), &after[end..])
    } else {
        (None, rest)
    };
    Parts {
        authority,
        path,
        query,
        fragment,
    }
}

/// Percent-encode bytes outside `keep` (existing `%XX` escapes are left alone).
fn encode(s: &str, extra: &[u8], out: &mut String) {
    for &b in s.as_bytes() {
        if b <= b' ' || b >= 0x7F || extra.contains(&b) {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(char::from(b));
        }
    }
}

fn is_dot(seg: &str) -> bool {
    seg == "." || seg.eq_ignore_ascii_case("%2e")
}

fn is_dotdot(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        ".." | ".%2e" | "%2e." | "%2e%2e"
    )
}

/// RFC 3986 5.2.4, segment-wise (also treats `%2e` as `.`, as browsers do).
fn remove_dot_segments(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let absolute = path.starts_with('/');
    let segs: Vec<&str> = path.split('/').collect();
    let body = if absolute { &segs[1..] } else { &segs[..] };
    let mut out: Vec<&str> = Vec::new();
    let last = body.len().saturating_sub(1);
    for (i, seg) in body.iter().enumerate() {
        if is_dot(seg) {
            if i == last {
                out.push("");
            }
        } else if is_dotdot(seg) {
            out.pop();
            if i == last {
                out.push("");
            }
        } else {
            out.push(seg);
        }
    }
    let joined = out.join("/");
    if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

/// Percent-decode a host (`None` when the bytes are not UTF-8).
fn percent_decode(s: &str) -> Option<String> {
    if !s.contains('%') {
        return Some(s.to_string());
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |j: usize| b.get(j).and_then(|c| char::from(*c).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// WHATWG IPv4 host parser: `None` when the host does not end in a number (a
/// domain), `Some(Err)` when it does but is not a valid address (`1.2.3.999`).
/// Accepts the legacy forms browsers do (`127.1`, `0x7f.1`, `0177.0.0.1`, `0`).
fn ipv4(host: &str) -> Option<Result<String, ()>> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    let last = parts.last()?;
    let hex_tail = last
        .strip_prefix("0x")
        .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
    if !(hex_tail || (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()))) {
        return None;
    }
    let number = |p: &str| -> Result<u64, ()> {
        let (digits, radix) = if let Some(h) = p.strip_prefix("0x") {
            (h, 16)
        } else if p.len() > 1 && p.starts_with('0') {
            (&p[1..], 8)
        } else {
            (p, 10)
        };
        if digits.is_empty() {
            return if p.is_empty() { Err(()) } else { Ok(0) };
        }
        // Long inputs overflow u64: cap at a value that fails every range check.
        u64::from_str_radix(digits, radix).or_else(|_| {
            if digits.chars().all(|c| c.is_digit(radix)) {
                Ok(u64::MAX)
            } else {
                Err(())
            }
        })
    };
    if parts.len() > 4 {
        return Some(Err(()));
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in &parts {
        match number(p) {
            Ok(n) => nums.push(n),
            Err(()) => return Some(Err(())),
        }
    }
    let (last, init) = nums.split_last()?;
    if init.iter().any(|&n| n > 255) || *last >= 256u64.pow(5 - nums.len() as u32) {
        return Some(Err(()));
    }
    let mut addr = *last;
    for (i, &n) in init.iter().enumerate() {
        addr += n << (8 * (3 - i));
    }
    let b = (addr as u32).to_be_bytes();
    Some(Ok(format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])))
}

/// Validate and normalize `userinfo@host:port`.
fn normalize_authority(scheme: &str, auth: &str) -> Option<String> {
    let (userinfo, hostport) = match auth.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, auth),
    };
    let (host, port) = if hostport.starts_with('[') {
        let end = hostport.find(']')?;
        let rest = &hostport[end + 1..];
        let port = match rest.strip_prefix(':') {
            Some(p) => Some(p),
            None if rest.is_empty() => None,
            None => return None,
        };
        let inner = &hostport[1..end];
        if inner.is_empty()
            || !inner
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
        {
            return None;
        }
        (hostport[..=end].to_ascii_lowercase(), port)
    } else {
        let (h, p) = match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        };
        const FORBIDDEN: &[char] = &[
            ' ', '%', '#', '/', ':', '<', '>', '?', '@', '[', '\\', ']', '^', '|', '"', '{', '}',
            '`',
        ];
        if !is_special(scheme) {
            // Opaque host: no decoding or case folding; `%` and non-ASCII kept/encoded.
            if h.chars().any(|c| c != '%' && FORBIDDEN.contains(&c)) {
                return None;
            }
            let mut out = String::new();
            encode(h, b"", &mut out);
            (out.replace("%20", " "), p)
        } else {
            let h = percent_decode(h)?;
            if h.chars().any(|c| c.is_control() || FORBIDDEN.contains(&c)) {
                return None;
            }
            let h = h.to_lowercase();
            match ipv4(&h) {
                Some(Ok(addr)) => (addr, p),
                Some(Err(())) => return None,
                None => (h, p),
            }
        }
    };
    if host.is_empty() && scheme != "file" && is_special(scheme) {
        return None;
    }
    let port = match port {
        Some("") | None => None,
        Some(_) if scheme == "file" => return None,
        Some(p) => {
            let n: u32 = p
                .parse()
                .ok()
                .filter(|_| p.bytes().all(|b| b.is_ascii_digit()))?;
            if n > 65535 {
                return None;
            }
            let p = n.to_string();
            (default_port(scheme) != Some(p.as_str())).then_some(p)
        }
    };
    let mut out = String::new();
    if let Some(u) = userinfo {
        const SET: &[u8] = b"\"#<>?`{}/:;=@[\\]^|";
        let (user, pass) = match u.split_once(':') {
            Some((a, b)) => (a, b),
            None => (u, ""),
        };
        if !user.is_empty() || !pass.is_empty() {
            encode(user, SET, &mut out);
            if !pass.is_empty() {
                out.push(':');
                encode(pass, SET, &mut out);
            }
            out.push('@');
        }
    }
    out.push_str(&host);
    if let Some(p) = port {
        out.push(':');
        out.push_str(&p);
    }
    Some(out)
}

impl Url {
    /// Parse an absolute URL; `None` when it has no scheme or an invalid host.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let cleaned = clean(raw);
        let scheme = scheme_of(&cleaned)?.to_ascii_lowercase();
        let special = is_special(&scheme);
        let mut p = split(&cleaned, special);
        // `http:host/x` and `https:///host` mean `http://host/x` to browsers.
        let rest;
        if special && scheme != "file" && p.authority.is_none() {
            rest = p.path.trim_start_matches(['/', '\\']).to_string();
            let end = rest.find(['/', '\\']).unwrap_or(rest.len());
            return Self::build(
                &scheme,
                Some(&rest[..end]),
                &rest[end..],
                p.query,
                p.fragment,
            );
        }
        if special && scheme != "file" && p.authority == Some("") {
            let trimmed = p.path.trim_start_matches(['/', '\\']);
            let end = trimmed.find(['/', '\\']).unwrap_or(trimmed.len());
            p.authority = Some(&trimmed[..end]);
            p.path = &trimmed[end..];
        }
        Self::build(&scheme, p.authority, p.path, p.query, p.fragment)
    }

    fn build(
        scheme: &str,
        authority: Option<&str>,
        path: &str,
        query: Option<&str>,
        fragment: Option<&str>,
    ) -> Option<Self> {
        let special = is_special(scheme);
        let authority = match authority {
            Some(a) => Some(normalize_authority(scheme, a)?),
            None if scheme == "file" => Some(String::new()),
            None => None,
        };
        let opaque = authority.is_none() && !path.starts_with('/');
        let path = if special {
            path.replace('\\', "/")
        } else {
            path.to_string()
        };
        let mut out_path = String::new();
        if opaque {
            encode(&path, b"", &mut out_path);
            // Opaque paths keep spaces as-is in WHATWG; only controls are escaped.
            out_path = out_path.replace("%20", " ");
        } else {
            let mut p = remove_dot_segments(&path);
            if special && p.is_empty() {
                p.push('/');
            }
            encode(&p, b"\"<>`{}", &mut out_path);
        }
        let query = query.map(|q| {
            let mut s = String::new();
            encode(q, if special { b"\"<>'" } else { b"\"<>" }, &mut s);
            s
        });
        let mut serialized = String::with_capacity(scheme.len() + path.len() + 16);
        serialized.push_str(scheme);
        serialized.push(':');
        if let Some(a) = &authority {
            serialized.push_str("//");
            serialized.push_str(a);
        }
        serialized.push_str(&out_path);
        if let Some(q) = &query {
            serialized.push('?');
            serialized.push_str(q);
        }
        if let Some(f) = fragment {
            serialized.push('#');
            encode(f, b"\"<>`", &mut serialized);
        }
        Some(Self {
            serialized,
            scheme_end: scheme.len(),
            authority,
            path: out_path,
            query,
        })
    }

    pub(crate) fn scheme(&self) -> &str {
        &self.serialized[..self.scheme_end]
    }

    #[cfg(test)]
    pub(crate) fn as_str(&self) -> &str {
        &self.serialized
    }

    /// `data:`, `javascript:`, `mailto:` and other opaque URLs cannot resolve references.
    pub(crate) fn cannot_be_a_base(&self) -> bool {
        self.authority.is_none() && !self.path.starts_with('/')
    }

    /// Resolve a reference against this base (RFC 3986 5.2.2).
    pub(crate) fn join(&self, reference: &str) -> Option<Self> {
        let cleaned = clean(reference);
        if let Some(s) = scheme_of(&cleaned) {
            // Same-scheme special references like `http:x` are relative to browsers.
            let lower = s.to_ascii_lowercase();
            let rest = &cleaned[s.len() + 1..];
            if !(is_special(&lower) && lower == self.scheme() && !rest.starts_with(['/', '\\'])) {
                return Self::parse(&cleaned);
            }
            return self.join(rest);
        }
        if self.cannot_be_a_base() {
            return None;
        }
        let scheme = self.scheme().to_string();
        let special = is_special(&scheme);
        let mut r = split(&cleaned, special);
        if special && scheme != "file" && r.authority == Some("") {
            // Browsers skip any run of slashes before a special host.
            let trimmed = r.path.trim_start_matches(['/', '\\']);
            let end = trimmed.find(['/', '\\']).unwrap_or(trimmed.len());
            r.authority = Some(&trimmed[..end]);
            r.path = &trimmed[end..];
        }
        let base_query = self.query.as_deref();
        let (authority, path, query): (Option<&str>, String, Option<&str>) =
            if r.authority.is_some() {
                (r.authority, remove_dot_segments(r.path), r.query)
            } else if r.path.is_empty() {
                (
                    self.authority.as_deref(),
                    self.path.clone(),
                    r.query.or(base_query),
                )
            } else {
                let p = r.path.replace('\\', if special { "/" } else { "\\" });
                let merged = if p.starts_with('/') {
                    p
                } else if self.authority.is_some() && self.path.is_empty() {
                    format!("/{p}")
                } else {
                    let dir = self.path.rfind('/').map_or("", |i| &self.path[..=i]);
                    format!("{dir}{p}")
                };
                (
                    self.authority.as_deref(),
                    remove_dot_segments(&merged),
                    r.query,
                )
            };
        if special && scheme != "file" && authority == Some("") {
            return None;
        }
        // The base authority is already normalized; re-normalizing is idempotent.
        Self::build(&scheme, authority, &path, query, r.fragment)
    }
}

impl From<Url> for String {
    fn from(u: Url) -> String {
        u.serialized
    }
}

/// Parse a caller-supplied base URL.
pub(crate) fn parse_base(raw: Option<&str>) -> Option<Url> {
    Url::parse(raw?.trim()).filter(|u| !u.cannot_be_a_base())
}

/// Effective base for a document: `base` with the first `<base href>` applied on top.
pub(crate) fn document_base(dom: &Html, base: Option<Url>) -> Option<Url> {
    let sel = Selector::parse("base[href]").unwrap();
    let Some(href) = dom
        .select(&sel)
        .next()
        .and_then(|el| el.value().attr("href"))
    else {
        return base;
    };
    let href = href.trim();
    let doc_base = match &base {
        Some(b) => b.join(href),
        None => Url::parse(href),
    }
    .filter(|u| matches!(u.scheme(), "http" | "https"));
    doc_base.or(base)
}

/// Resolve `raw` against `base` when it is a relative reference; otherwise return it unchanged.
pub(crate) fn resolve(base: Option<&Url>, raw: &str) -> String {
    let Some(base) = base else {
        return raw.to_string();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || has_scheme(trimmed) {
        return raw.to_string();
    }
    if let Some(s) = base.fast_join(trimmed) {
        return s;
    }
    base.join(trimmed)
        .map(String::from)
        .unwrap_or_else(|| raw.to_string())
}

impl Url {
    /// [`Url::join`] for the common reference on an `http(s)` page: a path
    /// (absolute or relative) with an optional query and fragment, made of
    /// characters no step changes, with no dot segments. The result is then
    /// the base's scheme, authority and directory followed by the reference.
    fn fast_join(&self, r: &str) -> Option<String> {
        let scheme = self.scheme();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let authority = self.authority.as_deref().filter(|a| !a.is_empty())?;
        if !r
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~!$&()*+,;=@/?#".contains(&c))
        {
            return None;
        }
        let path = &r[..r.find(['?', '#']).unwrap_or(r.len())];
        if path.is_empty()
            || path.starts_with("//")
            || path.split('/').any(|seg| seg == "." || seg == "..")
        {
            return None;
        }
        let dir = if path.starts_with('/') {
            ""
        } else if self.path.is_empty() {
            "/"
        } else {
            self.path.rfind('/').map_or("", |i| &self.path[..=i])
        };
        let mut out =
            String::with_capacity(scheme.len() + 3 + authority.len() + dir.len() + r.len());
        out.push_str(scheme);
        out.push_str("://");
        out.push_str(authority);
        out.push_str(dir);
        out.push_str(r);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(s: &str) -> Option<Url> {
        parse_base(Some(s))
    }

    #[test]
    fn fast_join_matches_join() {
        let bases = [
            "https://ex.com/a/b/page.html?q=1",
            "https://ex.com",
            "http://ex.com/",
            "https://u:p@EX.com:443/a/",
            "http://ex.com/a/./b/../c",
            "https://ex.com/%7Ex/y",
            "ftp://ex.com/a/",
            "file:///a/b",
            "mailto:a@b",
        ];
        let refs = [
            "/x",
            "/x/y.html",
            "x",
            "x/y",
            "/x?q=1",
            "x?q=1#f",
            "/x#f#g",
            "/x?a#b?c",
            "/",
            "/a//b",
            "a//b",
            "/x;p=1",
            "/x/",
            "./x",
            "../x",
            "/a/./b",
            "/a/../b",
            "/..",
            "x/..",
            ".",
            "..",
            "/x:y",
            "x:y",
            "//host/x",
            "?q",
            "#f",
            "/x%2e",
            "/%2e%2e/x",
            "/x'y",
            "/x y",
            "/é",
            "/x\\y",
            "/x{y}",
            "/x`y",
            "/x\"y",
            "a@b",
            "/~u/x",
            "-x",
            "x?",
            "x#",
            "/x?#",
            "a=b&c",
            "/(a)*+,;$!",
        ];
        let mut fired = 0;
        for b in bases {
            let Some(base) = parse_base(Some(b)) else {
                continue;
            };
            for r in refs {
                let slow = base.join(r).map(String::from);
                if let Some(fast) = base.fast_join(r) {
                    assert_eq!(Some(fast), slow, "{b} + {r}");
                    fired += 1;
                }
            }
        }
        assert!(fired > 60, "{fired}");
    }

    /// Random references from characters that matter to resolution.
    #[test]
    fn fast_join_matches_join_random() {
        const ALPHA: &[u8] = b"ab./?#%2e:@'\\ ~-";
        let bases: Vec<Url> = [
            "https://ex.com/a/b/c.html",
            "http://ex.com",
            "https://ex.com/a/",
        ]
        .iter()
        .filter_map(|b| parse_base(Some(b)))
        .collect();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        for _ in 0..50_000 {
            let len = next(12);
            let r: String = (0..len)
                .map(|_| char::from(ALPHA[next(ALPHA.len())]))
                .collect();
            for base in &bases {
                if let Some(fast) = base.fast_join(&r) {
                    assert_eq!(Some(fast), base.join(&r).map(String::from), "{r:?}");
                }
            }
        }
    }

    #[test]
    fn resolves_relative_forms() {
        let b = base("https://ex.com/a/b/page.html?q=1");
        let r = |s| resolve(b.as_ref(), s);
        assert_eq!(r("img.png"), "https://ex.com/a/b/img.png");
        assert_eq!(r("../c"), "https://ex.com/a/c");
        assert_eq!(r("/root"), "https://ex.com/root");
        assert_eq!(r("//cdn.ex/x.js"), "https://cdn.ex/x.js");
        assert_eq!(r("?p=2"), "https://ex.com/a/b/page.html?p=2");
        assert_eq!(r("rel?q=a:b"), "https://ex.com/a/b/rel?q=a:b");
    }

    #[test]
    fn leaves_absolute_fragment_and_empty() {
        let b = base("https://ex.com/");
        let r = |s| resolve(b.as_ref(), s);
        assert_eq!(r("https://other/x"), "https://other/x");
        assert_eq!(r("JavaScript:alert(1)"), "JavaScript:alert(1)");
        assert_eq!(r("mailto:a@b"), "mailto:a@b");
        assert_eq!(r("data:image/png;base64,AA"), "data:image/png;base64,AA");
        assert_eq!(r("#top"), "#top");
        assert_eq!(r(""), "");
        assert_eq!(resolve(None, "x.png"), "x.png");
    }

    #[test]
    fn invalid_or_opaque_caller_base_ignored() {
        assert!(base("not a url").is_none());
        assert!(base("javascript:alert(1)").is_none());
        assert!(base("data:text/html,x").is_none());
        assert!(base("file:///tmp/").is_some());
    }

    #[test]
    fn document_base_rules() {
        let dom = |h: &str| Html::parse_document(h);
        let d = dom(r#"<base href="/docs/">"#);
        assert_eq!(
            document_base(&d, base("https://ex.com/a"))
                .unwrap()
                .as_str(),
            "https://ex.com/docs/"
        );
        let d = dom(r#"<base href="https://cdn.ex/v2/">"#);
        assert_eq!(
            document_base(&d, None).unwrap().as_str(),
            "https://cdn.ex/v2/"
        );
        // A relative <base> without a caller base has nothing to resolve against.
        assert!(document_base(&dom(r#"<base href="/docs/">"#), None).is_none());
        // Page-supplied non-http(s) bases are refused; the caller base stays.
        for evil in ["javascript:alert(1)", "file:///etc/", "data:text/html,x"] {
            let d = dom(&format!(r#"<base href="{evil}">"#));
            assert_eq!(
                document_base(&d, base("https://ex.com/")).unwrap().as_str(),
                "https://ex.com/"
            );
        }
    }
}

#[cfg(test)]
mod differential {
    //! Own resolver vs the `url` crate (WHATWG). Divergences are listed.
    use super::*;

    const BASES: &[&str] = &[
        "https://ex.com/a/b/page.html?q=1#f",
        "http://Ex.COM:80",
        "https://user:pw@ex.com:8443/dir/",
        "file:///tmp/dir/x.html",
        "http://[::1]:8080/a",
        "https://ex.com",
    ];
    const REFS: &[&str] = &[
        "img.png",
        "../c",
        "../../../../up",
        "/root",
        "//cdn.ex/x.js",
        "?p=2",
        "rel?q=a:b",
        "./",
        ".",
        "..",
        "a/./b/../c",
        "a/%2e%2E/b",
        "x y.png",
        "a\"b<c>",
        "q?x y#f g",
        "\\\\back\\slash",
        "\t a\nb \r",
        "//HOST.example:443/x",
        "//h:99999/",
        "//h:8o/",
        "//a b/",
        "http:rel",
        "https:other",
        "HTTPS://Up.Ex/P",
        "mailto:x@y",
        "//[::1]/",
        "/a/b/c/./../../g",
        "g;x?y#s",
        "",
        "#frag",
        "//",
        "///x",
        " ///0",
        "émoji/ü?ä#ö",
        "a//b",
        "%zz",
        "/%2e/x",
        "?",
        "#",
    ];

    /// The `url` crate rejects `///host` and `//\\host` references (EmptyHost); the
    /// WHATWG spec and browsers skip the extra slashes, as this resolver does.
    /// Parsers strip leading/trailing C0 controls and spaces and drop tabs/newlines
    /// first, so `" ///x"` hits the same quirk.
    fn url_crate_empty_host_quirk(r: &str, theirs: &Option<String>) -> bool {
        let r: String = r
            .trim_matches(|c: char| c <= ' ')
            .chars()
            .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
            .collect();
        theirs.is_none() && r.starts_with("//") && r[2..].starts_with(['/', '\\'])
    }

    #[test]
    fn matches_url_crate() {
        let mut mismatches = Vec::new();
        for b in BASES {
            let ours = Url::parse(b).expect(b);
            let theirs = url::Url::parse(b).unwrap();
            assert_eq!(ours.as_str(), theirs.as_str(), "base {b}");
            for r in REFS {
                let a = ours.join(r).map(|u| u.as_str().to_string());
                let e = theirs.join(r).ok().map(|u| u.as_str().to_string());
                if a != e && !url_crate_empty_host_quirk(r, &e) {
                    mismatches.push(format!("{b} + {r:?}: ours {a:?}, url {e:?}"));
                }
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    #[test]
    fn idn_hosts_stay_unicode() {
        let b = Url::parse("https://ex.com/").unwrap();
        assert_eq!(
            b.join("//Bücher.Example/x").unwrap().as_str(),
            "https://bücher.example/x"
        );
    }

    proptest::proptest! {
        #[test]
        fn random_ascii_refs_match_url_crate(r in "[a-zA-Z0-9/.?#%: \\\\@\\[\\]_~-]{0,24}") {
            let b = "https://ex.com/a/b?q";
            let ours = Url::parse(b).unwrap().join(&r).map(|u| u.as_str().to_string());
            let theirs = url::Url::parse(b).unwrap().join(&r).ok().map(|u| u.as_str().to_string());
            if !url_crate_empty_host_quirk(&r, &theirs) {
                proptest::prop_assert_eq!(ours, theirs);
            }
        }

        #[test]
        fn never_panics(base in "\\PC{0,40}", r in "\\PC{0,40}") {
            if let Some(b) = Url::parse(&base) {
                let _ = b.join(&r);
            }
            let _ = Url::parse(&r);
        }
    }
}
