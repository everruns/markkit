//! One-pass HTML tree builder for the common subset of HTML (`HtmlRenderer`
//! `streaming` / `auto`).
//!
//! Decisions (2026-12-31):
//! - Same output type as html5ever ([`Html`]), so `convert_dom`, metadata,
//!   readability and every limit downstream are shared and output cannot
//!   fork. Parity is checked by comparing trees (tests) and Markdown (fuzz
//!   target `html_renderer`).
//! - Scope: in-body content with implied `html`/`head`/`body`, the input
//!   fetchkit hands over after canonicalizing. It mirrors html5ever 0.40's
//!   "in body" rules for the tags it accepts (block elements closing `p` in
//!   button scope, `li`/`dd`/`dt` loops, headings, `pre`/`listing` LF, void
//!   elements, generic end tags stopping at special elements) and returns
//!   [`Unsupported`] for everything else, so `auto` re-parses with html5ever:
//!   doctype, comments, `<!`/`<?`, `\0`, document-structure and head
//!   elements, raw-text elements, forms, tables, select/option, ruby,
//!   svg/math, applet/marquee/object, `nobr`, `image`, malformed tags and
//!   attributes, and character references html5ever would decode with a
//!   parse error. `</body>` and `</html>` are no-ops (body is always in
//!   scope), `</br>` is `<br>`, a `</p>` without an open `p` an empty `p`.
//! - The list of active formatting elements is modelled as html5ever does it
//!   (markers at cells and templates, Noah's ark, reconstruction before text
//!   and the same start tags, the adoption agency algorithm for formatting
//!   end tags and `<a>` inside `<a>`). Misnested formatting is the most common
//!   parse error on raw pages. Bounds keep streaming linear: more than
//!   `MAX_FORMATTING` entries, a reconstruction that would push the stack
//!   past `2 * cap`, or an adoption that crosses SVG is unsupported.
//! - The nesting cap (`nesting::cap_nesting`) is replayed exactly on a shadow
//!   stack of tag names. When it would drop a tag the input is unsupported,
//!   so the tree always equals html5ever's tree of the capped input (which is
//!   the input itself while the cap is never reached). Cost stays linear:
//!   every stack walk is bounded by the cap (THREAT[T2c]).
//! - No allocation per text run when it needs no decoding; text merges into
//!   the previous text node like the html5ever sink does.

use html5ever::{LocalName, QualName, local_name, ns};

use super::nesting::script_end;

#[cfg(test)]
use super::dom::Node;
use super::dom::{Attr, Html, Kind as NodeKind, NodeId, Span, Tree};
use super::nesting::{RAW_TEXT, UNCOUNTED, VOID, one_of};

/// Why the streaming builder declined an input (`auto` then uses html5ever).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unsupported(pub(crate) String);

impl Unsupported {
    /// Add the byte offset of the markup or text that was declined.
    fn at(mut self, offset: usize) -> Self {
        if !self.0.contains(" at byte ") {
            self.0.push_str(&format!(" at byte {offset}"));
        }
        self
    }
}

type R<T = ()> = Result<T, Unsupported>;

fn unsupported<T>(what: impl Into<String>) -> R<T> {
    Err(Unsupported(what.into()))
}

const SPECIAL: u8 = 1;
const FORMATTING: u8 = 2;
/// Closed by "generate implied end tags" (`dd`, `dt`, `li`, `p` here).
const IMPLIED: u8 = 4;
const HEADING: u8 = 8;
/// Void, optional-end-tag or raw text: `cap_nesting` does not count it.
const UNCOUNTED_TAG: u8 = 16;
/// SVG element.
const FOREIGN: u8 = 32;
/// SVG `title`, `desc`, `foreignObject`: HTML rules for start tags there.
const INTEGRATION: u8 = 64;

/// Entries the list of active formatting elements may hold before the
/// input is unsupported (html5ever has no bound; real pages stay far below).
const MAX_FORMATTING: usize = 64;

/// An entry of the list of active formatting elements.
#[derive(Debug, Clone)]
enum Fmt {
    Marker,
    /// The element and its name; its attributes are the tree's (copies
    /// made by reconstruction share the same attribute run).
    El {
        id: NodeId,
        name: LocalName,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Rejected outright.
    Unsupported,
    /// Closes `p` in button scope, then inserted.
    Block,
    Heading,
    PreListing,
    Li,
    DdDt,
    Button,
    A,
    Formatting,
    Nobr,
    /// Void, reconstructs formatting (a no-op here).
    Void,
    /// `<image>`: an `<img>`.
    Image,
    Hr,
    Form,
    /// `option` / `optgroup`.
    Option,
    Svg,
    Select,
    Table,
    /// In-head void elements, inserted where they appear.
    HeadVoid,
    /// Raw text (`style`, `noframes`, `iframe`, `noembed`, `xmp`).
    RawText,
    /// Escapable raw text (`title`, `textarea`).
    Rcdata,
    Script,
    /// Ignored in body (table parts outside a table, `head`, `frame`).
    Ignored,
    Html,
    Body,
    Template,
    Ordinary,
}

/// Start-tag kind and stack flags of a lower-case tag name (html5ever 0.40
/// tag sets; `search` and `dialog` close `p` but are not special there).
fn classify(name: &str) -> (Kind, u8) {
    use Kind::*;
    match name {
        "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dir" | "div"
        | "dl" | "fieldset" | "figcaption" | "figure" | "footer" | "header" | "hgroup" | "main"
        | "menu" | "nav" | "ol" | "section" | "summary" | "ul" => (Block, SPECIAL),
        "dialog" | "search" => (Block, 0),
        "p" => (Block, SPECIAL | IMPLIED | UNCOUNTED_TAG),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => (Heading, SPECIAL | HEADING),
        "pre" | "listing" => (PreListing, SPECIAL),
        "li" => (Li, SPECIAL | IMPLIED | UNCOUNTED_TAG),
        "dd" | "dt" => (DdDt, SPECIAL | IMPLIED | UNCOUNTED_TAG),
        "button" => (Button, SPECIAL),
        "a" => (A, FORMATTING),
        "b" | "big" | "code" | "em" | "font" | "i" | "s" | "small" | "strike" | "strong" | "tt"
        | "u" => (Formatting, FORMATTING),
        "nobr" => (Nobr, FORMATTING),
        "area" | "br" | "embed" | "img" | "keygen" | "wbr" | "input" | "param" | "source"
        | "track" => (Void, SPECIAL | UNCOUNTED_TAG),
        "image" => (Image, UNCOUNTED_TAG),
        "hr" => (Hr, SPECIAL | UNCOUNTED_TAG),
        "form" => (Form, SPECIAL),
        "option" | "optgroup" => (Option, IMPLIED | UNCOUNTED_TAG),
        "select" => (Select, SPECIAL),
        "table" => (Table, SPECIAL),
        "base" | "basefont" | "bgsound" | "link" | "meta" => (HeadVoid, SPECIAL | UNCOUNTED_TAG),
        "style" | "noframes" | "iframe" | "noembed" | "xmp" => (RawText, SPECIAL | UNCOUNTED_TAG),
        "title" | "textarea" => (Rcdata, SPECIAL | UNCOUNTED_TAG),
        "script" => (Script, SPECIAL | UNCOUNTED_TAG),
        "caption" | "colgroup" | "head" => (Ignored, SPECIAL | UNCOUNTED_TAG),
        "col" | "frame" => (Ignored, SPECIAL | UNCOUNTED_TAG),
        "tbody" | "thead" | "tfoot" | "tr" | "td" | "th" => (Ignored, SPECIAL),
        "html" => (Html, UNCOUNTED_TAG),
        "body" => (Body, UNCOUNTED_TAG),
        "isindex" | "noscript" => (Ordinary, SPECIAL),
        // Templates, framesets, plaintext, markers (applet, marquee, object),
        // tables, select, ruby and foreign content.
        "svg" => (Svg, FOREIGN),
        "template" => (Template, SPECIAL),
        "frameset" | "plaintext" | "applet" | "marquee" | "object" | "rb" | "rtc" | "rp" | "rt"
        | "math" => (Unsupported, 0),
        _ => (Ordinary, 0),
    }
}

#[derive(Debug)]
struct Open {
    id: NodeId,
    name: LocalName,
    flags: u8,
    /// [`Scope::bits`] of `name`, computed once on push.
    bounds: u8,
}

impl Open {
    fn new(id: NodeId, name: LocalName, flags: u8) -> Self {
        let bounds = Scope::bits(&name);
        Open {
            id,
            name,
            flags,
            bounds,
        }
    }
}

#[derive(Clone, Copy)]
enum Scope {
    Default,
    Button,
    ListItem,
    Table,
}

impl Scope {
    /// One bit per scope that `name` bounds.
    fn bits(name: &LocalName) -> u8 {
        [Scope::Default, Scope::Button, Scope::ListItem, Scope::Table]
            .iter()
            .enumerate()
            .filter(|(_, s)| s.bounds(name))
            .fold(0, |b, (i, _)| b | (1 << i))
    }

    fn bit(self) -> u8 {
        1 << (self as u8)
    }

    /// Scope boundaries (html5ever 0.40 `html_default_scope` and friends;
    /// applet, marquee, object and foreign elements never are on the stack
    /// here).
    fn bounds(self, name: &LocalName) -> bool {
        // Atom compares: this runs for every open element on every scope check.
        match self {
            Scope::Table => matches!(
                *name,
                local_name!("html") | local_name!("table") | local_name!("template")
            ),
            _ => {
                matches!(
                    *name,
                    local_name!("html")
                        | local_name!("table")
                        | local_name!("td")
                        | local_name!("th")
                        | local_name!("caption")
                        | local_name!("select")
                        | local_name!("template")
                ) || match self {
                    Scope::Button => *name == local_name!("button"),
                    Scope::ListItem => *name == local_name!("ol") || *name == local_name!("ul"),
                    _ => false,
                }
            }
        }
    }
}

/// Insertion modes this builder models (html5ever names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    InHeadNoscript,
    AfterHead,
    InBody,
    InTable,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InCaption,
    /// "In template" (before the template's first ordinary start tag).
    InTemplate,
    AfterBody,
    AfterAfterBody,
}

/// Content model of an element whose content the tokenizer reads raw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Raw {
    /// RAWTEXT: no character references.
    Text,
    /// RCDATA: character references decoded.
    Rcdata,
    /// Script data (escapes after `<!--` are not modelled).
    Script,
}

struct Builder<'a> {
    src: &'a str,
    tree: Tree,
    mode: Mode,
    /// Stack of open elements.
    stack: Vec<Open>,
    /// The `form` element pointer.
    form: Option<NodeId>,
    /// Quirks mode: `None` when a doctype leaves it unknown here.
    quirks: Option<bool>,
    /// `cap_nesting`'s stack (counted start tags), replayed.
    shadow: Vec<LocalName>,
    /// `svg`/`math` names on `shadow` (`cap_nesting`'s `foreign`).
    shadow_foreign: usize,
    cap: usize,
    ignore_lf: bool,
    /// Open templates, innermost last: the template insertion mode and the
    /// contents fragment nodes go into while the template is current.
    templates: Vec<(Mode, NodeId)>,
    /// Element whose raw content follows the current tag.
    raw: Option<(NodeId, LocalName, Raw)>,
    /// The list of active formatting elements.
    afl: Vec<Fmt>,
    /// Scratch for decoded text.
    buf: String,
    /// Recently seen tag and attribute names.
    names: NameCache,
    /// Emptied attribute buffer reused by the next tag with attributes.
    spare: Vec<Attr>,
}

/// Direct-mapped cache of name atoms by a cheap byte hash. `LocalName::from`
/// hashes with SipHash for the static set and takes a global lock for
/// names outside it; a page repeats a few dozen names thousands of times.
/// Direct-mapped cache of tag and attribute names to atoms. Names up to 16
/// bytes are packed, lower-cased, into one `u128` key while scanning, so a
/// hit is one integer compare (no `lower` copy, no `memcmp`, no atom-table
/// hash). Longer names (`data-*` attributes) go to a second table keyed by
/// their lower-cased text.
/// Packed name key, atom and tag class.
type NameSlot = Option<(u128, LocalName, (Kind, u8))>;
/// Lower-cased long name, atom and tag class.
type LongSlot = Option<(Box<str>, LocalName, (Kind, u8))>;

struct NameCache(Vec<NameSlot>, Vec<LongSlot>);

impl NameCache {
    const SLOTS: usize = 512;
    const LONG_SLOTS: usize = 256;
    /// Longest name the long table keeps.
    const LONG_MAX: usize = 64;

    fn new() -> Self {
        NameCache(vec![None; Self::SLOTS], vec![None; Self::LONG_SLOTS])
    }

    /// [`NameCache::get_classified`] for names over 16 bytes.
    fn get_long(&mut self, raw: &str) -> (LocalName, (Kind, u8)) {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &c in raw.as_bytes() {
            h = (h ^ u64::from(c.to_ascii_lowercase())).wrapping_mul(0x0100_0000_01b3);
        }
        let slot = &mut self.1[(h >> 56) as usize % Self::LONG_SLOTS];
        if let Some((k, a, class)) = slot
            && k.eq_ignore_ascii_case(raw)
        {
            return (a.clone(), *class);
        }
        let key = lower(raw);
        let a = LocalName::from(&*key);
        let class = classify(&a);
        *slot = Some((key.into_owned().into_boxed_str(), a.clone(), class));
        (a, class)
    }

    /// Atom for `raw` (ASCII upper case folded, as the tokenizer does).
    #[cfg(test)]
    fn get(&mut self, raw: &str) -> LocalName {
        self.get_classified(raw, 0, raw.len()).0
    }

