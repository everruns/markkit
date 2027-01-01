//! Nesting cap applied to raw HTML before html5ever sees it.
//!
//! Decisions:
//! - html5ever's tree builder is quadratic in nesting depth: most start tags
//!   scan the stack of open elements ("has a `p` in button scope", table
//!   context resets), so N nested `<div>`s cost O(N²). Measured before this
//!   cap: 687 KiB of nested divs took 12.6 s, 292 KiB of nested tables passed
//!   the 60 s timeout, and html5ever cannot be interrupted. THREAT[T2c].
//! - The walker flattens everything deeper than `max_nesting_depth` to text
//!   anyway, so tags past the cap carry no structure we keep. This pass drops
//!   start tags that would open past `cap` (and as many following end tags),
//!   keeping all text. The tree builder's stack then stays near `cap`, and
//!   cost is O(input × cap): linear in input.
//! - Approximate HTML tokenizing, single pass, bounded state: comments,
//!   `<!...>`/`<?...>`, quoted attribute values and raw-text elements
//!   (`script`, `style`, ...) are skipped so `<` inside them never counts.
//!   Void elements and elements with optional end tags (`p`, `li`, `td`, ...)
//!   do not count as nesting, except table structure, which closes implicitly
//!   the way the HTML spec does. `/>` self-closes only inside `svg`/`math`.
//!   Under-counting only lets more depth through (bounded by `cap` per
//!   counted level); the input is returned unchanged unless the cap is hit.
//! - The stack holds at most `cap` names, so end-tag matching is O(cap).

use std::borrow::Cow;

/// Elements whose content never reaches the output (the walker skips them).
pub(crate) const NON_CONTENT: &[&str] = &[
    "script", "style", "iframe", "object", "embed", "input", "button", "select", "textarea", "svg",
    "canvas", "video", "audio", "source", "track", "map", "area", "template", "noembed",
    "noframes",
];

const FOREIGN: &[&str] = &["svg", "math"];

/// Elements whose content is raw text up to their end tag.
pub(super) const RAW_TEXT: &[&str] = &[
    "script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes",
];

/// Elements that never have content.
pub(super) const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "image", "img",
    "input", "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// Optional end tag, cannot nest in itself: not counted.
pub(super) const UNCOUNTED: &[&str] = &[
    "p", "li", "dt", "dd", "option", "optgroup", "rb", "rt", "rtc", "rp", "html", "head", "body",
    "colgroup", "caption",
];

