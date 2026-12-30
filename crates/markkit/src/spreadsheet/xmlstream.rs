//! Streaming XML helpers for sheet-sized parts (XLSX worksheets and shared
//! strings, ODS `content.xml`).
//!
//! Decision: sheet parts can hold millions of cells, so they are read as an
//! event stream (constant memory per cell, no tree, no recursion) rather than
//! through [`crate::xml`]. Like `crate::xml`, DTD-declared entities are never
//! expanded: only character references and the five predefined entities are
//! resolved. The deadline is polled per event.

use std::borrow::Cow;

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use crate::error::Error;
use crate::limits::Budget;

pub(super) fn reader(bytes: &[u8]) -> Reader<&[u8]> {
    let mut r = Reader::from_reader(bytes);
    r.config_mut().check_end_names = false;
    r
}

/// Next event, failing on malformed XML and on an expired deadline.
pub(super) fn next<'b>(
    r: &mut Reader<&[u8]>,
    buf: &'b mut Vec<u8>,
    budget: &Budget,
    what: &str,
) -> Result<Event<'b>, Error> {
    if budget.expired() {
        return Err(budget.timeout_error());
    }
    buf.clear();
    r.read_event_into(buf)
        .map_err(|e| Error::SpreadsheetExtract(format!("malformed {what}: {e}")))
}

/// Append the text an event contributes (text, CDATA, resolvable references).
pub(super) fn push_text(ev: &Event<'_>, out: &mut String) {
    match ev {
        Event::Text(t) => out.push_str(&t.xml_content(XmlVersion::Implicit1_0)),
        Event::CData(t) => out.push_str(t),
        Event::GeneralRef(r) => match r.resolve_char_ref() {
            Ok(Some(c)) => out.push(c),
            Ok(None) => {
                if let Some(s) = quick_xml::escape::resolve_predefined_entity(r) {
                    out.push_str(s);
                }
            }
            Err(_) => {}
        },
        _ => {}
    }
}

/// Attribute by local name (any prefix), entity-decoded.
pub(super) fn attr<'a>(e: &'a BytesStart<'_>, local: &str) -> Option<Cow<'a, str>> {
    e.attributes().with_checks(false).flatten().find_map(|a| {
        (a.key.local_name().as_ref() == local).then(|| {
            match a.normalized_value(XmlVersion::Implicit1_0) {
                Ok(v) => Cow::Owned(v.into_owned()),
                Err(_) => Cow::Owned(a.value.to_string()),
            }
        })
    })
}

/// Skip to the end of the element just started (nesting-aware, iterative).
pub(super) fn skip(
    r: &mut Reader<&[u8]>,
    buf: &mut Vec<u8>,
    budget: &Budget,
    what: &str,
) -> Result<(), Error> {
    let mut depth = 1usize;
    loop {
        match next(r, buf, budget, what)? {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

/// Decode OOXML `_xHHHH_` escapes (ECMA-376 22.9.2.19 ST_Xstring). Surrogate
/// pairs combine; lone surrogates become U+FFFD; `_x005F_` is a literal `_`.
pub(super) fn unescape_xstring(s: &str) -> Cow<'_, str> {
    if !s.contains("_x") {
        return Cow::Borrowed(s);
    }
    let unit_at = |s: &str, i: usize| -> Option<u16> {
        let b = s.as_bytes();
        if b.get(i..i + 2)? != b"_x" || *b.get(i + 6)? != b'_' {
            return None;
        }
        u16::from_str_radix(s.get(i + 2..i + 6)?, 16).ok()
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let Some(u) = unit_at(s, i) else {
            let c = s[i..].chars().next().expect("in bounds");
            out.push(c);
            i += c.len_utf8();
            continue;
        };
        i += 7;
        match u {
            0xD800..=0xDBFF => match unit_at(s, i) {
                Some(lo @ 0xDC00..=0xDFFF) => {
                    let cp = 0x10000 + ((u32::from(u) - 0xD800) << 10) + (u32::from(lo) - 0xDC00);
                    out.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                    i += 7;
                }
                _ => out.push(char::REPLACEMENT_CHARACTER),
            },
            _ => out.push(char::from_u32(u32::from(u)).unwrap_or(char::REPLACEMENT_CHARACTER)),
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xstring_escapes() {
        assert_eq!(unescape_xstring("plain"), "plain");
        assert_eq!(unescape_xstring("a_x000D_b"), "a\rb");
        assert_eq!(unescape_xstring("_x005F_x0041_"), "_x0041_");
        assert_eq!(unescape_xstring("_xD83D__xDE00_"), "😀");
        assert_eq!(unescape_xstring("_xD83D_x"), "\u{FFFD}x");
        assert_eq!(unescape_xstring("_x12"), "_x12");
        assert_eq!(unescape_xstring("_xZZZZ_é"), "_xZZZZ_é");
    }
}