    /// Atom and [`classify`] result for the name `src[start..end]`, cached
    /// together. The name holds no NUL (the tokenizer refuses it), so the
    /// zero-padded bytes alone tell names of different lengths apart.
    fn get_classified(&mut self, src: &str, start: usize, end: usize) -> (LocalName, (Kind, u8)) {
        let raw = &src[start..end];
        let n = raw.len();
        let fresh = || {
            let a = LocalName::from(&*lower(raw));
            let class = classify(&a);
            (a, class)
        };
        if n > 16 && n <= Self::LONG_MAX {
            return self.get_long(raw);
        }
        if n == 0 || n > 16 {
            return fresh();
        }
        let key = name_key(src.as_bytes(), start, n);
        let h = ((key as u64) ^ ((key >> 64) as u64)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let slot = &mut self.0[(h >> 55) as usize % Self::SLOTS];
        if let Some((k, a, class)) = slot
            && *k == key
        {
            return (a.clone(), *class);
        }
        let (a, class) = fresh();
        *slot = Some((key, a.clone(), class));
        (a, class)
    }
}

/// The `n` (1..=16) bytes at `src[start..]`, ASCII lower-cased and
/// zero-padded into one integer: one 16-byte load when the input allows.
fn name_key(src: &[u8], start: usize, n: usize) -> u128 {
    let word = match src.get(start..start + 16) {
        Some(w) => u128::from_le_bytes(w.try_into().unwrap_or([0; 16])),
        None => {
            let mut buf = [0u8; 16];
            buf[..n].copy_from_slice(&src[start..start + n]);
            u128::from_le_bytes(buf)
        }
    };
    let word = if n == 16 {
        word
    } else {
        word & ((1u128 << (8 * n)) - 1)
    };
    u128::from(lower8(word as u64)) | (u128::from(lower8((word >> 64) as u64)) << 64)
}

/// ASCII lower case of eight bytes at once (other bytes unchanged).
fn lower8(x: u64) -> u64 {
    const HI: u64 = 0x8080_8080_8080_8080;
    let a = x | HI;
    // Per byte, the high bit survives `- 0x41` when the low seven bits are
    // at least `A`, and `- 0x5B` when they are past `Z`.
    let upper = (a - 0x4141_4141_4141_4141) & !(a - 0x5B5B_5B5B_5B5B_5B5B) & !x & HI;
    x | (upper >> 2)
}

/// Build the tree html5ever would build for `cap_nesting(html, cap)`, or say
/// why this input is outside the supported subset.
pub(crate) fn build(html: &str, cap: usize, capacity: usize) -> R<Html> {
    // Tendril offsets are u32; a larger input just copies each value.
    let mut b = Builder {
        src: html,
        // The tree owns a copy of the source: text and attribute values
        // that need no decoding are spans of it. Decoded values follow it in
        // the same string; the headroom keeps their first push from copying
        // the whole page.
        tree: Tree::with_source(capacity, {
            let mut text = String::with_capacity(html.len() + html.len() / 4 + 64);
            text.push_str(html);
            text
        }),
        mode: Mode::Initial,
        stack: Vec::with_capacity(32),
        form: None,
        quirks: Some(true),
        shadow: Vec::with_capacity(32),
        shadow_foreign: 0,
        cap,
        ignore_lf: false,
        templates: Vec::new(),
        raw: None,
        afl: Vec::new(),
        buf: String::new(),
        names: NameCache::new(),
        spare: Vec::new(),
    };
    b.run()?;
    Ok(Html::from_tree(b.tree))
}

fn is_ws(c: u8) -> bool {
    matches!(c, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')
}

// Byte classes for the tag scanner: one table load per byte instead of a
// chain of compares.
const C_WS: u8 = 1;
const C_SLASH: u8 = 2;
const C_GT: u8 = 4;
const C_EQ: u8 = 8;
const C_NUL: u8 = 16;
static CLASS: [u8; 256] = {
    let mut t = [0u8; 256];
    t[b'\t' as usize] = C_WS;
    t[b'\n' as usize] = C_WS;
    t[0x0C] = C_WS;
    t[b'\r' as usize] = C_WS;
    t[b' ' as usize] = C_WS;
    t[b'/' as usize] = C_SLASH;
    t[b'>' as usize] = C_GT;
    t[b'=' as usize] = C_EQ;
    t[0] = C_NUL;
    t
};

/// First index from `j` whose byte has a class in `stop`, or `b.len()`.
#[inline]
fn scan_until(b: &[u8], mut j: usize, stop: u8) -> usize {
    while let Some(&c) = b.get(j) {
        if CLASS[c as usize] & stop != 0 {
            break;
        }
        j += 1;
    }
    j
}

fn find_byte(b: &[u8], from: usize, c: u8) -> Option<usize> {
    memchr::memchr(c, b.get(from..)?).map(|p| from + p)
}

/// Whether `s` needs [`decode`] (character references, CR, NUL).
fn needs_decode(s: &str) -> bool {
    memchr::memchr3(b'&', b'\r', b'\0', s.as_bytes()).is_some()
}

/// Node arena size hint: about one element and one text node per tag
/// opener, clamped like `parser::node_estimate`.
pub(crate) fn node_estimate(html: &str, max: usize) -> usize {
    (memchr::memchr_iter(b'<', html.as_bytes()).count() * 2 + 8)
        .min(html.len() / 4)
        .min(max)
}

impl Builder<'_> {
    /// `s` as a span: of the source when `s` lies in it, else a copy in
    /// the value store (decoded text from the scratch buffer).
    fn share(&mut self, s: &str) -> Span {
        let base = self.src.as_ptr() as usize;
        let at = s.as_ptr() as usize;
        if at >= base && at + s.len() <= base + self.src.len() {
            return Tree::source_span(at - base, s);
        }
        self.tree.push_str(s)
    }

    fn run(&mut self) -> R {
        let src = self.src;
        let b = src.as_bytes();
        let mut text_start = 0;
        let mut i = 0;
        while let Some(lt) = find_byte(b, i, b'<') {
            let markup = match b.get(lt + 1) {
                Some(c) if c.is_ascii_alphabetic() => Markup::Start,
                Some(b'/') if b.get(lt + 2).is_some_and(u8::is_ascii_alphabetic) => Markup::End,
                // `</>` is dropped; `</` + anything else is a bogus comment
                // up to `>`; `</` at the end of input is text.
                Some(b'/') if b.get(lt + 2) == Some(&b'>') => Markup::EmptyEnd,
                Some(b'/') if lt + 2 < b.len() => Markup::Bogus,
                Some(b'!') => Markup::Declaration,
                Some(b'?') => Markup::Bogus,
                // `<` before anything else is text.
                _ => {
                    i = lt + 1;
                    continue;
                }
            };
            self.text(&src[text_start..lt])
                .map_err(|e| e.at(text_start))?;
            self.ignore_lf = false;
            i = self.markup(markup, lt).map_err(|e| e.at(lt))?;
            text_start = i;
        }
        self.text(&src[text_start..])
            .map_err(|e| e.at(text_start))?;
        if !self.templates.is_empty() {
            return unsupported("unclosed <template>").map_err(|e| e.at(src.len()));
        }
        self.ensure_body();
        Ok(())
    }

    /// Process the markup starting at `lt`; returns the index after it.
    fn markup(&mut self, markup: Markup, lt: usize) -> R<usize> {
        let b = self.src.as_bytes();
        Ok(match markup {
            Markup::Start => {
                let tag = self.tag(lt + 1)?;
                let end = tag.end;
                self.start_tag(tag)?;
                match self.raw.take() {
                    Some(raw) => self.raw_content(end, raw)?,
                    None => end,
                }
            }
            Markup::End => {
                let tag = self.tag(lt + 2)?;
                self.end_tag(&tag)?;
                tag.end
            }
            Markup::Declaration => self.declaration(lt)?,
            Markup::EmptyEnd => lt + 3,
            Markup::Bogus => {
                // `<?...>`: a bogus comment up to the next `>`.
                let end = find_byte(b, lt, b'>')
                    .ok_or_else(|| Unsupported("unterminated `<?`".into()))?;
                if memchr::memchr(b'\0', &b[lt..end]).is_some() {
                    return unsupported("NUL character");
                }
                self.comment();
                end + 1
            }
        })
    }

    /// `<!...` at `lt`: comment, doctype or bogus comment. Returns the end.
    fn declaration(&mut self, lt: usize) -> R<usize> {
        let b = self.src.as_bytes();
        let rest = &b[lt + 2..];
        let end = if rest.starts_with(b"--") {
            let body = lt + 4;
            if b[body..].starts_with(b">") || b[body..].starts_with(b"->") {
                return unsupported("abruptly closed comment");
            }
            let close = memchr::memmem::find(&b[body..], b"-->")
                .ok_or_else(|| Unsupported("unterminated comment".into()))?;
            let text = &b[body..body + close];
            if memchr::memmem::find(text, b"--!").is_some() || memchr::memchr(b'\0', text).is_some()
            {
                return unsupported("unusual comment");
            }
            self.comment();
            body + close + 3
        } else {
            let close =
                find_byte(b, lt, b'>').ok_or_else(|| Unsupported("unterminated `<!`".into()))?;
            let text = &b[lt + 2..close];
            if memchr::memchr(b'\0', text).is_some() {
                return unsupported("NUL character");
            }
            if text.len() >= 7 && text[..7].eq_ignore_ascii_case(b"doctype") {
                // Quoted public / system ids may hide a `>`; keep only the
                // plain shapes where the first `>` ends the doctype.
                let dq = memchr::memchr_iter(b'"', text).count();
                let sq = memchr::memchr_iter(b'\'', text).count();
                if !dq.is_multiple_of(2) || !sq.is_multiple_of(2) || (dq > 0 && sq > 0) {
                    return unsupported("unusual doctype");
                }
                if self.mode == Mode::Initial {
                    // `<!DOCTYPE html>` is no-quirks; other doctypes would
                    // need html5ever's public-id tables.
                    let plain = text[7..].trim_ascii().eq_ignore_ascii_case(b"html");
                    self.quirks = if plain { Some(false) } else { None };
                    let id = self.tree.orphan(NodeKind::Doctype);
                    self.tree.append(Tree::DOCUMENT, id);
                    self.mode = Mode::BeforeHtml;
                }
            } else if text.starts_with(b"[CDATA[") || text.starts_with(b"-") {
                return unsupported("CDATA or unusual comment");
            } else {
                self.comment();
            }
            close + 1
        };
        Ok(end)
    }

    /// Read the content of a raw-text element started by the tag ending at
    /// `from`, then its end tag. Returns the index after the end tag.
    fn raw_content(&mut self, from: usize, (id, name, kind): (NodeId, LocalName, Raw)) -> R<usize> {
        let src = self.src;
        let b = src.as_bytes();
        let n = name.len();
        // The first `</name` ends it (as for `cap_nesting`), and only if the
        // tokenizer agrees: followed by whitespace, `/` or `>`.
        let mut at = from;
        let mut close = loop {
            let p = memchr::memmem::find(&b[at..], b"</")
                .map(|p| at + p)
                .ok_or_else(|| Unsupported(format!("unterminated <{}>", &*name)))?;
            if b.len() > p + 2 + n && b[p + 2..p + 2 + n].eq_ignore_ascii_case(name.as_bytes()) {
                break p;
            }
            at = p + 2;
        };
        // A script holding `<!--` before that may run past it (the
        // tokenizer's escaped states); `cap_nesting` follows the same rule.
        if kind == Raw::Script && memchr::memmem::find(&b[from..close], b"<!--").is_some() {
            close =
                script_end(b, from).ok_or_else(|| Unsupported("unterminated <script>".into()))?;
        }
        if !matches!(
            b[close + 2 + n],
            b'\t' | b'\n' | b'\x0C' | b'\r' | b' ' | b'/' | b'>'
        ) {
            return unsupported(format!("unusual </{}", &*name));
        }
        let mut content = &src[from..close];
        if std::mem::take(&mut self.ignore_lf) {
            // `<textarea>`: drop one leading LF.
            if content.starts_with('&') {
                return unsupported("character reference right after <textarea>");
            }
            content = content
                .strip_prefix("\r\n")
                .or_else(|| content.strip_prefix(['\n', '\r']))
                .unwrap_or(content);
        }
        if !content.is_empty() {
            let mut buf = std::mem::take(&mut self.buf);
            buf.clear();
            let r = if kind == Raw::Rcdata {
                decode(content, false, &mut buf)
            } else if memchr::memchr(b'\0', content.as_bytes()).is_some() {
                unsupported("NUL character")
            } else if memchr::memchr(b'\r', content.as_bytes()).is_none() {
                // Nothing to normalize: share the source.
                let t = self.share(content);
                self.tree.append_text(id, t);
                self.buf = buf;
                return Ok(self.tag(close + 2)?.end);
            } else {
                normalize_newlines(content, &mut buf);
                Ok(())
            };
            if r.is_ok() {
                let t = self.share(&buf);
                self.tree.append_text(id, t);
            }
            self.buf = buf;
            r?;
        }
        let end_tag = self.tag(close + 2)?;
        Ok(end_tag.end)
    }

    // ---- tokenizer -------------------------------------------------------

    /// Parse a tag whose name starts at `start`; strict subset of the HTML
    /// tokenizer's tag states (anything that would be a parse error there is
    /// unsupported, except a self-closing flag on non-void elements).
    fn tag(&mut self, start: usize) -> R<Tag> {
        let src = self.src;
        let b = src.as_bytes();
        // `"`, `'`, `<`, `=` are part of the name (as the tokenizer).
        let mut j = scan_until(b, start, C_WS | C_SLASH | C_GT | C_NUL);
        if b.get(j) == Some(&0) {
            return unsupported("NUL in a tag name");
        }
        let (name, class) = self.names.get_classified(src, start, j);
        let mut attrs: Vec<Attr> = std::mem::take(&mut self.spare);
        let mut self_closing = false;
        loop {
            while b.get(j).is_some_and(|&c| CLASS[c as usize] == C_WS) {
                j += 1;
            }
            match b.get(j) {
                None => return unsupported("tag cut off by the end of input"),
                Some(b'>') => {
                    j += 1;
                    break;
                }
                Some(b'/') if b.get(j + 1) == Some(&b'>') => {
                    self_closing = true;
                    j += 2;
                    break;
                }
                // Stray `/`: a parse error, ignored.
                Some(b'/') => {
                    j += 1;
                    continue;
                }
                Some(_) => {}
            }
            let n0 = j;
            // A leading `=` starts the name (parse error).
            if b[j] == b'=' {
                j += 1;
            }
            // `"`, `'`, `<` are part of the name (as the tokenizer).
            j = scan_until(b, j, C_WS | C_SLASH | C_GT | C_EQ | C_NUL);
            if b.get(j) == Some(&0) {
                return unsupported("NUL in an attribute name");
            }
            let aname = &src[n0..j];
            while j < b.len() && is_ws(b[j]) {
                j += 1;
            }
            let mut value = Span::default();
            if b.get(j) == Some(&b'=') {
                j += 1;
                while j < b.len() && is_ws(b[j]) {
                    j += 1;
                }
                let raw = match b.get(j) {
                    None => return unsupported("tag cut off by the end of input"),
                    Some(&q @ (b'"' | b'\'')) => {
                        let Some(close) = find_byte(b, j + 1, q) else {
                            return unsupported("unterminated attribute value");
                        };
                        let raw = &src[j + 1..close];
                        j = close + 1;
                        // No space before the next attribute is a tolerated
                        // parse error; the next loop round reads it.
                        raw
                    }
                    // `name=>`: empty value, the tag ends.
                    Some(b'>') => "",
                    Some(_) => {
                        let v0 = j;
                        // `"`, `'`, `<`, `=`, `` ` `` are parse errors the
                        // tokenizer keeps in the value.
                        j = scan_until(b, j, C_WS | C_GT | C_NUL);
                        if b.get(j) == Some(&0) {
                            return unsupported("NUL in an unquoted value");
                        }
                        &src[v0..j]
                    }
                };
                value = if needs_decode(raw) {
                    let mut buf = std::mem::take(&mut self.buf);
                    buf.clear();
                    let r = decode(raw, true, &mut buf);
                    let t = self.tree.push_str(&buf);
                    self.buf = buf;
                    r?;
                    t
                } else if raw.is_empty() {
                    Span::default()
                } else {
                    Tree::source_span(raw.as_ptr() as usize - src.as_ptr() as usize, raw)
                };
            }
            let aname = self.names.get_classified(src, n0, n0 + aname.len()).0;
            // Duplicate attributes: the first one wins (atoms compare by id).
            if !attrs.iter().any(|a| a.local == aname) {
                attrs.push(Attr {
                    local: aname,
                    ns: 0,
                    value,
                });
            }
        }
        let before_gt = b[..j - 1].iter().rposition(|&c| !is_ws(c));
        if attrs.is_empty() {
            self.spare = std::mem::take(&mut attrs);
        }
        Ok(Tag {
            name,
            class,
            attrs,
            self_closing,
            cap_self_closing: before_gt.is_some_and(|p| b[p] == b'/'),
            end: j,
        })
    }

    // ---- text ------------------------------------------------------------

    fn text(&mut self, raw: &str) -> R {
        if raw.is_empty() {
            return Ok(());
        }
        let mut buf = std::mem::take(&mut self.buf);
        let r = self.text_with(raw, &mut buf);
        self.buf = buf;
        r
    }

    fn text_with(&mut self, raw: &str, buf: &mut String) -> R {
        let mut s = raw;
        if needs_decode(raw) {
            buf.clear();
            decode(raw, false, buf)?;
            s = buf;
        }
        loop {
            match self.mode {
                // Leading whitespace (decoded references included) is dropped.
                Mode::Initial | Mode::BeforeHtml | Mode::BeforeHead => {
                    s = s.trim_start_matches(HTML_WS);
                }
                // Leading whitespace is inserted into head / noscript / html.
                Mode::InHead | Mode::InHeadNoscript | Mode::AfterHead => {
                    let rest = s.trim_start_matches(HTML_WS);
                    let ws = &s[..s.len() - rest.len()];
                    if !ws.is_empty() {
                        let parent = self.target();
                        let t = self.share(ws);
                        self.tree.append_text(parent, t);
                    }
                    s = rest;
                }
                Mode::InBody | Mode::InCell | Mode::InCaption | Mode::InTemplate => break,
                // Table text: whitespace stays where it is; anything else
                // would be foster-parented.
                Mode::InTable | Mode::InTableBody | Mode::InRow | Mode::InColumnGroup => {
                    if !s.trim_start_matches(HTML_WS).is_empty() {
                        return unsupported("text directly inside a table");
                    }
                    let parent = self.target();
                    let t = self.share(s);
                    self.tree.append_text(parent, t);
                    return Ok(());
                }
                Mode::AfterBody | Mode::AfterAfterBody => {
                    if s.trim_start_matches(HTML_WS).is_empty() {
                        break;
                    }
                    self.mode = Mode::InBody;
                    continue;
                }
            }
            if s.is_empty() {
                return Ok(());
            }
            self.advance();
        }
        if std::mem::take(&mut self.ignore_lf)
            && let Some(rest) = s.strip_prefix('\n')
        {
            // html5ever drops it only from the first character token; a
            // decoded `&#10;` may arrive as a token of its own.
            if raw.starts_with('&') {
                return unsupported("character reference for LF right after <pre>");
            }
            s = rest;
        }
        if !s.is_empty() {
            self.reconstruct_for_text()?;
            let parent = self.target();
            let t = self.share(s);
            self.tree.append_text(parent, t);
        }
        Ok(())
    }

    // ---- tree construction -----------------------------------------------

    /// Where children of the current node go: a template's contents
    /// fragment when the current node is a template.
    fn target(&self) -> NodeId {
        let o = self.stack.last().expect("html is open");
        match self.templates.last() {
            Some(&(_, contents)) if o.name == local_name!("template") && o.flags & FOREIGN == 0 => {
                contents
            }
            _ => o.id,
        }
    }

    fn template_open(&self) -> bool {
        !self.templates.is_empty()
    }

    /// In-head rules for `<template>`: element, contents fragment, and the
    /// "in template" mode.
    fn open_template(&mut self, tag: Tag, flags: u8) {
        self.afl.push(Fmt::Marker);
        let id = self.insert(tag, flags, true);
        let contents = self.tree.orphan(NodeKind::Fragment);
        self.tree.append(id, contents);
        self.templates.push((Mode::InTemplate, contents));
        self.mode = Mode::InTemplate;
    }

    /// In-head rules for `</template>` with a template open.
    fn close_template(&mut self) {
        // Generate all implied end tags thoroughly.
        while let Some(o) = self.stack.last() {
            let table_part = matches!(
                &*o.name,
                "caption" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
            );
            if o.flags & IMPLIED == 0 && !table_part {
                break;
            }
            self.stack.pop();
        }
        // Pop through the template; formatting elements opened inside it
        // go with their marker.
        while let Some(o) = self.stack.pop() {
            if o.name == local_name!("template") && o.flags & FOREIGN == 0 {
                break;
            }
        }
        self.clear_formatting_to_marker();
        self.templates.pop();
        self.mode = self.reset_mode();
    }

    /// One "anything else" step of the modes before body: creates the
    /// implied `html`, `head` (then closes it) and `body`.
    fn advance(&mut self) {
        match self.mode {
            Mode::Initial => self.mode = Mode::BeforeHtml,
            Mode::BeforeHtml => self.open_html(Vec::new()),
            Mode::BeforeHead => self.open_head(Vec::new()),
            Mode::InHead => {
                self.stack.pop();
                self.mode = Mode::AfterHead;
            }
            Mode::InHeadNoscript => {
                self.stack.pop();
                self.mode = Mode::InHead;
            }
            Mode::AfterHead => self.open_body(Vec::new()),
            _ => {}
        }
    }

    fn ensure_body(&mut self) {
        while self.mode < Mode::InBody {
            self.advance();
        }
    }

    fn open_html(&mut self, attrs: Vec<Attr>) {
        let id = self.element(local_name!("html"), attrs);
        self.tree.append(Tree::DOCUMENT, id);
        self.stack.push(Open::new(id, local_name!("html"), SPECIAL));
        self.mode = Mode::BeforeHead;
    }

    fn open_head(&mut self, attrs: Vec<Attr>) {
        let tag = Tag::new(local_name!("head"), attrs);
        self.insert(tag, SPECIAL, true);
        self.mode = Mode::InHead;
    }

    fn open_body(&mut self, attrs: Vec<Attr>) {
        let tag = Tag::new(local_name!("body"), attrs);
        self.insert(tag, SPECIAL, true);
        self.mode = Mode::InBody;
    }

    fn comment(&mut self) {
        let parent = match self.mode {
            Mode::Initial | Mode::BeforeHtml | Mode::AfterAfterBody => Tree::DOCUMENT,
            Mode::AfterBody => self.stack[0].id,
            _ => self.target(),
        };
        let id = self.tree.orphan(NodeKind::Comment);
        self.tree.append(parent, id);
    }

    fn element(&mut self, name: LocalName, mut attrs: Vec<Attr>) -> NodeId {
        self.tree.orphan_element_from(name, Tree::HTML, &mut attrs)
    }

    fn insert(&mut self, mut tag: Tag, flags: u8, push: bool) -> NodeId {
        let parent = self.target();
        let name = tag.name.clone();
        let id = self
            .tree
            .orphan_element_from(tag.name, Tree::HTML, &mut tag.attrs);
        // Keep the (now empty) attribute buffer for the next tag.
        if tag.attrs.capacity() != 0 {
            self.spare = tag.attrs;
        }
        self.tree.append(parent, id);
        if push {
            self.stack.push(Open::new(id, name, flags));
        }
        id
    }

    /// Insert a raw-text element; `run` reads its content next.
    fn insert_raw(&mut self, tag: Tag, kind: Raw) {
        let name = tag.name.clone();
        let id = self.insert(tag, 0, false);
        self.raw = Some((id, name, kind));
    }

    fn in_scope(&self, scope: Scope, want: impl Fn(&Open) -> bool) -> bool {
        for o in self.stack.iter().rev() {
            if want(o) {
                return true;
            }
            if o.bounds & scope.bit() != 0 {
                return false;
            }
        }
        false
    }

    fn named_in_scope(&self, scope: Scope, name: &LocalName) -> bool {
        self.in_scope(scope, |o| o.name == *name)
    }

    /// Pop the current node (a formatting element stays in the list of
    /// active formatting elements and is reconstructed later).
    fn pop(&mut self) -> R<Open> {
        Ok(self.stack.pop().expect("html stays open"))
    }

    fn pop_until(&mut self, want: impl Fn(&Open) -> bool) -> R {
        loop {
            let o = self.pop()?;
            if want(&o) {
                return Ok(());
            }
        }
    }

    fn generate_implied_end_tags(&mut self, except: Option<&LocalName>) {
        while let Some(o) = self.stack.last() {
            if o.flags & IMPLIED == 0 || except.is_some_and(|e| o.name == *e) {
                return;
            }
            // Implied end tags are never formatting elements.
            self.stack.pop();
        }
    }

    fn close_p_in_button_scope(&mut self) -> R {
        let p = local_name!("p");
        if self.named_in_scope(Scope::Button, &p) {
            self.generate_implied_end_tags(Some(&p));
            self.pop_until(|o| o.name == p)?;
        }
        Ok(())
    }

    /// Replay `cap_nesting` for a start tag: unsupported if it would drop it.
    fn shadow_start(&mut self, tag: &Tag, flags: u8) -> R {
        let name = &tag.name;
        let raw = name.as_bytes();
        let is_foreign_name = matches!(*name, local_name!("svg") | local_name!("math"));
        let uncounted = if self.shadow_foreign > 0 {
            // Raw-text names count inside svg/math; `/>` makes anything void.
            one_of(raw, VOID) || one_of(raw, UNCOUNTED) || tag.cap_self_closing
        } else {
            debug_assert_eq!(
                flags & UNCOUNTED_TAG != 0,
                one_of(raw, VOID) || one_of(raw, UNCOUNTED) || one_of(raw, RAW_TEXT),
                "{name}"
            );
            flags & UNCOUNTED_TAG != 0 || (tag.cap_self_closing && is_foreign_name)
        };
        if uncounted {
            return Ok(());
        }
        // Table structure closes implicitly in `cap_nesting` too.
        let closes: &[&str] = match &**name {
            "tbody" | "thead" | "tfoot" => &["tbody", "thead", "tfoot", "tr", "td", "th"],
            "tr" => &["tr", "td", "th"],
            "td" | "th" => &["td", "th"],
            _ => &[],
        };
        while self.shadow.last().is_some_and(|n| closes.contains(&&**n)) {
            self.shadow.pop();
        }
        if self.shadow.len() >= self.cap {
            return unsupported("nesting deeper than max_nesting_depth");
        }
        self.shadow_foreign += usize::from(is_foreign_name);
        self.shadow.push(name.clone());
        Ok(())
    }

    fn shadow_end(&mut self, name: &LocalName) {
        if let Some(pos) = self.shadow.iter().rposition(|n| n == name) {
            let gone = self.shadow[pos..]
                .iter()
                .filter(|n| matches!(&***n, "svg" | "math"))
                .count();
            self.shadow_foreign -= gone;
            self.shadow.truncate(pos);
        }
    }

    // ---- foreign content (SVG) -------------------------------------------

    fn in_svg(&self) -> bool {
        self.stack.last().is_some_and(|o| o.flags & FOREIGN != 0)
    }

    /// Insert an SVG element (`svg` itself or a child of one) with
    /// html5ever's name and attribute adjustments.
    fn insert_svg(&mut self, tag: Tag) {
        let name = if tag.name == local_name!("svg") {
            tag.name.clone()
        } else {
            svg_tag_name(&tag.name).map_or_else(|| tag.name.clone(), LocalName::from)
        };
        let attrs = tag
            .attrs
            .into_iter()
            .map(|a| {
                let q = adjust_svg_attr(QualName::new(None, ns!(), a.local));
                Attr {
                    ns: self.tree.attr_ns_index(q.prefix, q.ns),
                    local: q.local,
                    value: a.value,
                }
            })
            .collect();
        let integration = matches!(&*name, "title" | "desc" | "foreignObject");
        let parent = self.target();
        let mut attrs = attrs;
        let id = self
            .tree
            .orphan_element_from(name.clone(), Tree::SVG, &mut attrs);
        self.tree.append(parent, id);
        if !tag.self_closing {
            let flags = FOREIGN | if integration { INTEGRATION } else { 0 };
            self.stack.push(Open::new(id, name, flags));
        }
    }

    fn svg_start_tag(&mut self, tag: Tag) -> R {
        if self
            .stack
            .last()
            .is_some_and(|o| o.flags & INTEGRATION != 0)
        {
            return unsupported("a tag inside svg title/desc/foreignObject");
        }
        let breakout = matches!(
            &*tag.name,
            "b" | "big"
                | "blockquote"
                | "body"
                | "br"
                | "center"
                | "code"
                | "dd"
                | "div"
                | "dl"
                | "dt"
                | "em"
                | "embed"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "head"
                | "hr"
                | "i"
                | "img"
                | "li"
                | "listing"
                | "menu"
                | "meta"
                | "nobr"
                | "ol"
                | "p"
                | "pre"
                | "ruby"
                | "s"
                | "small"
                | "span"
                | "strong"
                | "strike"
                | "sub"
                | "sup"
                | "table"
                | "tt"
                | "u"
                | "ul"
                | "var"
        ) || (tag.name == local_name!("font")
            && tag
                .attrs
                .iter()
                .any(|a| matches!(&*a.local, "color" | "face" | "size")));
        if breakout {
            return unsupported(format!("<{}> inside <svg>", &*tag.name));
        }
        self.shadow_start(&tag, 0)?;
        self.insert_svg(tag);
        Ok(())
    }

    /// End tag while the current node is SVG: close the nearest SVG element
    /// of that name (case-insensitively). Reaching an HTML element first
    /// hands the tag to the HTML rules (`Ok(false)`), which this builder
    /// models only when the SVG elements above carry no HTML meaning by name
    /// (its scope checks compare local names).
    fn svg_end_tag(&mut self, name: &LocalName) -> R<bool> {
        if matches!(*name, local_name!("p") | local_name!("br")) {
            return unsupported(format!("</{}> inside <svg>", &**name));
        }
        for idx in (1..self.stack.len()).rev() {
            let o = &self.stack[idx];
            if o.flags & FOREIGN == 0 {
                let plain = self.stack[idx + 1..].iter().all(|o| {
                    o.flags & INTEGRATION == 0
                        && (o.name == local_name!("svg")
                            || classify(&o.name) == (Kind::Ordinary, 0))
                        && !matches!(&*o.name, "desc" | "html")
                });
                if !plain {
                    return unsupported(format!("</{}> leaving <svg>", &**name));
                }
                return Ok(false);
            }
            if o.name.eq_ignore_ascii_case(name) {
                self.stack.truncate(idx);
                return Ok(true);
            }
        }
        Ok(true)
    }

    /// Start tags that end a cell (in-cell rules handle them first).
    fn cell_ends(&self, name: &LocalName) -> bool {
        self.mode == Mode::InCell
            && matches!(
                &**name,
                "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
            )
    }

    /// Pop until the current node is one of `names` (or html).
    fn clear_to(&mut self, names: &[&str]) -> R {
        while !self
            .stack
            .last()
            .is_some_and(|o| o.name == local_name!("html") || names.contains(&&*o.name))
        {
            self.pop()?;
        }
        Ok(())
    }

    /// Close the caption if it is in table scope (then the mode is "in
    /// table"); `false` when there is none and the token is ignored.
    fn close_caption(&mut self) -> R<bool> {
        if !self.named_in_scope(Scope::Table, &local_name!("caption")) {
            return Ok(false);
        }
        self.generate_implied_end_tags(None);
        self.pop_until(|o| o.name == local_name!("caption"))?;
        self.clear_formatting_to_marker();
        self.mode = Mode::InTable;
        Ok(true)
    }

    fn close_cell(&mut self) -> R {
        self.generate_implied_end_tags(None);
        self.pop_until(|o| matches!(&*o.name, "td" | "th"))?;
        self.clear_formatting_to_marker();
        self.mode = Mode::InRow;
        Ok(())
    }

    fn close_table(&mut self) -> R {
        if self.named_in_scope(Scope::Table, &local_name!("table")) {
            self.pop_until(|o| o.name == local_name!("table"))?;
            self.mode = self.reset_mode();
        }
        Ok(())
    }

    /// "Reset the insertion mode appropriately" for the stacks seen here.
    fn reset_mode(&self) -> Mode {
        for (i, o) in self.stack.iter().enumerate().rev() {
            match &*o.name {
                "td" | "th" if i > 0 => return Mode::InCell,
                "caption" => return Mode::InCaption,
                "tr" => return Mode::InRow,
                "tbody" | "thead" | "tfoot" => return Mode::InTableBody,
                "colgroup" => return Mode::InColumnGroup,
                "table" => return Mode::InTable,
                "template" if o.flags & FOREIGN == 0 => {
                    return self.templates.last().map_or(Mode::InBody, |t| t.0);
                }
                "head" if i > 0 => return Mode::InHead,
                "body" => return Mode::InBody,
                "html" => return Mode::AfterHead,
                _ => {}
            }
        }
        Mode::InBody
    }

    /// "In table" rules for other start tags: in-head elements and a few
    /// tolerated ones; anything else would be foster-parented.
    fn table_other_start(&mut self, tag: Tag, kind: Kind, flags: u8) -> R {
        match kind {
            Kind::Table => unsupported("<table> directly inside a table"),
            Kind::RawText if tag.name == local_name!("style") => {
                self.insert_raw(tag, Raw::Text);
                Ok(())
            }
            Kind::Script => {
                self.insert_raw(tag, Raw::Script);
                Ok(())
            }
            Kind::Void
                if tag.name == local_name!("input")
                    && tag.attrs.iter().any(|a| {
                        &*a.local == "type" && self.tree.str(a.value).eq_ignore_ascii_case("hidden")
                    }) =>
            {
                self.insert(tag, flags, false);
                Ok(())
            }
            Kind::Form => {
                if self.form.is_none() && !self.template_open() {
                    self.form = Some(self.insert(tag, flags, false));
                }
                Ok(())
            }
            Kind::Template => {
                self.open_template(tag, flags);
                Ok(())
            }
            _ => unsupported(format!("<{}> directly inside a table", &*tag.name)),
        }
    }

    fn start_tag(&mut self, tag: Tag) -> R {
        if self.in_svg() {
            return self.svg_start_tag(tag);
        }
        let (kind, flags) = tag.class;
        if kind == Kind::Unsupported {
            return unsupported(format!("<{}>", &*tag.name));
        }
        self.shadow_start(&tag, flags)?;
        loop {
            match self.mode {
                Mode::Initial => self.advance(),
                Mode::BeforeHtml if kind == Kind::Html => {
                    self.open_html(tag.attrs);
                    return Ok(());
                }
                Mode::BeforeHead if kind == Kind::Ignored && tag.name == local_name!("head") => {
                    self.open_head(tag.attrs);
                    return Ok(());
                }
                Mode::BeforeHtml | Mode::BeforeHead if kind != Kind::Html => self.advance(),
                Mode::InHead => match kind {
                    Kind::HeadVoid => {
                        self.insert(tag, flags, false);
                        return Ok(());
                    }
                    Kind::RawText if matches!(&*tag.name, "style" | "noframes") => {
                        self.insert_raw(tag, Raw::Text);
                        return Ok(());
                    }
                    Kind::Rcdata if tag.name == local_name!("title") => {
                        self.insert_raw(tag, Raw::Rcdata);
                        return Ok(());
                    }
                    Kind::Script => {
                        self.insert_raw(tag, Raw::Script);
                        return Ok(());
                    }
                    // Scripting is off: markup inside, head rules.
                    Kind::Ordinary if tag.name == local_name!("noscript") => {
                        self.insert(tag, flags, true);
                        self.mode = Mode::InHeadNoscript;
                        return Ok(());
                    }
                    Kind::Ignored if tag.name == local_name!("head") => return Ok(()),
                    Kind::Template => {
                        self.open_template(tag, flags);
                        return Ok(());
                    }
                    Kind::Html => break,
                    _ => self.advance(),
                },
                Mode::InHeadNoscript => match &*tag.name {
                    "basefont" | "bgsound" | "link" | "meta" => {
                        self.insert(tag, flags, false);
                        return Ok(());
                    }
                    "style" | "noframes" => {
                        self.insert_raw(tag, Raw::Text);
                        return Ok(());
                    }
                    "head" | "noscript" => return Ok(()),
                    "html" => break,
                    _ => self.advance(),
                },
                Mode::AfterHead => match kind {
                    Kind::Body => {
                        self.open_body(tag.attrs);
                        return Ok(());
                    }
                    Kind::HeadVoid | Kind::Script | Kind::Template => {
                        return unsupported(format!("<{}> after </head>", &*tag.name));
                    }
                    Kind::RawText | Kind::Rcdata
                        if matches!(&*tag.name, "style" | "noframes" | "title") =>
                    {
                        return unsupported(format!("<{}> after </head>", &*tag.name));
                    }
                    Kind::Ignored if tag.name == local_name!("head") => return Ok(()),
                    Kind::Html => break,
                    _ => self.advance(),
                },
                Mode::InBody | Mode::InCell if !self.cell_ends(&tag.name) => break,
                Mode::InBody => break,
                Mode::InCell => {
                    if !self.in_scope(Scope::Table, |o| matches!(&*o.name, "td" | "th")) {
                        return Ok(());
                    }
                    self.close_cell()?;
                }
                Mode::InCaption => {
                    if !matches!(
                        &*tag.name,
                        "caption"
                            | "col"
                            | "colgroup"
                            | "tbody"
                            | "td"
                            | "tfoot"
                            | "th"
                            | "thead"
                            | "tr"
                    ) {
                        break;
                    }
                    if !self.close_caption()? {
                        return Ok(());
                    }
                }
                Mode::InTable => match &*tag.name {
                    "caption" => {
                        self.clear_to(&["table"])?;
                        self.afl.push(Fmt::Marker);
                        self.insert(tag, flags, true);
                        self.mode = Mode::InCaption;
                        return Ok(());
                    }
                    "colgroup" => {
                        self.clear_to(&["table"])?;
                        self.insert(tag, flags, true);
                        self.mode = Mode::InColumnGroup;
                        return Ok(());
                    }
                    "col" => {
                        self.clear_to(&["table"])?;
                        let colgroup = Tag::new(local_name!("colgroup"), Vec::new());
                        self.insert(colgroup, SPECIAL, true);
                        self.mode = Mode::InColumnGroup;
                    }
                    "tbody" | "thead" | "tfoot" => {
                        self.clear_to(&["table"])?;
                        self.insert(tag, flags, true);
                        self.mode = Mode::InTableBody;
                        return Ok(());
                    }
                    "td" | "th" | "tr" => {
                        self.clear_to(&["table"])?;
                        let tbody = Tag::new(local_name!("tbody"), Vec::new());
                        self.insert(tbody, SPECIAL, true);
                        self.mode = Mode::InTableBody;
                    }
                    _ => return self.table_other_start(tag, kind, flags),
                },
                Mode::InColumnGroup => match kind {
                    Kind::Html => break,
                    Kind::Template => return unsupported("<template> in a column group"),
                    _ if tag.name == local_name!("col") => {
                        self.insert(tag, flags, false);
                        return Ok(());
                    }
                    _ if self
                        .stack
                        .last()
                        .is_some_and(|o| o.name == local_name!("colgroup")) =>
                    {
                        self.stack.pop();
                        self.mode = Mode::InTable;
                    }
                    _ => return Ok(()),
                },
                Mode::InTableBody => match &*tag.name {
                    "tr" => {
                        self.clear_to(&["tbody", "thead", "tfoot"])?;
                        self.insert(tag, flags, true);
                        self.mode = Mode::InRow;
                        return Ok(());
                    }
                    "td" | "th" => {
                        self.clear_to(&["tbody", "thead", "tfoot"])?;
                        let tr = Tag::new(local_name!("tr"), Vec::new());
                        self.insert(tr, SPECIAL, true);
                        self.mode = Mode::InRow;
                    }
                    "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                        if !self.in_scope(Scope::Table, |o| {
                            matches!(&*o.name, "table" | "tbody" | "tfoot")
                        }) {
                            return Ok(());
                        }
                        self.clear_to(&["tbody", "thead", "tfoot"])?;
                        self.pop()?;
                        self.mode = Mode::InTable;
                    }
                    _ => return self.table_other_start(tag, kind, flags),
                },
                Mode::InRow => match &*tag.name {
                    "td" | "th" => {
                        self.clear_to(&["tr"])?;
                        self.insert(tag, flags, true);
                        self.mode = Mode::InCell;
                        self.afl.push(Fmt::Marker);
                        return Ok(());
                    }
                    "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr" => {
                        if !self.named_in_scope(Scope::Table, &local_name!("tr")) {
                            return Ok(());
                        }
                        self.clear_to(&["tr"])?;
                        self.pop()?;
                        self.mode = Mode::InTableBody;
                    }
                    _ => return self.table_other_start(tag, kind, flags),
                },
                Mode::InTemplate => match &*tag.name {
                    // In-head elements: in body they get the same treatment.
                    "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                    | "style" | "template" | "title" => break,
                    "caption" | "colgroup" | "col" | "tbody" | "tfoot" | "thead" | "tr" | "td"
                    | "th" => return unsupported(format!("<{}> inside <template>", &*tag.name)),
                    _ => {
                        if let Some(t) = self.templates.last_mut() {
                            t.0 = Mode::InBody;
                        }
                        self.mode = Mode::InBody;
                        break;
                    }
                },
                Mode::AfterBody | Mode::AfterAfterBody => {
                    if kind != Kind::Html {
                        self.mode = Mode::InBody;
                    }
                    break;
                }
                // `<html>` before body: in-body rules, html exists.
                Mode::BeforeHtml | Mode::BeforeHead => break,
            }
        }
        self.in_body_start(tag, kind, flags)
    }

    fn in_body_start(&mut self, tag: Tag, kind: Kind, flags: u8) -> R {
        match kind {
            Kind::Unsupported => unreachable!(),
            Kind::Html | Kind::Body if self.template_open() => {}
            Kind::Html => {
                let html = self.stack[0].id;
                self.tree.add_attrs_if_missing(html, tag.attrs);
            }
            Kind::Template => self.open_template(tag, flags),
            Kind::Body => {
                // The second open element is body once body exists.
                if let Some(body) = self.stack.get(1).filter(|o| o.name == local_name!("body")) {
                    let body = body.id;
                    self.tree.add_attrs_if_missing(body, tag.attrs);
                } else {
                    return unsupported("<body> before body");
                }
            }
            Kind::Block => {
                self.close_p_in_button_scope()?;
                self.insert(tag, flags, true);
            }
            Kind::Heading => {
                self.close_p_in_button_scope()?;
                if self.stack.last().is_some_and(|o| o.flags & HEADING != 0) {
                    self.pop()?;
                }
                self.insert(tag, flags, true);
            }
            Kind::PreListing => {
                self.close_p_in_button_scope()?;
                self.insert(tag, flags, true);
                self.ignore_lf = true;
            }
            Kind::Form if self.template_open() => {
                // Inside a template the form pointer is left alone.
                self.close_p_in_button_scope()?;
                self.insert(tag, flags, true);
            }
            Kind::Form => {
                if self.form.is_none() {
                    self.close_p_in_button_scope()?;
                    self.form = Some(self.insert(tag, flags, true));
                }
            }
            Kind::Li | Kind::DdDt => {
                let closes = |n: &LocalName| match kind {
                    Kind::Li => *n == local_name!("li"),
                    _ => *n == local_name!("dd") || *n == local_name!("dt"),
                };
                let mut to_close = None;
                for o in self.stack.iter().rev() {
                    if closes(&o.name) {
                        to_close = Some(o.name.clone());
                        break;
                    }
                    let skip = o.name == local_name!("address")
                        || o.name == local_name!("div")
                        || o.name == local_name!("p");
                    if o.flags & SPECIAL != 0 && !skip {
                        break;
                    }
                }
                if let Some(name) = to_close {
                    self.generate_implied_end_tags(Some(&name));
                    self.pop_until(|o| o.name == name)?;
                }
                self.close_p_in_button_scope()?;
                self.insert(tag, flags, true);
            }
            Kind::Button => {
                let button = local_name!("button");
                if self.named_in_scope(Scope::Default, &button) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(|o| o.name == button)?;
                }
                self.reconstruct()?;
                self.insert(tag, flags, true);
            }
            Kind::A => {
                // `<a>` inside `<a>`: the adoption agency closes the old one.
                let old = self.formatting_after_marker(|n| *n == local_name!("a"));
                if let Some(old) = old {
                    self.adoption_agency(&local_name!("a"))?;
                    self.afl
                        .retain(|e| !matches!(e, Fmt::El { id, .. } if *id == old));
                    if let Some(pos) = self.stack.iter().rposition(|o| o.id == old) {
                        self.stack.remove(pos);
                    }
                }
                self.reconstruct()?;
                self.insert_formatting(tag, flags)?;
            }
            Kind::Formatting => {
                self.reconstruct()?;
                self.insert_formatting(tag, flags)?;
            }
            Kind::Nobr => {
                self.reconstruct()?;
                if self.named_in_scope(Scope::Default, &tag.name) {
                    self.adoption_agency(&tag.name)?;
                    self.reconstruct()?;
                }
                self.insert_formatting(tag, flags)?;
            }
            Kind::Void | Kind::HeadVoid => {
                let select = local_name!("select");
                if tag.name == local_name!("input") && self.named_in_scope(Scope::Default, &select)
                {
                    self.pop_until(|o| o.name == select)?;
                }
                if kind == Kind::Void
                    && matches!(
                        &*tag.name,
                        "area" | "br" | "embed" | "img" | "keygen" | "wbr" | "input"
                    )
                {
                    self.reconstruct()?;
                }
                self.insert(tag, flags, false);
            }
            Kind::Image => {
                self.reconstruct()?;
                let img = Tag::new(local_name!("img"), tag.attrs);
                self.insert(img, SPECIAL, false);
            }
            Kind::Hr => {
                self.close_p_in_button_scope()?;
                if self.named_in_scope(Scope::Default, &local_name!("select")) {
                    self.generate_implied_end_tags(None);
                }
                self.insert(tag, flags, false);
            }
            Kind::Option => {
                let select = local_name!("select");
                if self.named_in_scope(Scope::Default, &select) {
                    if tag.name == local_name!("option") {
                        self.generate_implied_end_tags(Some(&local_name!("optgroup")));
                    } else {
                        self.generate_implied_end_tags(None);
                    }
                } else if self
                    .stack
                    .last()
                    .is_some_and(|o| o.name == local_name!("option"))
                {
                    self.pop()?;
                }
                self.reconstruct()?;
                self.insert(tag, flags, true);
            }
            Kind::Select => {
                let select = local_name!("select");
                if self.named_in_scope(Scope::Default, &select) {
                    // Nested select: closes the open one.
                    self.pop_until(|o| o.name == select)?;
                } else {
                    self.reconstruct()?;
                    self.insert(tag, flags, true);
                }
            }
            Kind::Table => {
                let p_open = self.named_in_scope(Scope::Button, &local_name!("p"));
                match self.quirks {
                    Some(true) => {}
                    Some(false) => self.close_p_in_button_scope()?,
                    None if p_open => return unsupported("<table> after <p> with this doctype"),
                    None => {}
                }
                self.insert(tag, flags, true);
                self.mode = Mode::InTable;
            }
            Kind::RawText => {
                if tag.name == local_name!("xmp") {
                    self.close_p_in_button_scope()?;
                    self.reconstruct()?;
                }
                self.insert_raw(tag, Raw::Text);
            }
            Kind::Rcdata => {
                if tag.name == local_name!("textarea") {
                    self.ignore_lf = true;
                }
                self.insert_raw(tag, Raw::Rcdata);
            }
            Kind::Script => self.insert_raw(tag, Raw::Script),
            Kind::Ignored => {}
            Kind::Svg => {
                self.reconstruct()?;
                self.insert_svg(tag);
            }
            Kind::Ordinary => {
                self.reconstruct()?;
                self.insert(tag, flags, true);
            }
        }
        Ok(())
    }

    fn end_tag(&mut self, tag: &Tag) -> R {
        let name = &tag.name;
        // `cap_nesting` sees every end tag, whatever the mode.
        self.shadow_end(name);
        if self.in_svg() && self.svg_end_tag(name)? {
            return Ok(());
        }
        if self.in_svg() && matches!(*name, local_name!("body") | local_name!("html")) {
            // After it html5ever still routes tokens to the open SVG
            // element (foreign content wins over "after body").
            return unsupported(format!("</{}> inside <svg>", &**name));
        }
        if *name == local_name!("template") {
            // In-head rules, reached from every mode this builder models.
            if !self.template_open() {
                return unsupported("</template> without an open template");
            }
            self.close_template();
            return Ok(());
        }
        loop {
            let boundary = matches!(
                *name,
                local_name!("head") | local_name!("body") | local_name!("html") | local_name!("br")
            );
            match self.mode {
                Mode::Initial => self.advance(),
                // After head, `</head>` is ignored like any other end tag.
                Mode::AfterHead if *name == local_name!("head") => return Ok(()),
                Mode::BeforeHtml | Mode::BeforeHead | Mode::AfterHead if boundary => self.advance(),
                Mode::BeforeHtml | Mode::BeforeHead | Mode::AfterHead => return Ok(()),
                Mode::InHead if *name == local_name!("head") => {
                    self.stack.pop();
                    self.mode = Mode::AfterHead;
                    return Ok(());
                }
                Mode::InHead if boundary => self.advance(),
                Mode::InHead => return Ok(()),
                Mode::InHeadNoscript if *name == local_name!("noscript") => {
                    self.stack.pop();
                    self.mode = Mode::InHead;
                    return Ok(());
                }
                Mode::InHeadNoscript if *name == local_name!("br") => self.advance(),
                Mode::InHeadNoscript => return Ok(()),
                Mode::InBody => break,
                // Other end tags before the template's first start tag.
                Mode::InTemplate => return Ok(()),
                Mode::InTable => match &**name {
                    "table" => return self.close_table(),
                    "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot"
                    | "th" | "thead" | "tr" => return Ok(()),
                    _ => return unsupported(format!("</{}> inside a table", &**name)),
                },
                Mode::InColumnGroup => match &**name {
                    "col" => return Ok(()),
                    _ if self
                        .stack
                        .last()
                        .is_some_and(|o| o.name == local_name!("colgroup")) =>
                    {
                        self.stack.pop();
                        self.mode = Mode::InTable;
                        if *name == local_name!("colgroup") {
                            return Ok(());
                        }
                    }
                    _ => return Ok(()),
                },
                Mode::InTableBody => match &**name {
                    "tbody" | "tfoot" | "thead" => {
                        if self.named_in_scope(Scope::Table, name) {
                            self.clear_to(&["tbody", "thead", "tfoot"])?;
                            self.pop()?;
                            self.mode = Mode::InTable;
                        }
                        return Ok(());
                    }
                    "table" => {
                        if !self.in_scope(Scope::Table, |o| {
                            matches!(&*o.name, "table" | "tbody" | "tfoot")
                        }) {
                            return Ok(());
                        }
                        self.clear_to(&["tbody", "thead", "tfoot"])?;
                        self.pop()?;
                        self.mode = Mode::InTable;
                    }
                    "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" | "tr" => {
                        return Ok(());
                    }
                    _ => return unsupported(format!("</{}> inside a table", &**name)),
                },
                Mode::InRow => match &**name {
                    "tr" | "table" | "tbody" | "tfoot" | "thead" => {
                        if matches!(
                            *name,
                            local_name!("tbody") | local_name!("tfoot") | local_name!("thead")
                        ) && !self.named_in_scope(Scope::Table, name)
                        {
                            return Ok(());
                        }
                        if !self.named_in_scope(Scope::Table, &local_name!("tr")) {
                            return Ok(());
                        }
                        self.clear_to(&["tr"])?;
                        self.pop()?;
                        self.mode = Mode::InTableBody;
                        if *name == local_name!("tr") {
                            return Ok(());
                        }
                    }
                    "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" => {
                        return Ok(());
                    }
                    _ => return unsupported(format!("</{}> inside a table", &**name)),
                },
                Mode::InCaption => match &**name {
                    "caption" => {
                        self.close_caption()?;
                        return Ok(());
                    }
                    "table" => {
                        if !self.close_caption()? {
                            return Ok(());
                        }
                    }
                    "body" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot" | "th"
                    | "thead" | "tr" => return Ok(()),
                    _ => break,
                },
                Mode::InCell => match &**name {
                    "td" | "th" => {
                        if self.named_in_scope(Scope::Table, name) {
                            self.generate_implied_end_tags(None);
                            self.pop_until(|o| o.name == *name)?;
                            self.clear_formatting_to_marker();
                            self.mode = Mode::InRow;
                        }
                        return Ok(());
                    }
                    "body" | "caption" | "col" | "colgroup" | "html" => return Ok(()),
                    "table" | "tbody" | "tfoot" | "thead" | "tr" => {
                        if !self.named_in_scope(Scope::Table, name) {
                            return Ok(());
                        }
                        self.close_cell()?;
                    }
                    _ => break,
                },
                Mode::AfterBody if *name == local_name!("html") => {
                    self.mode = Mode::AfterAfterBody;
                    return Ok(());
                }
                Mode::AfterBody | Mode::AfterAfterBody => self.mode = Mode::InBody,
            }
        }
        self.in_body_end(tag)
    }

    fn in_body_end(&mut self, tag: &Tag) -> R {
        let name = &tag.name;
        match &**name {
            // Inside a template `body` is out of scope: ignored.
            "body" | "html" if self.template_open() => Ok(()),
            // `select` bounds the default scope: `body` is out of scope
            // while one is open, and the end tag is ignored.
            "body" | "html" if !self.named_in_scope(Scope::Default, &local_name!("body")) => Ok(()),
            "body" => {
                self.mode = Mode::AfterBody;
                Ok(())
            }
            "html" => {
                self.mode = Mode::AfterAfterBody;
                Ok(())
            }
            // `</br>` is `<br>`.
            "br" => {
                self.reconstruct()?;
                self.insert(Tag::new(local_name!("br"), Vec::new()), SPECIAL, false);
                Ok(())
            }
            "form" if self.template_open() => {
                let form = local_name!("form");
                if self.named_in_scope(Scope::Default, &form) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(|o| o.name == form)?;
                }
                Ok(())
            }
            "form" => {
                let Some(form) = self.form.take() else {
                    return Ok(());
                };
                if !self.in_scope(Scope::Default, |o| o.id == form) {
                    return Ok(());
                }
                self.generate_implied_end_tags(None);
                // Removed from wherever it is on the stack; nodes above stay.
                let pos = self
                    .stack
                    .iter()
                    .rposition(|o| o.id == form)
                    .expect("in scope");
                self.stack.remove(pos);
                Ok(())
            }
            "applet" | "marquee" | "object" => unsupported(format!("</{}>", &**name)),
            "address" | "article" | "aside" | "blockquote" | "button" | "center" | "details"
            | "dialog" | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer"
            | "header" | "hgroup" | "listing" | "main" | "menu" | "nav" | "ol" | "pre"
            | "search" | "section" | "select" | "summary" | "ul" => {
                if self.named_in_scope(Scope::Default, name) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(|o| o.name == *name)?;
                }
                Ok(())
            }
            "p" => {
                if !self.named_in_scope(Scope::Button, name) {
                    // A phantom `<p>`, closed right away: an empty element.
                    let p = Tag::new(local_name!("p"), Vec::new());
                    self.insert(p, SPECIAL | IMPLIED, false);
                    return Ok(());
                }
                self.generate_implied_end_tags(Some(name));
                self.pop_until(|o| o.name == *name)
            }
            "li" | "dd" | "dt" => {
                let scope = if *name == local_name!("li") {
                    Scope::ListItem
                } else {
                    Scope::Default
                };
                if self.named_in_scope(scope, name) {
                    self.generate_implied_end_tags(Some(name));
                    self.pop_until(|o| o.name == *name)?;
                }
                Ok(())
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if self.in_scope(Scope::Default, |o| o.flags & HEADING != 0) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(|o| o.flags & HEADING != 0)?;
                }
                Ok(())
            }
            "a" | "b" | "big" | "code" | "em" | "font" | "i" | "nobr" | "s" | "small"
            | "strike" | "strong" | "tt" | "u" => self.adoption_agency(name),
            _ => self.any_other_end_tag(name),
        }
    }

    /// In-body "any other end tag".
    fn any_other_end_tag(&mut self, name: &LocalName) -> R {
        for idx in (0..self.stack.len()).rev() {
            let o = &self.stack[idx];
            if o.name == *name {
                self.generate_implied_end_tags(Some(name));
                self.stack.truncate(idx);
                return Ok(());
            }
            if o.flags & SPECIAL != 0 {
                return Ok(());
            }
        }
        Ok(())
    }

    // ---- active formatting elements --------------------------------------

    fn is_open(&self, id: NodeId) -> bool {
        self.stack.iter().rev().any(|o| o.id == id)
    }

    fn is_marker_or_open(&self, e: &Fmt) -> bool {
        match e {
            Fmt::Marker => true,
            Fmt::El { id, .. } => self.is_open(*id),
        }
    }

    /// The last entry after the last marker whose name passes `want`.
    fn formatting_after_marker(&self, want: impl Fn(&LocalName) -> bool) -> Option<NodeId> {
        for e in self.afl.iter().rev() {
            match e {
                Fmt::Marker => return None,
                Fmt::El { id, name, .. } if want(name) => return Some(*id),
                Fmt::El { .. } => {}
            }
        }
        None
    }

    fn clear_formatting_to_marker(&mut self) {
        while let Some(e) = self.afl.pop() {
            if matches!(e, Fmt::Marker) {
                break;
            }
        }
    }

    /// Text in body: reconstruct, except in SVG outside an integration
    /// point (foreign content), where html5ever does not.
    fn reconstruct_for_text(&mut self) -> R {
        match self.stack.last() {
            Some(o) if o.flags & FOREIGN != 0 && o.flags & INTEGRATION == 0 => Ok(()),
            Some(o) if o.flags & INTEGRATION != 0 => {
                if self.afl.last().is_some_and(|e| !self.is_marker_or_open(e)) {
                    return unsupported("formatting reopened inside svg title/desc/foreignObject");
                }
                Ok(())
            }
            _ => self.reconstruct(),
        }
    }

    /// "Reconstruct the active formatting elements".
    fn reconstruct(&mut self) -> R {
        let Some(last) = self.afl.last() else {
            return Ok(());
        };
        if self.is_marker_or_open(last) {
            return Ok(());
        }
        let mut i = self.afl.len() - 1;
        while i > 0 {
            i -= 1;
            if self.is_marker_or_open(&self.afl[i]) {
                i += 1;
                break;
            }
        }
        if self.stack.len() + (self.afl.len() - i) > 2 * self.cap.max(32) {
            return unsupported("formatting reconstruction past the nesting cap");
        }
        for k in i..self.afl.len() {
            let Fmt::El { id: old, name } = &self.afl[k] else {
                unreachable!("markers stop the rewind");
            };
            let (old, name) = (*old, name.clone());
            let parent = self.target();
            let id = self.tree.clone_element(old);
            self.tree.append(parent, id);
            self.stack.push(Open::new(id, name, FORMATTING));
            if let Fmt::El { id: slot, .. } = &mut self.afl[k] {
                *slot = id;
            }
        }
        Ok(())
    }

    /// Insert a formatting element and push it on the list (Noah's ark:
    /// at most three equal ones after the last marker).
    fn insert_formatting(&mut self, tag: Tag, flags: u8) -> R {
        let tree = &self.tree;
        // Sorted attributes, built only once a candidate has the same name
        // and attribute count (most formatting tags have no twin).
        let mut sorted: Option<Vec<(&str, &str)>> = None;
        let mut first = None;
        let mut matches = 0;
        for (i, e) in self.afl.iter().enumerate().rev() {
            let Fmt::El { id, name } = e else {
                break;
            };
            let attrs = tree.attrs_of(*id);
            if *name != tag.name || attrs.len() != tag.attrs.len() {
                continue;
            }
            // Same attributes in the same order (the usual repeat) need no
            // sorted copies; names are unique within a tag.
            if attrs
                .iter()
                .zip(&tag.attrs)
                .all(|(a, b)| a.local == b.local && tree.str(a.value) == tree.str(b.value))
            {
                first = Some(i);
                matches += 1;
                continue;
            }
            let sorted = sorted.get_or_insert_with(|| {
                let mut v: Vec<(&str, &str)> = tag
                    .attrs
                    .iter()
                    .map(|a| (&*a.local, tree.str(a.value)))
                    .collect();
                v.sort_unstable();
                v
            });
            let mut other: Vec<(&str, &str)> = attrs
                .iter()
                .map(|a| (&*a.local, tree.str(a.value)))
                .collect();
            other.sort_unstable();
            if other == *sorted {
                first = Some(i);
                matches += 1;
            }
        }
        if matches >= 3 {
            self.afl.remove(first.expect("counted"));
        }
        if self.afl.len() >= MAX_FORMATTING {
            return unsupported("too many active formatting elements");
        }
        let name = tag.name.clone();
        let id = self.insert(tag, flags, true);
        self.afl.push(Fmt::El { id, name });
        Ok(())
    }

    /// Where `insert_appropriately` with an override target puts a node
    /// (no foster parenting: table text is unsupported here).
    fn place_in(&self, at: usize) -> NodeId {
        let o = &self.stack[at];
        if o.name == local_name!("template") && o.flags & FOREIGN == 0 {
            let k = self.stack[..=at]
                .iter()
                .filter(|o| o.name == local_name!("template") && o.flags & FOREIGN == 0)
                .count();
            return self.templates[k - 1].1;
        }
        o.id
    }

    /// The adoption agency algorithm (html5ever 0.40 `adoption_agency`).
    fn adoption_agency(&mut self, subject: &LocalName) -> R {
        // 1.
        if let Some(cur) = self.stack.last()
            && cur.name == *subject
            && !self
                .afl
                .iter()
                .any(|e| matches!(e, Fmt::El { id, .. } if *id == cur.id))
        {
            self.stack.pop();
            return Ok(());
        }
        for _ in 0..8 {
            // 5.
            let found = self
                .afl
                .iter()
                .enumerate()
                .rev()
                .find_map(|(i, e)| match e {
                    Fmt::Marker => Some(None),
                    Fmt::El { id, name } if name == subject => Some(Some((i, *id, name.clone()))),
                    Fmt::El { .. } => None,
                });
            let Some((fmt_index, fmt_id, fmt_name)) = found.flatten() else {
                return self.any_other_end_tag(subject);
            };
            // 6.
            let Some(fmt_stack) = self.stack.iter().rposition(|o| o.id == fmt_id) else {
                self.afl.remove(fmt_index);
                return Ok(());
            };
            // 7.
            if !self.in_scope(Scope::Default, |o| o.id == fmt_id) {
                return Ok(());
            }
            if self.stack[fmt_stack..]
                .iter()
                .any(|o| o.flags & FOREIGN != 0)
            {
                return unsupported(format!("misnested </{}> around svg", &**subject));
            }
            // 9.
            let furthest = (fmt_stack..self.stack.len())
                .find(|&i| self.stack[i].flags & (SPECIAL | INTEGRATION) != 0);
            let Some(furthest_index) = furthest else {
                // 10.
                self.stack.truncate(fmt_stack);
                self.afl.remove(fmt_index);
                return Ok(());
            };
            let furthest_id = self.stack[furthest_index].id;
            // 11.
            let common = fmt_stack - 1;
            // 12. Bookmark: `None` = replace the formatting element's entry,
            // `Some(id)` = insert after the entry of `id`.
            let mut bookmark: Option<NodeId> = None;
            // 13.
            let mut node_index = furthest_index;
            let mut last_node = furthest_id;
            let mut inner = 0;
            loop {
                inner += 1;
                node_index -= 1;
                let node_id = self.stack[node_index].id;
                if node_id == fmt_id {
                    break;
                }
                let pos = self
                    .afl
                    .iter()
                    .position(|e| matches!(e, Fmt::El { id, .. } if *id == node_id));
                if inner > 3 {
                    if let Some(p) = pos {
                        self.afl.remove(p);
                    }
                    self.stack.remove(node_index);
                    continue;
                }
                let Some(pos) = pos else {
                    self.stack.remove(node_index);
                    continue;
                };
                let Fmt::El { name, .. } = &self.afl[pos] else {
                    unreachable!("position matched an element");
                };
                let name = name.clone();
                let new = self.tree.clone_element(node_id);
                self.stack[node_index].id = new;
                self.afl[pos] = Fmt::El { id: new, name };
                if last_node == furthest_id {
                    bookmark = Some(new);
                }
                self.tree.append(new, last_node);
                last_node = new;
            }
            // 14.
            let parent = self.place_in(common);
            self.tree.append(parent, last_node);
            // 15.-17.
            let new = self.tree.clone_element(fmt_id);
            self.tree.reparent_children(furthest_id, new);
            self.tree.append(furthest_id, new);
            let entry = Fmt::El {
                id: new,
                name: fmt_name.clone(),
            };
            // 18.
            match bookmark {
                None => {
                    let at = self
                        .afl
                        .iter()
                        .position(|e| matches!(e, Fmt::El { id, .. } if *id == fmt_id))
                        .expect("formatting element listed");
                    self.afl[at] = entry;
                }
                Some(after) => {
                    let at = self
                        .afl
                        .iter()
                        .position(|e| matches!(e, Fmt::El { id, .. } if *id == after))
                        .expect("bookmark listed")
                        + 1;
                    self.afl.insert(at, entry);
                    let old = self
                        .afl
                        .iter()
                        .position(|e| matches!(e, Fmt::El { id, .. } if *id == fmt_id))
                        .expect("formatting element listed");
                    self.afl.remove(old);
                }
            }
            // 19.
            if let Some(pos) = self.stack.iter().rposition(|o| o.id == fmt_id) {
                self.stack.remove(pos);
            }
            let fb = self
                .stack
                .iter()
                .position(|o| o.id == furthest_id)
                .expect("furthest block stays open");
            self.stack
                .insert(fb + 1, Open::new(new, fmt_name, FORMATTING));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Markup {
    Start,
    End,
    /// `<!`
    Declaration,
    /// `<?` or `</` + non-letter
    Bogus,
    /// `</>`
    EmptyEnd,
}

const HTML_WS: [char; 4] = ['\t', '\n', '\x0C', ' '];

/// html5ever's SVG tag-name case fixes.
fn svg_tag_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "altglyph" => "altGlyph",
        "altglyphdef" => "altGlyphDef",
        "altglyphitem" => "altGlyphItem",
        "animatecolor" => "animateColor",
        "animatemotion" => "animateMotion",
        "animatetransform" => "animateTransform",
        "clippath" => "clipPath",
        "feblend" => "feBlend",
        "fecolormatrix" => "feColorMatrix",
        "fecomponenttransfer" => "feComponentTransfer",
        "fecomposite" => "feComposite",
        "feconvolvematrix" => "feConvolveMatrix",
        "fediffuselighting" => "feDiffuseLighting",
        "fedisplacementmap" => "feDisplacementMap",
        "fedistantlight" => "feDistantLight",
        "fedropshadow" => "feDropShadow",
        "feflood" => "feFlood",
        "fefunca" => "feFuncA",
        "fefuncb" => "feFuncB",
        "fefuncg" => "feFuncG",
        "fefuncr" => "feFuncR",
        "fegaussianblur" => "feGaussianBlur",
        "feimage" => "feImage",
        "femerge" => "feMerge",
        "femergenode" => "feMergeNode",
        "femorphology" => "feMorphology",
        "feoffset" => "feOffset",
        "fepointlight" => "fePointLight",
        "fespecularlighting" => "feSpecularLighting",
        "fespotlight" => "feSpotLight",
        "fetile" => "feTile",
        "feturbulence" => "feTurbulence",
        "foreignobject" => "foreignObject",
        "glyphref" => "glyphRef",
        "lineargradient" => "linearGradient",
        "radialgradient" => "radialGradient",
        "textpath" => "textPath",
        _ => return None,
    })
}