/// Drop start tags that would nest deeper than `cap` (and matching end tags).
/// Returns the input unchanged when the cap is never reached.
pub(crate) fn cap_nesting(html: &str, cap: usize, skip_hidden: bool) -> Cow<'_, str> {
    let b = html.as_bytes();
    let mut stack: Vec<&[u8]> = Vec::new();
    let mut foreign = 0usize; // open svg/math elements on the stack
    let mut overflow = 0usize; // dropped start tags awaiting an end tag
    let mut out: Option<String> = None;
    let mut copied = 0usize; // input[..copied] already in `out`
    let mut i = 0usize;

    let drop_range = |out: &mut Option<String>, copied: &mut usize, start: usize, end: usize| {
        let o = out.get_or_insert_with(|| String::with_capacity(html.len()));
        o.push_str(&html[*copied..start]);
        *copied = end;
    };

    while let Some(off) = memchr(b'<', &b[i..]) {
        let lt = i + off;
        let rest = &b[lt + 1..];
        if rest.starts_with(b"!--") {
            i = find(b, lt + 4, b"-->").map_or(b.len(), |p| p + 3);
            continue;
        }
        if matches!(rest.first(), Some(b'!' | b'?')) {
            i = memchr(b'>', &b[lt..]).map_or(b.len(), |p| lt + p + 1);
            continue;
        }
        let (is_end, name_start) = match rest.first() {
            Some(b'/') => (true, lt + 2),
            _ => (false, lt + 1),
        };
        if !b.get(name_start).is_some_and(u8::is_ascii_alphabetic) {
            i = lt + 1;
            continue;
        }
        let name_end = name_start
            + b[name_start..]
                .iter()
                .position(|c| c.is_ascii_whitespace() || *c == b'/' || *c == b'>')
                .unwrap_or(b.len() - name_start);
        let name = &b[name_start..name_end];
        let (end, self_closing) = tag_end(b, name_end);
        i = end;

        if is_end {
            let counted = !one_of(name, VOID) && !one_of(name, UNCOUNTED);
            if overflow > 0 {
                // Inside the dropped region every end tag goes; only counted
                // ones pair with a dropped start tag.
                overflow -= usize::from(counted);
                drop_range(&mut out, &mut copied, lt, end);
            } else if let Some(pos) = stack.iter().rposition(|n| n.eq_ignore_ascii_case(name)) {
                foreign -= stack[pos..].iter().filter(|n| one_of(n, FOREIGN)).count();
                stack.truncate(pos);
            }
            continue;
        }

        if one_of(name, RAW_TEXT) && foreign == 0 {
            // Skip the content and the end tag itself: it must reach
            // html5ever even while dropping, or the raw text never ends.
            let end = if name.eq_ignore_ascii_case(b"script") {
                script_end(b, i)
            } else {
                find_end_tag(b, i, name)
            };
            i = end.map_or(b.len(), |p| tag_end(b, p + 2 + name.len()).0);
            continue;
        }
        if name.eq_ignore_ascii_case(b"plaintext") && foreign == 0 {
            break;
        }
        let void = one_of(name, VOID) || (self_closing && (foreign > 0 || one_of(name, FOREIGN)));
        let uncounted = void || one_of(name, UNCOUNTED);
        if overflow == 0 {
            if uncounted {
                continue;
            }
            // Table structure closes implicitly (spec "clear the stack back to
            // a table / row context"); pop to the enclosing level first.
            let closes: &[&str] = if one_of(name, &["tbody", "thead", "tfoot"]) {
                &["tbody", "thead", "tfoot", "tr", "td", "th"]
            } else if one_of(name, &["tr"]) {
                &["tr", "td", "th"]
            } else if one_of(name, &["td", "th"]) {
                &["td", "th"]
            } else {
                &[]
            };
            while stack.last().is_some_and(|n| one_of(n, closes)) {
                stack.pop();
            }
        }
        if overflow > 0 || stack.len() >= cap {
            // Past the cap every start tag goes (the walker would flatten it
            // anyway), so html5ever's stack stays at the cap.
            let mut drop_to = end;
            if !void
                && (one_of(name, NON_CONTENT) || (skip_hidden && hidden_tag(&html[name_end..end])))
            {
                // Dropping only the tag would expose content the walker
                // skips (non-content, or hidden under the T9 default); drop
                // the whole subtree instead (same output).
                drop_to = skip_subtree(b, end, name);
                i = drop_to;
            } else if !uncounted {
                overflow += 1;
            }
            drop_range(&mut out, &mut copied, lt, drop_to);
            continue;
        }
        if one_of(name, FOREIGN) {
            foreign += 1;
        }
        stack.push(name);
    }

    match out {
        None => Cow::Borrowed(html),
        Some(mut o) => {
            o.push_str(&html[copied..]);
            Cow::Owned(o)
        }
    }
}

/// Index just past the `>` closing a tag whose attributes start at `from`,
/// skipping quoted values; and whether it ends in `/>`.
/// Whether a raw start tag's attribute text (after the name) marks the element
/// hidden, with the walker's rules (`parser::hidden_by`). Entities in values
/// are not decoded.
fn hidden_tag(attrs: &str) -> bool {
    let pairs = raw_attrs(attrs);
    super::parser::hidden_by(|want| {
        pairs
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(want))
            .map(|&(_, v)| v)
    })
}

