//! Navigation metadata: link annotations and the document outline.
//!
//! Decisions:
//! - Only `/Link` annotations whose action is `/S /URI` become links, and only
//!   for `http`, `https` and `mailto` (PDF has no base URL, so relative and
//!   every other scheme, including `javascript:` and `file:`, are dropped).
//!   Actions are never executed; `GoTo`, `GoToR`, `Launch`, `JavaScript` and
//!   named actions leave the covered text plain.
//! - A word is linked when its centre falls inside a `/QuadPoints` quad (or the
//!   `/Rect` when quads are absent or malformed); text-to-annotation matching is
//!   geometric, in the same display space as layout words.
//! - Outline (bookmark) titles mark a matching single line on the destination
//!   page as a heading at the outline depth. Tagged `/Hn` roles still win;
//!   unmatched outline entries change nothing.
//! - Every annotation, quad, outline item and name-tree node is charged to
//!   `max_nodes`; outline/name-tree traversal is cycle-safe (seen object ids)
//!   and stops descending past `max_nesting_depth`.

use std::collections::{HashMap, HashSet};

use hayro_syntax::Pdf;
use hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier};
use hayro_syntax::page::Page;

use crate::limits::Budget;
use crate::{Error, MarkkitBuilder};

use super::layout::Space;
use super::pdf_text_string;

/// Longest URI kept from a link annotation.
const MAX_URI_BYTES: usize = 8 * 1024;
/// Longest outline title considered for heading matching.
const MAX_TITLE_CHARS: usize = 512;

/// A clickable page area (display coordinates) pointing at a safe URL.
#[derive(Clone, Debug)]
pub(super) struct LinkArea {
    pub rects: Vec<[f64; 4]>,
    pub url: String,
}

impl LinkArea {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        self.rects
            .iter()
            .any(|r| x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3])
    }
}

/// An outline entry resolved to a page: normalized title and heading level.
#[derive(Clone, Debug)]
pub(super) struct OutlineEntry {
    pub key: String,
    pub level: u8,
}

/// Whitespace-collapsed, lowercased text used to match titles against lines.
pub(super) fn title_key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Accept `http`, `https`, `mailto` URIs without control characters.
pub(super) fn safe_uri(raw: &[u8]) -> Option<String> {
    if raw.len() > MAX_URI_BYTES {
        return None;
    }
    // PDF URIs are 7-bit ASCII; non-UTF-8 bytes are rejected outright.
    let s = std::str::from_utf8(raw).ok()?.trim();
    if s.is_empty() || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let (scheme, rest) = s.split_once(':')?;
    let ok = match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => rest.starts_with("//") && rest.len() > 2,
        "mailto" => !rest.is_empty(),
        _ => false,
    };
    ok.then(|| s.to_string())
}

fn area(space: &Space, nums: &[f64]) -> Option<[f64; 4]> {
    if nums.len() < 4 || !nums.iter().all(|v| v.is_finite()) {
        return None;
    }
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for p in nums.as_chunks::<2>().0 {
        let [x, y] = space.point(p[0], p[1]);
        b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
    }
    (b.iter().all(|v| v.is_finite()) && b[2] > b[0] && b[3] > b[1]).then_some(b)
}

fn numbers(a: &Array<'_>, clock: &Budget, cap: usize) -> Result<Vec<f64>, Error> {
    let mut out = Vec::new();
    for o in a.iter::<Object<'_>>() {
        if out.len() >= cap {
            break;
        }
        clock.add_nodes(1)?;
        out.push(o.into_f32().map_or(f64::NAN, f64::from));
    }
    Ok(out)
}