/// html5ever's SVG attribute case fixes and foreign (xlink/xml/xmlns)
/// attribute namespaces.
fn adjust_svg_attr(name: QualName) -> QualName {
    use html5ever::{Namespace, Prefix};
    let local = &*name.local;
    let fixed = match local {
        "attributename" => "attributeName",
        "attributetype" => "attributeType",
        "basefrequency" => "baseFrequency",
        "baseprofile" => "baseProfile",
        "calcmode" => "calcMode",
        "clippathunits" => "clipPathUnits",
        "diffuseconstant" => "diffuseConstant",
        "edgemode" => "edgeMode",
        "filterunits" => "filterUnits",
        "glyphref" => "glyphRef",
        "gradienttransform" => "gradientTransform",
        "gradientunits" => "gradientUnits",
        "kernelmatrix" => "kernelMatrix",
        "kernelunitlength" => "kernelUnitLength",
        "keypoints" => "keyPoints",
        "keysplines" => "keySplines",
        "keytimes" => "keyTimes",
        "lengthadjust" => "lengthAdjust",
        "limitingconeangle" => "limitingConeAngle",
        "markerheight" => "markerHeight",
        "markerunits" => "markerUnits",
        "markerwidth" => "markerWidth",
        "maskcontentunits" => "maskContentUnits",
        "maskunits" => "maskUnits",
        "numoctaves" => "numOctaves",
        "pathlength" => "pathLength",
        "patterncontentunits" => "patternContentUnits",
        "patterntransform" => "patternTransform",
        "patternunits" => "patternUnits",
        "pointsatx" => "pointsAtX",
        "pointsaty" => "pointsAtY",
        "pointsatz" => "pointsAtZ",
        "preservealpha" => "preserveAlpha",
        "preserveaspectratio" => "preserveAspectRatio",
        "primitiveunits" => "primitiveUnits",
        "refx" => "refX",
        "refy" => "refY",
        "repeatcount" => "repeatCount",
        "repeatdur" => "repeatDur",
        "requiredextensions" => "requiredExtensions",
        "requiredfeatures" => "requiredFeatures",
        "specularconstant" => "specularConstant",
        "specularexponent" => "specularExponent",
        "spreadmethod" => "spreadMethod",
        "startoffset" => "startOffset",
        "stddeviation" => "stdDeviation",
        "stitchtiles" => "stitchTiles",
        "surfacescale" => "surfaceScale",
        "systemlanguage" => "systemLanguage",
        "tablevalues" => "tableValues",
        "targetx" => "targetX",
        "targety" => "targetY",
        "textlength" => "textLength",
        "viewbox" => "viewBox",
        "viewtarget" => "viewTarget",
        "xchannelselector" => "xChannelSelector",
        "ychannelselector" => "yChannelSelector",
        "zoomandpan" => "zoomAndPan",
        _ => {
            let (prefix, ns, local): (Option<&str>, Namespace, &str) = match local {
                "xlink:actuate" => (Some("xlink"), ns!(xlink), "actuate"),
                "xlink:arcrole" => (Some("xlink"), ns!(xlink), "arcrole"),
                "xlink:href" => (Some("xlink"), ns!(xlink), "href"),
                "xlink:role" => (Some("xlink"), ns!(xlink), "role"),
                "xlink:show" => (Some("xlink"), ns!(xlink), "show"),
                "xlink:title" => (Some("xlink"), ns!(xlink), "title"),
                "xlink:type" => (Some("xlink"), ns!(xlink), "type"),
                "xml:lang" => (Some("xml"), ns!(xml), "lang"),
                "xml:space" => (Some("xml"), ns!(xml), "space"),
                "xmlns" => (None, ns!(xmlns), "xmlns"),
                "xmlns:xlink" => (Some("xmlns"), ns!(xmlns), "xlink"),
                _ => return name,
            };
            return QualName::new(prefix.map(Prefix::from), ns, LocalName::from(local));
        }
    };
    QualName::new(None, ns!(), LocalName::from(fixed))
}