/// `(name, value)` pairs of raw attribute text; valueless attributes get "".
fn raw_attrs(s: &str) -> Vec<(&str, &str)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() || b[i] == b'>' {
            return out;
        }
        let start = i;
        while i < b.len() && !(b[i].is_ascii_whitespace() || matches!(b[i], b'=' | b'>' | b'/')) {
            i += 1;
        }
        let name = &s[start..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            out.push((name, ""));
            continue;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = match b.get(i) {
            Some(&q @ (b'"' | b'\'')) => {
                let vstart = i + 1;
                let vend = memchr(q, &b[vstart..]).map_or(b.len(), |p| vstart + p);
                i = (vend + 1).min(b.len());
                &s[vstart..vend]
            }
            _ => {
                let vstart = i;
                while i < b.len() && !(b[i].is_ascii_whitespace() || b[i] == b'>') {
                    i += 1;
                }
                &s[vstart..i]
            }
        };
        out.push((name, value));
    }
}

fn tag_end(b: &[u8], from: usize) -> (usize, bool) {
    let mut i = from;
    let mut quote = None;
    let mut prev = 0u8;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return (i + 1, prev == b'/'),
            None => {}
        }
        if !c.is_ascii_whitespace() {
            prev = c;
        }
        i += 1;
    }
    (b.len(), false)
}

/// Index past the end tag matching an open `name` element whose content
/// starts at `from`, counting same-name nesting; input end if unclosed.
fn skip_subtree(b: &[u8], from: usize, name: &[u8]) -> usize {
    let mut depth = 1usize;
    let mut i = from;
    while let Some(off) = memchr(b'<', &b[i..]) {
        let lt = i + off;
        let (is_end, start) = match b.get(lt + 1) {
            Some(b'/') => (true, lt + 2),
            _ => (false, lt + 1),
        };
        let after = start + name.len();
        let matches = b.len() > after
            && b[start..after].eq_ignore_ascii_case(name)
            && (b[after].is_ascii_whitespace() || b[after] == b'/' || b[after] == b'>');
        if !matches {
            i = lt + 1;
            continue;
        }
        let (end, self_closing) = tag_end(b, after);
        i = end;
        if is_end {
            depth -= 1;
            if depth == 0 {
                return end;
            }
        } else if !self_closing {
            depth += 1;
        }
    }
    b.len()
}

/// Start of `</name` (ASCII case-insensitive) at or after `from`.
fn find_end_tag(b: &[u8], from: usize, name: &[u8]) -> Option<usize> {
    let mut i = from;
    while let Some(off) = memchr(b'<', &b[i..]) {
        let p = i + off;
        let tail = &b[p + 1..];
        if tail.first() == Some(&b'/')
            && tail.len() > name.len()
            && tail[1..=name.len()].eq_ignore_ascii_case(name)
        {
            return Some(p);
        }
        i = p + 1;
    }
    None
}

/// ASCII case-insensitive membership; no allocation per tag.
pub(super) fn one_of(name: &[u8], list: &[&str]) -> bool {
    list.iter().any(|n| n.as_bytes().eq_ignore_ascii_case(name))
}