/// Link areas on one page, in `space` display coordinates.
pub(super) fn page_links(
    page: &Page<'_>,
    space: &Space,
    clock: &Budget,
) -> Result<Vec<LinkArea>, Error> {
    let mut out = Vec::new();
    let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") else {
        return Ok(out);
    };
    for annot in annots.iter::<Object<'_>>() {
        clock.check_time()?;
        clock.add_nodes(1)?;
        let Object::Dict(annot) = annot else {
            continue;
        };
        if super::font::name_of(annot.get::<Name<'_>>(b"Subtype")) != "Link" {
            continue;
        }
        let Some(action) = annot.get::<Dict<'_>>(b"A") else {
            continue;
        };
        if super::font::name_of(action.get::<Name<'_>>(b"S")) != "URI" {
            continue;
        }
        let Some(url) = action
            .get::<hayro_syntax::object::String<'_>>(b"URI")
            .and_then(|u| safe_uri(u.as_bytes()))
        else {
            continue;
        };
        let mut rects = Vec::new();
        if let Some(q) = annot.get::<Array<'_>>(b"QuadPoints") {
            // 8 numbers per quad; cap at 256 quads per annotation.
            let q = numbers(&q, clock, 8 * 256)?;
            if q.len() % 8 == 0 {
                for quad in q.as_chunks::<8>().0 {
                    if let Some(r) = area(space, quad) {
                        rects.push(r);
                    }
                }
            }
        }
        if rects.is_empty()
            && let Some(r) = annot.get::<Array<'_>>(b"Rect")
            && let Some(r) = area(space, &numbers(&r, clock, 4)?)
        {
            rects.push(r);
        }
        if !rects.is_empty() {
            out.push(LinkArea { rects, url });
        }
    }
    Ok(out)
}

struct Dests<'a> {
    /// PDF 1.1 `/Dests` dictionary (name keys).
    dict: Option<Dict<'a>>,
    /// PDF 1.2+ `/Names /Dests` name tree (string keys), flattened lazily.
    tree: Option<Dict<'a>>,
    flat: Option<HashMap<Vec<u8>, Object<'a>>>,
}

impl<'a> Dests<'a> {
    fn named(
        &mut self,
        key: &[u8],
        depth: usize,
        clock: &Budget,
    ) -> Result<Option<Object<'a>>, Error> {
        if let Some(d) = &self.dict
            && let Some(o) = d.get::<Object<'a>>(key)
        {
            return Ok(Some(o));
        }
        if self.flat.is_none() {
            let mut flat = HashMap::new();
            if let Some(root) = self.tree.clone() {
                let mut seen = HashSet::new();
                let mut stack = vec![(root, 0usize)];
                while let Some((node, d)) = stack.pop() {
                    clock.check_time()?;
                    clock.add_nodes(1)?;
                    if d > depth || node.obj_id().is_some_and(|id| !seen.insert(id)) {
                        continue;
                    }
                    if let Some(names) = node.get::<Array<'a>>(b"Names") {
                        let mut it = names.iter::<Object<'a>>();
                        while let (Some(k), Some(v)) = (it.next(), it.next()) {
                            clock.add_nodes(1)?;
                            if let Object::String(k) = k {
                                flat.entry(k.as_bytes().to_vec()).or_insert(v);
                            }
                        }
                    }
                    if let Some(kids) = node.get::<Array<'a>>(b"Kids") {
                        for kid in kids.iter::<Dict<'a>>() {
                            clock.add_nodes(1)?;
                            stack.push((kid, d + 1));
                        }
                    }
                }
            }
            self.flat = Some(flat);
        }
        Ok(self.flat.as_ref().and_then(|f| f.get(key)).cloned())
    }
}

/// Resolve an explicit or named destination to a page object id.
fn dest_page(
    dest: Object<'_>,
    dests: &mut Dests<'_>,
    depth: usize,
    clock: &Budget,
) -> Result<Option<ObjectIdentifier>, Error> {
    let mut dest = dest;
    // Named destination → array, or `<< /D [...] >>`; one indirection only.
    for _ in 0..2 {
        dest = match dest {
            Object::Array(a) => {
                return Ok(a.iter::<Object<'_>>().next().and_then(|p| match p {
                    Object::Dict(d) => d.obj_id(),
                    _ => None,
                }));
            }
            Object::Dict(d) => match d.get::<Object<'_>>(b"D") {
                Some(o) => o,
                None => return Ok(None),
            },
            Object::Name(n) => match dests.named(&n, depth, clock)? {
                Some(o) => o,
                None => return Ok(None),
            },
            Object::String(s) => match dests.named(s.as_bytes(), depth, clock)? {
                Some(o) => o,
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
    }
    Ok(match dest {
        Object::Array(a) => a.iter::<Object<'_>>().next().and_then(|p| match p {
            Object::Dict(d) => d.obj_id(),
            _ => None,
        }),
        _ => None,
    })
}