fn normalize_newlines(s: &str, out: &mut String) {
    let mut rest = s;
    while let Some(p) = rest.find('\r') {
        out.push_str(&rest[..p]);
        out.push('\n');
        rest = &rest[p + 1..];
        if let Some(r) = rest.strip_prefix('\n') {
            rest = r;
        }
    }
    out.push_str(rest);
}

struct Tag {
    name: LocalName,
    /// [`classify`] of `name`.
    class: (Kind, u8),
    attrs: Vec<Attr>,
    /// Honoured for SVG elements only (HTML void ones are void anyway).
    self_closing: bool,
    /// `cap_nesting`'s notion: the last non-space byte before `>` is `/`
    /// (also true for an unquoted value ending in `/`).
    cap_self_closing: bool,
    end: usize,
}

impl Tag {
    fn new(name: LocalName, attrs: Vec<Attr>) -> Self {
        Tag {
            class: classify(&name),
            name,
            attrs,
            self_closing: false,
            cap_self_closing: false,
            end: 0,
        }
    }
}

fn lower(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().any(|c| c.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(s.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Decode character references and normalize newlines into `out`, the way
/// the HTML tokenizer does for data (`attr = false`) and attribute values.
fn decode(s: &str, attr: bool, out: &mut String) -> R {
    let b = s.as_bytes();
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        // Jump to the next byte that needs work.
        match memchr::memchr3(b'&', b'\r', b'\0', &b[i..]) {
            Some(p) => i += p,
            None => break,
        }
        match b[i] {
            b'\0' => return unsupported("NUL character"),
            b'\r' => {
                out.push_str(&s[copied..i]);
                out.push('\n');
                i += if b.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
                copied = i;
            }
            b'&' => {
                if let Some((decoded, next)) = char_ref(s, i, attr)? {
                    out.push_str(&s[copied..i]);
                    out.push(decoded.0);
                    if let Some(c) = decoded.1 {
                        out.push(c);
                    }
                    i = next;
                    copied = i;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out.push_str(&s[copied..]);
    Ok(())
}

type Decoded = (char, Option<char>);

/// Longest entity name with no trailing `;` in html5ever's table (`frac34`,
/// `middot`, ...); a test checks it.
const LEGACY_MAX: usize = 6;

/// The character reference at `s[amp]` (`&`): `Some((chars, end))` when it
/// decodes, `None` when the `&` is literal text.
fn char_ref(s: &str, amp: usize, attr: bool) -> R<Option<(Decoded, usize)>> {
    let b = s.as_bytes();
    let start = amp + 1;
    // The common references as fixed byte strings, before any scan or
    // lookup: JSON in attributes can hold tens of thousands of `&quot;`.
    let rest = &b[start..];
    let quick = if rest.starts_with(b"quot;") {
        Some(('"', 5))
    } else if rest.starts_with(b"amp;") {
        Some(('&', 4))
    } else if rest.starts_with(b"lt;") {
        Some(('<', 3))
    } else if rest.starts_with(b"gt;") {
        Some(('>', 3))
    } else if rest.starts_with(b"nbsp;") {
        Some(('\u{a0}', 5))
    } else if rest.starts_with(b"apos;") {
        Some(('\'', 5))
    } else {
        None
    };
    if let Some((c, n)) = quick {
        return Ok(Some(((c, None), start + n)));
    }
    match b.get(start) {
        Some(b'#') => {
            let mut j = start + 1;
            let hex = matches!(b.get(j), Some(b'x' | b'X'));
            if hex {
                j += 1;
            }
            let d0 = j;
            let mut n: u32 = 0;
            while let Some(d) = b
                .get(j)
                .and_then(|&c| (c as char).to_digit(if hex { 16 } else { 10 }))
            {
                n = n
                    .saturating_mul(if hex { 16 } else { 10 })
                    .saturating_add(d);
                j += 1;
            }
            if j == d0 {
                // `&#` without digits stays text.
                return Ok(None);
            }
            // A missing `;` is a parse error; the reference still decodes.
            let end = if b.get(j) == Some(&b';') { j + 1 } else { j };
            // html5ever `finish_numeric`: out of range, NUL and surrogates
            // become U+FFFD, C1 controls map through Windows-1252, other
            // controls and noncharacters are kept.
            let c = match n {
                0 | 0xD800..=0xDFFF => '\u{FFFD}',
                n if n > 0x10FFFF => '\u{FFFD}',
                0x80..=0x9F => html5ever::data::C1_REPLACEMENTS[(n - 0x80) as usize]
                    .unwrap_or_else(|| char::from_u32(n).expect("C1 control")),
                n => char::from_u32(n).expect("checked range"),
            };
            Ok(Some(((c, None), end)))
        }
        Some(c) if c.is_ascii_alphanumeric() => {
            let mut j = start;
            while b.get(j).is_some_and(u8::is_ascii_alphanumeric) {
                j += 1;
            }
            let entities = &html5ever::data::NAMED_ENTITIES;
            if b.get(j) == Some(&b';')
                && let Some(&(c1, c2)) = entities.get(&s[start..=j])
                && c1 != 0
            {
                let c1 = char::from_u32(c1).expect("entity table holds chars");
                let c2 = (c2 != 0).then(|| char::from_u32(c2).expect("entity table holds chars"));
                return Ok(Some(((c1, c2), j + 1)));
            }
            // A legacy name without `;` that prefixes the run decodes in text
            // (and in attributes unless followed by alphanumeric or `=`).
            // Only names up to LEGACY_MAX bytes have a `;`-less form, so
            // longer prefixes (URLs like `&utm_source=`) skip the lookups.
            for end in (start + 1..=j.min(start + LEGACY_MAX)).rev() {
                if let Some(&(c1, c2)) = entities.get(&s[start..end])
                    && c1 != 0
                {
                    let next = b.get(end).copied();
                    if attr && next.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'=') {
                        return Ok(None);
                    }
                    // Missing `;`: a parse error; the legacy name decodes.
                    let c1 = char::from_u32(c1).expect("entity table holds chars");
                    let c2 =
                        (c2 != 0).then(|| char::from_u32(c2).expect("entity table holds chars"));
                    return Ok(Some(((c1, c2), end)));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::dom::Edge;

    #[test]
    fn legacy_entity_names_fit_the_prefix_bound() {
        let longest = html5ever::data::NAMED_ENTITIES
            .entries()
            .filter(|(k, v)| !k.ends_with(';') && v.0 != 0)
            .map(|(k, _)| k.len())
            .max();
        assert_eq!(longest, Some(LEGACY_MAX));
    }

    /// Canonical dump of a tree: elements with attributes, text, other nodes.
    pub(crate) fn dump(html: &Html) -> String {
        let mut out = String::new();
        let mut depth = 0usize;
        for e in html.tree.root().traverse() {
            match e {
                Edge::Open(n) => {
                    out.push_str(&"  ".repeat(depth));
                    match n.value() {
                        Node::Document => out.push_str("#document"),
                        Node::Fragment => out.push_str("#fragment"),
                        Node::Doctype => out.push_str("#doctype"),
                        Node::Comment => out.push_str("#comment"),
                        Node::ProcessingInstruction => out.push_str("#pi"),
                        Node::Text(t) => out.push_str(&format!("{t:?}")),
                        Node::Element(el) => {
                            out.push_str(&format!("<{:?}:{}", el.qual().ns, el.qual().local));
                            for (k, v) in el.qual_attrs() {
                                out.push_str(&format!(" {:?}:{}={v:?}", k.ns, k.local));
                            }
                            out.push('>');
                        }
                    }
                    out.push('\n');
                    depth += 1;
                }
                Edge::Close(_) => depth -= 1,
            }
        }
        out
    }

    const CAP: usize = 40;

    fn reference(src: &str) -> Html {
        let capped = super::super::nesting::cap_nesting(src, CAP, true);
        Html::parse_document(&capped)
    }

    /// Supported → identical tree to html5ever; returns whether supported.
    fn check(src: &str) -> bool {
        match build(src, CAP, 0) {
            Ok(fast) => {
                assert_eq!(dump(&fast), dump(&reference(src)), "input: {src:?}");
                assert_eq!(fast.tree.len(), reference(src).tree.len(), "{src:?}");
                true
            }
            Err(_) => false,
        }
    }

    #[test]
    fn supported_inputs_match_html5ever() {
        let cases = [
            // Double-escaped script data runs past the first `</script>`.
            "<script><!--<script>x</script>y</script>",
            "<template>x</template>",
            "<html><head><template><meta charset=x><p>t</p></template><title>T</title></head><body>b",
            "<body><p>a<template><div>x<p>y</template>b</p>",
            "<template><b>x<i>y</template><p>after",
            "<ul><li>a<template><li>b</template><li>c</ul>",
            "<template><template><p>in</template>out</template>z",
            "<form><template><form><input></form></template></form>",
            "<template><body class=c><html lang=x><p>t</template>",
            "<table><template><p>x</p></template><tr><td>c</table>",
            "<table><tr><td><template>t</template></table>",
            "<template><table><tr><td>x</td></tr></table></template>",
            "<template></body></html></p>x</template>",
            "<template><svg><path/></svg></template><p>q",
            "<template><!--c-->  <script>s</script>x</template>",
            "<div><template><p>a</div></template>z",
            "",
            "   \n ",
            "hello",
            "  hello <b>world</b>",
            "<p>a<p>b<div>c</div>d",
            "<div><p>x</div>y",
            "<ul><li>a<li>b<ul><li>c</ul><li>d</ul>",
            "<dl><dt>a<dd>b<dt>c</dl>",
            "<h1>a<h2>b</h1>c</h2>d",
            "<pre>\nx</pre><pre>\r\ny</pre><pre>\n\nz</pre><listing>\nq</listing>",
            "<pre></pre>\nafter",
            "<p>a<br>b<img src=x alt='y'><hr>c",
            "<span>a</div>b</span>c",
            "<b>x</b><i>y<em>z</em></i>",
            "</b>stray<b>ok</b></i>",
            "<a href=\"/x?a=1&amp;b=2&c=3\">l</a>",
            "<a href=/x?a=1&copy=2&notit=3>l</a>",
            "<p>Tom &amp; Jerry &lt;3 &#65;&#x42;&#X43; &nbsp;x &foo; & bar &#; &;</p>",
            "<p>a < b and c<3</p>",
            "<DIV CLASS=a Id=\"b\" class=c data-x>t</DIV>",
            "<p>a\r\nb\rc</p>",
            "<button>a<button>b</button>",
            "<custom-el x=1><o:p>w</o:p></custom-el>",
            "<div/>x<br/>y<span />z",
            "<p>x</li>y</dd>z</h3>w",
            "<ul><li><span>a<li>b</ul>",
            "<p><li>x",
            "<div><li>a<div><li>b</div></div>",
            "<section><p>x<search>y</search><dialog>z</dialog>",
            "<p>&NotNestedGreaterGreater; &acE;</p>",
            "<b><b><b>x</b></b></b>",
            "text<!-- c -->",
            "<p title='a\"b' data-y=\"c'd\">q</p>",
            "<p>\u{1F600} ünïcödé</p>",
            "x</p>y<div></p></div>",
            "a</br>b<p>c</br></p>",
            "<div>a</div></body>\n</html>\n",
            "<div>a</body>b<p>c</html> d",
            "<!doctype html><p>x",
            "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd\"><p>x",
            "<!-- c --><!---->  <html lang=en><!--h--> <head> <meta charset=utf-8><title>T &amp; t</title>\n<link rel=x href=y><style>p{a:b}</style><script>if (a<b) x()</script></head> <!--b-->\n<body class=k><p>x</p><!--e--></body> <!--f--></html> <!--g-->\n",
            "<html><head><title>t</title></head><body><div>a</div></body></html>",
            "<p>a<script>1</script>b<style>x</style><iframe src=x>i</iframe><textarea>\nt&amp;</textarea><xmp>&amp;<b></xmp>",
            "<form><p>x<form>y</form>z</p><input name=q></form>w",
            "<div><form><b>x</b></div>y</form>z",
            "<html a=1><body b=2>x<html c=3 a=9><body d=4>",
            "<p><image src=i><nobr>n</nobr><option>o<option>p</p><optgroup>",
            "<?xml version=1?><p>x</p><! bogus >y",
            "<table-x><td>x<tr>y<caption>z<head>w<frame>v</td>",
            "<title>a</title  ><p>x",
            "<p>x</p></body>\n\n</html>\n",
            "<p>a<svg viewbox='0 0 1 1' xlink:href=x xmlns=y><circle r=1/><g><path d=M0/></g><clippath><rect/></clippath><title>t &amp;</title><desc>d</desc><style>.a{}</style><a href=x>l</a><svg/><font x=1>f</font></svg>b",
            "<svg><g><circle></svg>after<svg/><SVG><Path/></SVG>",
            "<div><svg><g></g></div>",
            "<table><tr><td><svg><g><path></td><td>x</table>",
            "<ul><li><svg><g></li><li>y</ul>",
            "<head><noscript> <link rel=a><style>s</style><!--c--></noscript><noscript><img src=p></noscript><title>t</title></head>x</noscript>y",
            "<head><noscript>text</noscript>",
            "<script><!-- a < b --></script><a href=\"x\"class=y title='t'id=z>l</a><p a=>x",
            "<table><tr><td>x</table>",
            "<!doctype html><p>a<table>\n <thead><tr><th>h<th>i</thead>\n<tbody><tr><td>1<td>2</tr><tr><td><p>3<table><tr><td>n</table>4</table>z",
            "<p>a<table><td>q</td></table>",
            "<table><colgroup><col span=2>\n<col></colgroup><col><tbody><tr><td>x</td><td>y</tr></tbody><tfoot><tr><td>f</table>",
            "<table><tr><td>a<tr><td>b</td></tr><input type=hidden><form><script>1</script><style>s</style></table>",
            "<table><tr><td>a</tbody></table><table><tbody></table>",
            "<select name=s><option>a<option selected>b<optgroup label=g><option>c</select><hr><select><input>",
            "<p><select><p>x<select>y",
            // Tokenizer parse errors the streaming builder now accepts.
            "<p>&copy2026 &copy; &notit; &notin &amp&lt3 &ampx; &#65 &#x41x &#128; &#x9d; &#0; &#xD800; &#x110000; &#99999999999; &#xFFFE; &#1; &#13;</p>",
            "<a href='?a=1&copy=2&lt=3&amp;b&gt'>x</a><a title=\"&copy &not1 &notin;\" alt=&amp>y</a>",
            "<a b=c\"d e='f'g=h\"i j<k l\"m n=o<p q=`r` s='t'\"u\">x</a>",
            "<div class=\"a\"\"b\" =c ==d id=\"x\"'y'>z</div>",
            "<div / class=a /id=b/ >x</div><br/ /><img / src=s>",
            "<a\"b>x</a\"b><x'y z>w</x'y><p<q>r</p<q><di=v>t</di=v>",
            "</ x>a</>b</#c>d</ >e</",
            "<p>x</p>&#65<!-- c -->&copy",
            // Active formatting elements: reconstruction, Noah's ark, the
            // adoption agency, markers.
            "<table><tr><td><b>x</td><td>y</tr></table>z",
            "<b>x<p>y</b>z",
            "<b><i>x</b></i>",
            "<a>x<a>y",
            "<a href=1>x<div>y<a href=2>z</a></div>w",
            "<b><b><b><b>x</b></b>y",
            "<b class=a><b class=a><b class=a><b class=a>x<p>y",
            "<b a=1 c=2><b c=2 a=1><b a=1 c=2><b c=2 a=1><p>x",
            "<div><b>x</div>y",
            "<p><b><i>x</p><p>y</i>z</b>w",
            "<b>1<p>2<i>3</b>4</i>5",
            "<a><p>x<b>y</a>z</b>",
            "<em><div><span>x</em>y</span></div>",
            "<b><div><div><div><div>x</b>y",
            "<b><div><i><u><s><em><span>x</b>y",
            "<nobr>a<nobr>b<p>c</nobr>d",
            "<b>x<button>y</b>z</button>",
            "<b>x<table><tr><td>y</td></tr></table>z</b>",
            "<b><li>x<li>y</b>z",
            "<ul><li><b>x<li>y</ul>z",
            "<b>x<template><i>y</template>z</b>",
            "<template><b>x<div>y</b>z</template>",
            "<b><h1>x</h1>y<br><img>z<input><hr>w</b>",
            "<i><select><option>x</i>y</select>",
            "<b><svg><g>x</g></svg>y</b>",
            "<a><svg><title>t</title></svg></a>",
            "<b>x</div>y</b>",
            "<b>x<pre>\ny</b>z</pre>",
            "<code><xmp>x</xmp></code><font>a<div>b</font>c",
            "<b><form>x</b>y</form>",
            "<p><b>x<p>y<p>z",
            "<select><option>a</body>b</html>c</select>d",
            "</head></head>\n<p>x",
            // Captions.
            "<table><caption>c</caption><tr><td>x</table>",
            "<table><caption><b>c<p>d</caption><tr><td>x</td></tr></table>e",
            "<table><caption>c<tr><td>x</table>",
            "<table><caption>c</table>d",
            "<table><caption>c<td>x</td></caption></table>",
            "<table><caption>c</tbody></td></caption><col><caption>d<caption>e</table>",
            "<table><tr><td>x<caption>c</caption></table>",
            "<table><tbody><tr><td>a</td></tr><caption>c</caption></tbody></table>",
            "<caption>c</caption><table><caption><table><tr><td>n</table></caption></table>",
            "<table><caption><i>c</i></body></html><div>d</div></table>",
        ];
        let mut supported = 0;
        for c in cases {
            let ok = check(c);
            if !ok {
                eprintln!("unsupported: {c:?} {:?}", build(c, CAP, 0).err());
            }
            supported += usize::from(ok);
        }
        assert!(supported >= cases.len() - 1, "{supported}");
        assert!(cases[cases.len() - 8..].iter().all(|c| check(c)));
    }

    #[test]
    fn unsupported_constructs_fall_back() {
        for src in [
            "<table>x</table>",
            "<table><div>x</div></table>",
            "x\0y",
            "<div",
            "<svg><p>x</svg>",
            "<svg><title><b>x</b></title></svg>",
            "<div><svg><title>t</div>",
            "<svg></p>",
            "<math><mi>x</mi></math>",
            "<template><tr><td>x</template>",
            "<p>open<template>never closed",
            "<template></template></template>",
            "<style>x</stylex>",
            "<!-->",
            "<!--x--!>y-->",
            "<![CDATA[x]]>",
            "<title>x",
            "<head></head><meta>",
            "<!DOCTYPE html PUBLIC \"a>b\">",
            "<pre>&#10;x</pre>",
            "<a b\0=c>",
            "<a\0>",
            "<a b=c\0>",
        ] {
            assert!(build(src, CAP, 0).is_err(), "{src:?}");
        }
    }

    #[test]
    fn shared_source_values_and_decoding_match_html5ever() {
        for src in [
            // Values longer than a tendril's inline 8 bytes share the source.
            "<a href=\"https://example.com/long/path\" title='a long title'>x</a>",
            // Decoded values: common entities, legacy names, numeric ones.
            "<a title=\"&quot;q&quot; &amp; &lt;&gt; &nbsp;&apos;\">x</a>",
            "<a title=\"&amp=x &ampx &amp &notin; &notit; &#x41;&#66\">x</a>",
            "<p>&quot;q&quot; &amp; &lt;&gt;&nbsp;&apos; &amp &notit; &#1234;</p>",
            // CR normalization in values, text and raw text.
            "<a title=\"a\r\nb\rc\">x\r\ny</a><script>a\r\nb</script>",
            "<title>a\rb &amp; c</title><style>x{}\r</style><p>z",
            // Names: upper case, repeats, duplicates, unknown and custom.
            "<DIV CLASS=a Class=b data-x=1 data-x=2><x-y data-x=3>t</x-y></DIV>",
            &"<span data-a=1 data-b=2 aria-label=\"l\">w</span>".repeat(300),
            // Adjacent text runs merge into one node.
            "<p>a<!--c-->b&amp;c<!---->d</p>",
            "<table> <tr> <td>x</td> </tr> </table>",
        ] {
            assert!(check(src), "{src:?}");
        }
    }

    #[test]
    fn name_cache_keeps_colliding_names_apart() {
        // Same length, first and last byte: one cache slot, three names.
        let mut names = NameCache::new();
        for _ in 0..3 {
            assert_eq!(&*names.get("abc"), "abc");
            assert_eq!(&*names.get("axc"), "axc");
            assert_eq!(&*names.get("ayc"), "ayc");
        }
        assert_eq!(&*names.get(""), "");
        assert_eq!(&*names.get("q"), "q");
        assert_eq!(&*names.get("DIV"), "div");
        assert_eq!(
            &*names.get("Data-Long-Attribute-Name"),
            "data-long-attribute-name"
        );
        assert_eq!(&*names.get("0123456789abcdef"), "0123456789abcdef");
        assert_eq!(&*names.get("0123456789abcdeF"), "0123456789abcdef");
    }

    #[test]
    fn name_key_lowers_ascii_only_and_pads() {
        for c in 0..=255u8 {
            let word = u64::from_le_bytes([c; 8]);
            assert_eq!(
                lower8(word),
                u64::from_le_bytes([c.to_ascii_lowercase(); 8]),
                "{c}"
            );
        }
        let src = b"ABCdefGHIjklMNOpqrSTU";
        for start in 0..src.len() {
            for n in 1..=16.min(src.len() - start) {
                let mut want = [0u8; 16];
                for (w, c) in want.iter_mut().zip(&src[start..start + n]) {
                    *w = c.to_ascii_lowercase();
                }
                assert_eq!(name_key(src, start, n), u128::from_le_bytes(want));
            }
        }
    }

    #[test]
    fn nesting_cap_is_replayed() {
        let deep = "<div>".repeat(CAP - 1) + "x";
        assert!(check(&deep));
        let deeper = "<div>".repeat(CAP + 5) + "x";
        assert!(build(&deeper, CAP, 0).is_err());
        // Closed divs never accumulate.
        assert!(check(&"<div>x</div>".repeat(500)));
        // Uncounted and void tags never hit the cap.
        assert!(check(&"<p>x<br>".repeat(500)));
    }

    /// Random tables: optional sections, omitted end tags, whitespace, cell
    /// content with blocks, nested tables and stray table tags.
    #[test]
    fn random_tables_match_html5ever() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        const CELL: &[&str] = &[
            "x",
            "<b>b</b>",
            "<p>p",
            "<p>q</p>",
            "<a href=#>l</a>",
            "<ul><li>a<li>b</ul>",
            " ",
            "\n",
            "<br>",
            "<div>d</div>",
            "<code>c</code>",
            "</td>",
            "</tr>",
            "<td>",
            "<tr>",
            "</table>",
            "<th>",
            "<select><option>o</select>",
            "<span>s",
        ];
        let (mut ok, mut total) = (0, 0);
        for _ in 0..3000 {
            let mut s = String::new();
            if next(2) == 0 {
                s.push_str("<!doctype html>");
            }
            if next(3) == 0 {
                s.push_str("<p>before");
            }
            for _ in 0..1 + next(2) {
                s.push_str("<table class=t>");
                match next(4) {
                    0 => s.push_str("<caption>Cap <b>x</b></caption>\n"),
                    1 => s.push_str(CELL[next(CELL.len())].replace("x", "<caption>c").as_str()),
                    _ => {}
                }
                if next(3) == 0 {
                    s.push_str("<colgroup><col><col span=2></colgroup>\n");
                }
                for section in 0..1 + next(3) {
                    let sec = ["", "thead", "tbody", "tfoot"][next(4)];
                    if !sec.is_empty() {
                        s.push_str(&format!("<{sec}>"));
                    }
                    for _ in 0..1 + next(3) {
                        if next(5) != 0 {
                            s.push_str("<tr>");
                        }
                        for _ in 0..1 + next(3) {
                            s.push_str(if section == 0 && next(2) == 0 {
                                "<th>"
                            } else {
                                "<td>"
                            });
                            for _ in 0..next(3) {
                                s.push_str(CELL[next(CELL.len())]);
                            }
                            if next(2) == 0 {
                                s.push_str("</td>");
                            }
                            if next(4) == 0 {
                                s.push_str("\n  ");
                            }
                        }
                        if next(2) == 0 {
                            s.push_str("</tr>");
                        }
                    }
                    if !sec.is_empty() && next(2) == 0 {
                        s.push_str(&format!("</{sec}>"));
                    }
                }
                if next(5) != 0 {
                    s.push_str("</table>");
                }
                s.push_str(["", "after", " ", "<p>z"][next(4)]);
            }
            total += 1;
            ok += usize::from(check(&s));
        }
        assert!(ok * 2 > total, "{ok}/{total}");
    }

    /// Random tag soup over the supported vocabulary plus some unsupported
    /// tags: whatever the builder accepts must equal html5ever's tree.
    #[test]
    fn script_escape_states_match_html5ever() {
        const PIECES: &[&str] = &[
            "<!--",
            "-->",
            "--",
            "-",
            ">",
            "<script>",
            "<script ",
            "</script>",
            "</script ",
            "<\\/script>",
            "<scriptx>",
            "</scriptx>",
            "x",
            "<",
            "</",
            "<!-->",
            "<!--->",
            "<SCRIPT>",
            "</SCRIPT\n>",
            "document.write('",
            "')",
            " ",
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut ok = 0;
        for _ in 0..4000 {
            let mut s = String::from("<p>a</p><script>");
            for _ in 0..next(14) {
                s.push_str(PIECES[next(PIECES.len())]);
            }
            s.push_str("</script><p>after</p><script>x</script>");
            ok += usize::from(check(&s));
        }
        assert!(ok > 2000, "{ok} of 4000 streamed");
        // The common shape: `document.write` of a script inside `<!--`.
        assert!(check(
            "<script><!--\ndocument.write('<script src=a></script>');\n// --></script><p>x"
        ));
    }

    #[test]
    fn random_tag_soup_matches_html5ever() {
        const TAGS: &[&str] = &[
            "div",
            "p",
            "span",
            "a",
            "b",
            "i",
            "em",
            "strong",
            "code",
            "li",
            "ul",
            "ol",
            "dl",
            "dd",
            "dt",
            "h1",
            "h2",
            "h3",
            "pre",
            "br",
            "img",
            "hr",
            "button",
            "section",
            "x-y",
            "blockquote",
            "address",
            "u",
            "small",
            "wbr",
            "listing",
            "dialog",
            "search",
            "table",
            "td",
            "body",
            "font",
            "html",
            "head",
            "title",
            "meta",
            "script",
            "style",
            "form",
            "input",
            "textarea",
            "option",
            "image",
            "nobr",
            "noscript",
            "tr",
            "iframe",
            "th",
            "svg",
            "path",
            "g",
            "clippath",
            "svg/",
            "circle/",
            "tbody",
            "thead",
            "caption",
            "col",
            "colgroup",
            "select",
            "optgroup",
            "table",
            "td",
            "tr",
            "template",
            "template",
        ];
        const TEXT: &[&str] = &[
            "x",
            " ",
            "\n",
            "&amp;",
            "&lt;",
            "a < b",
            "&#33;",
            "&",
            "&q",
            "\r\n",
            "é",
            "<!--c-->",
            "<!doctype html>",
            "</x>",
            "&copy2",
            "&#65",
            "&#x80;",
            "&notit;",
            "</ >",
            "</>",
        ];
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let (mut ok, mut total, mut tables, mut selects, mut templates) = (0, 0, 0, 0, 0);
        for round in 0..6000 {
            // Half the inputs close what they open, mostly in order (like
            // real pages); the rest is unconstrained soup.
            let tidy = round % 2 == 0;
            let mut open: Vec<&str> = Vec::new();
            let mut s = String::new();
            for _ in 0..next(40) {
                match next(5) {
                    0 | 1 => s.push_str(TEXT[next(TEXT.len())]),
                    2 if tidy && !open.is_empty() => {
                        let k = if next(8) == 0 {
                            next(open.len())
                        } else {
                            open.len() - 1
                        };
                        let t = open.remove(k);
                        s.push_str(&format!("</{t}>"));
                    }
                    2 => s.push_str(&format!("</{}>", TAGS[next(TAGS.len())])),
                    _ => {
                        let t = TAGS[next(TAGS.len())];
                        if tidy && matches!(t, "body" | "caption") {
                            continue;
                        }
                        let attrs = [
                            "",
                            " class=\"c\" id=k",
                            " href=/a?b=1&c=2",
                            " title='&amp;q'",
                            " a\"b=c d=e'f",
                            " / x=y ==z",
                            " t=\"&copy=1&not\" u=&lt",
                        ][next(7)];
                        s.push_str(&format!("<{t}{attrs}>"));
                        if !matches!(
                            t,
                            "br" | "img" | "hr" | "wbr" | "meta" | "input" | "image" | "col"
                        ) {
                            open.push(t);
                        }
                    }
                }
            }
            total += 1;
            let good = check(&s);
            ok += usize::from(good);
            if good && s.contains("<table") && s.contains("<td") {
                tables += 1;
            }
            if good && s.contains("<select") {
                selects += 1;
            }
            if good && s.contains("<template") {
                templates += 1;
            }
        }
        // The subset must cover a real share of soup, or the test proves little.
        assert!(ok * 3 > total, "{ok}/{total}");
        assert!(
            tables > 10 && selects > 100 && templates > 50,
            "{tables} {selects} {templates}"
        );
    }
}