fn find(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    b.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

fn memchr(c: u8, b: &[u8]) -> Option<usize> {
    b.iter().position(|&x| x == c)
}

/// Where the tokenizer ends script data that starts at `from`: the `<` of
/// the ending `</script` (followed by whitespace, `/` or `>`), following the
/// HTML spec's script data, escaped and double-escaped states.
pub(super) fn script_end(b: &[u8], from: usize) -> Option<usize> {
    #[derive(PartialEq)]
    enum S {
        Data,
        Escaped,
        Double,
    }
    let tag_at = |i: usize, close: bool| -> bool {
        let name = i + 1 + usize::from(close);
        b.get(name..name + 6)
            .is_some_and(|w| w.eq_ignore_ascii_case(b"script"))
            && b.get(name + 6).is_some_and(|&c| {
                matches!(c, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ') || c == b'/' || c == b'>'
            })
    };
    let mut state = S::Data;
    // Dashes seen in a row in an escaped state (`--` then `>` leaves it).
    let mut dashes = 0usize;
    let mut i = from;
    while i < b.len() {
        let c = b[i];
        match state {
            S::Data => {
                if c == b'<' {
                    if b[i + 1..].starts_with(b"!--") {
                        state = S::Escaped;
                        // `<!--` leaves the tokenizer after two dashes.
                        dashes = 2;
                        i += 4;
                        continue;
                    }
                    if b.get(i + 1) == Some(&b'/') && tag_at(i, true) {
                        return Some(i);
                    }
                }
            }
            S::Escaped | S::Double => {
                match c {
                    b'-' => {
                        dashes += 1;
                        i += 1;
                        continue;
                    }
                    b'>' if dashes >= 2 => state = S::Data,
                    b'<' if b.get(i + 1) == Some(&b'/') && tag_at(i, true) => {
                        if state == S::Escaped {
                            return Some(i);
                        }
                        state = S::Escaped;
                    }
                    b'<' if state == S::Escaped && tag_at(i, false) => state = S::Double,
                    _ => {}
                }
                dashes = 0;
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depth_of(html: &str) -> usize {
        // Max element depth of html5ever's DOM, iteratively.
        let dom = crate::html::dom::Html::parse_document(html);
        let mut max = 0;
        let mut stack = vec![(dom.tree.root(), 0usize)];
        while let Some((n, d)) = stack.pop() {
            max = max.max(d);
            stack.extend(n.children().map(|c| (c, d + 1)));
        }
        max
    }

    #[test]
    fn double_escaped_script_data_is_skipped_whole() {
        // `<!--` then `<script>`: the first `</script>` stays script data,
        // so the divs inside never count toward the cap.
        let inner = "<div>".repeat(50);
        let html = format!("<script><!--<script>{inner}</script>{inner}--></script><p>x");
        assert!(matches!(cap_nesting(&html, 10, true), Cow::Borrowed(_)));
        assert_eq!(
            script_end(html.as_bytes(), 8),
            Some(html.find("--></script>").unwrap() + 3)
        );
        assert_eq!(script_end(b"<!--->x</script>", 0), Some(7));
        assert_eq!(script_end(b"a</scriptx></script>", 0), Some(11));
    }

    #[test]
    fn shallow_input_is_borrowed_unchanged() {
        let html = "<html><body><div><p>a<p>b<ul><li>x<li>y</ul><table><tr><td>1<td>2<tr><td>3</table></div></body></html>";
        assert!(matches!(cap_nesting(html, 8, true), Cow::Borrowed(_)));
    }

    #[test]
    fn deep_divs_are_capped_and_text_kept() {
        let html = format!("{}deep text{}", "<div>".repeat(5000), "</div>".repeat(5000));
        let capped = cap_nesting(&html, 100, true);
        assert!(capped.contains("deep text"));
        assert_eq!(capped.matches("<div>").count(), 100);
        assert_eq!(capped.matches("</div>").count(), 100);
        assert!(depth_of(&capped) <= 105);
    }

    #[test]
    fn unclosed_divs_are_capped() {
        let html = "<div>x".repeat(3000);
        let capped = cap_nesting(&html, 50, true);
        assert_eq!(capped.matches("<div>").count(), 50);
        assert_eq!(capped.matches('x').count(), 3000);
    }

    #[test]
    fn nested_tables_are_capped() {
        let html = "<table><tr><td>".repeat(3000);
        let capped = cap_nesting(&html, 60, true);
        assert!(depth_of(&capped) < 300);
    }

    #[test]
    fn self_closing_div_still_counts_outside_svg() {
        // html5ever opens `<div/>`; only foreign content self-closes.
        let html = "<div/>".repeat(1000);
        let capped = cap_nesting(&html, 10, true);
        assert_eq!(capped.matches("<div/>").count(), 10);
        let svg = format!("<svg>{}</svg>", "<g/>".repeat(1000));
        assert!(matches!(cap_nesting(&svg, 10, true), Cow::Borrowed(_)));
    }

    #[test]
    fn markup_in_comments_attributes_and_raw_text_is_ignored() {
        let divs = "<div>".repeat(100);
        let html = format!(
            "<!-- {divs} --><a title='{divs}' href=\"x>y\">a</a><script>{divs}</script><style>{divs}</style><textarea>{divs}</TEXTAREA>"
        );
        assert!(matches!(cap_nesting(&html, 5, true), Cow::Borrowed(_)));
    }

    #[test]
    fn optional_end_tags_and_voids_do_not_count() {
        let html = "<p>a<li>b<br><img src=x><td>c<option>d".repeat(1000);
        assert!(matches!(cap_nesting(&html, 5, true), Cow::Borrowed(_)));
    }

    #[test]
    fn implied_close_by_ancestor_end_tag() {
        // `</div>` closes the unclosed spans inside it; depth must not drift.
        let html = "<div><span><b>x</div>".repeat(1000);
        assert!(matches!(cap_nesting(&html, 10, true), Cow::Borrowed(_)));
    }

    #[test]
    fn raw_text_end_tags_survive_while_dropping() {
        // Dropping `</script>` would turn the rest of the page into script.
        let html = format!(
            "{}<script>x()</script><style>.a{{}}</style><p>after</p>{}",
            "<div>".repeat(50),
            "</div>".repeat(50)
        );
        let capped = cap_nesting(&html, 10, true);
        assert!(capped.contains("<script>x()</script><style>.a{}</style>"));
        assert!(capped.contains("after"));
    }

    #[test]
    fn uncounted_end_tags_do_not_consume_overflow() {
        let html = format!(
            "{}<p>a</p><li>b</li>{}",
            "<div>".repeat(20),
            "</div>".repeat(20)
        );
        let capped = cap_nesting(&html, 10, true);
        // Past the cap the p/li tags go too, their text stays, and their end
        // tags do not close dropped divs.
        assert!(capped.contains("ab"));
        assert_eq!(capped.matches("<div>").count(), 10);
        assert_eq!(capped.matches("</div>").count(), 10);
    }

    #[test]
    fn non_content_past_the_cap_is_dropped_whole() {
        let html = format!(
            "{}<template>tpl<template>in</template></template><form><b>f</b></form><p>after</p>",
            "<div>".repeat(20)
        );
        let capped = cap_nesting(&html, 10, true);
        assert!(!capped.contains("tpl") && !capped.contains("in<") && !capped.contains("f</b>"));
        assert!(capped.contains("after"));
        let objects = "<object>".repeat(100_000) + "x";
        assert!(!cap_nesting(&objects, 10, true).contains('x'));
    }

    #[test]
    fn hidden_tags_past_the_cap_are_dropped_whole() {
        // 11 divs: the last is dropped, so even optional-end tags (`p`) are
        // in the dropped region (at the cap they would stay in the DOM, where
        // the walker's flattener checks them).
        let deep = "<div>".repeat(11);
        for tag in [
            r#"<span hidden>S</span>"#,
            r#"<div aria-hidden = 'TRUE'>S</div>"#,
            r#"<p class=x style="color:red; display : none !important">S</p>"#,
            r#"<SPAN STYLE=visibility:hidden>S</SPAN>"#,
        ] {
            let html = format!("{deep}a{tag}b");
            let html = html.as_str();
            let capped = cap_nesting(html, 10, true);
            assert!(
                capped.contains("ab") && !capped.contains('S'),
                "{tag}: {capped}"
            );
            // Opted in: only the tag goes, the text stays.
            assert!(cap_nesting(html, 10, false).contains('S'), "{tag}");
        }
        let shown = format!("{deep}<span hidden=until-found>S</span><b title='x>y'>T</b>");
        let capped = cap_nesting(&shown, 10, true);
        assert!(capped.contains('S') && capped.contains('T'), "{capped}");
    }

    #[test]
    fn raw_attrs_parse_quotes_and_bare_values() {
        assert_eq!(
            raw_attrs(r#" a b=1 c = "x y" d='z>' /"#),
            [("a", ""), ("b", "1"), ("c", "x y"), ("d", "z>")]
        );
        assert_eq!(raw_attrs(r#" e="unterminated"#), [("e", "unterminated")]);
    }

    #[test]
    fn malformed_tails_do_not_panic() {
        for s in [
            "<", "</", "<div", "<div a='", "<!--", "<!", "<script>", "</>", "<1>", "<\u{e9}>",
        ] {
            let _ = cap_nesting(s, 1, true);
            let _ = cap_nesting(&format!("<div>{s}"), 0, true);
        }
    }
}