/// Outline entries grouped by 0-based page index.
pub(super) fn outline(
    pdf: &Pdf,
    pages: &HashMap<ObjectIdentifier, usize>,
    cfg: &MarkkitBuilder,
    clock: &Budget,
) -> Result<HashMap<usize, Vec<OutlineEntry>>, Error> {
    let mut out: HashMap<usize, Vec<OutlineEntry>> = HashMap::new();
    let xref = pdf.xref();
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Ok(out);
    };
    let Some(root) = catalog.get::<Dict<'_>>(b"Outlines") else {
        return Ok(out);
    };
    let depth = cfg.limits.nesting_depth();
    let mut dests = Dests {
        dict: catalog.get::<Dict<'_>>(b"Dests"),
        tree: catalog
            .get::<Dict<'_>>(b"Names")
            .and_then(|n| n.get::<Dict<'_>>(b"Dests")),
        flat: None,
    };
    let mut seen = HashSet::new();
    if let Some(id) = root.obj_id() {
        seen.insert(id);
    }
    // (first item of a sibling chain, its depth); siblings are walked in order.
    let mut stack = Vec::new();
    if let Some(first) = root.get::<Dict<'_>>(b"First") {
        stack.push((first, 1usize));
    }
    while let Some((first, level)) = stack.pop() {
        let mut item = Some(first);
        let mut children = Vec::new();
        while let Some(it) = item.take() {
            clock.check_time()?;
            clock.add_nodes(1)?;
            if it.obj_id().is_some_and(|id| !seen.insert(id)) {
                break;
            }
            let title = it
                .get::<hayro_syntax::object::String<'_>>(b"Title")
                .map(|t| pdf_text_string(t.as_bytes()))
                .unwrap_or_default();
            let dest = it.get::<Object<'_>>(b"Dest").or_else(|| {
                it.get::<Dict<'_>>(b"A")
                    .filter(|a| super::font::name_of(a.get::<Name<'_>>(b"S")) == "GoTo")
                    .and_then(|a| a.get::<Object<'_>>(b"D"))
            });
            let key = title_key(&title);
            if !key.is_empty()
                && key.chars().count() <= MAX_TITLE_CHARS
                && let Some(dest) = dest
                && let Some(page) = dest_page(dest, &mut dests, depth, clock)?
                && let Some(&idx) = pages.get(&page)
            {
                out.entry(idx).or_default().push(OutlineEntry {
                    key,
                    level: level.min(6) as u8,
                });
            }
            if level < depth
                && let Some(child) = it.get::<Dict<'_>>(b"First")
            {
                children.push((child, level + 1));
            }
            item = it.get::<Dict<'_>>(b"Next");
        }
        // Reverse so the first sibling's children are processed first; order
        // only affects which duplicate title wins, but keep it deterministic.
        stack.extend(children.into_iter().rev());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_allowlist() {
        assert_eq!(
            safe_uri(b"https://example.com/a?b=1").as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert!(safe_uri(b"HTTP://example.com").is_some());
        assert!(safe_uri(b"mailto:a@example.com").is_some());
        for bad in [
            &b"javascript:alert(1)"[..],
            b"JaVaScRiPt:alert(1)",
            b"file:///etc/passwd",
            b"data:text/html,x",
            b"/relative",
            b"#frag",
            b"http:",
            b"https://exa mple.com",
            b"https://example.com/\nx",
            b"",
            b"\xff\xfe",
        ] {
            assert_eq!(safe_uri(bad), None, "{bad:?}");
        }
        assert_eq!(safe_uri(&vec![b'a'; MAX_URI_BYTES + 1]), None);
    }

    #[test]
    fn title_keys_normalize_whitespace_and_case() {
        assert_eq!(title_key("  1.  Getting\tStarted "), "1. getting started");
    }
}
