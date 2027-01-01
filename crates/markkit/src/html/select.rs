//! CSS selectors for `exclude_selectors`, content selectors and `html_rule`.
//!
//! Decisions (2026-12-31):
//! - Own matcher instead of servo `selectors` + `cssparser` (via scraper).
//!   Selectors come from caller configuration and pick elements; markkit has
//!   no style cascade, so a documented subset is enough. Anything outside it
//!   is a parse error, never silently ignored: `html_rule` reports
//!   `Error::HtmlParse`, include/exclude lists skip the bad entry (as before).
//! - Supported (Selectors Level 4 syntax): type and `*`; `#id`; `.class`;
//!   `[attr]`, `[attr=v]`, `~=`, `|=`, `^=`, `$=`, `*=` with an optional `i`/`s`
//!   flag; combinators descendant, `>`, `+`, `~`; selector lists; `:not()`,
//!   `:is()`, `:where()` (selector lists); `:first-child`, `:last-child`,
//!   `:only-child`, `:first-of-type`, `:last-of-type`, `:only-of-type`,
//!   `:nth-child()`, `:nth-last-child()`, `:nth-of-type()`,
//!   `:nth-last-of-type()` (`an+b`, `odd`, `even`); `:empty`; `:root`. Not
//!   supported: namespaces, pseudo-elements, `:has()`, state pseudo-classes
//!   (`:hover`, `:checked`, ...), `of S` in `:nth-child`.
//! - HTML semantics: element and attribute names match ASCII
//!   case-insensitively, values and class/id names case-sensitively (unless
//!   the attribute selector has the `i` flag).
//! - Bounded: a selector is at most 4 KiB and 256 compound selectors, nested
//!   `:not`/`:is` at most 16 deep. Matching uses the Servo/Gecko
//!   "restart from closest descendant/later sibling" results, so a failed
//!   match of `a b c` does not re-walk ancestors per candidate.

use super::dom::{ElementRef, Node, NodeRef};

const MAX_LEN: usize = 4096;
const MAX_COMPOUNDS: usize = 256;
const MAX_NESTING: usize = 16;

/// A parsed selector list.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Selector(Vec<Complex>, Option<html5ever::LocalName>, bool);

/// Compounds right-to-left; `combinators[i]` joins `compounds[i]` (right) to
/// `compounds[i + 1]` (left).
#[derive(Debug, Clone, PartialEq)]
struct Complex {
    compounds: Vec<Compound>,
    combinators: Vec<Combinator>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Combinator {
    Descendant,
    Child,
    NextSibling,
    LaterSibling,
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Compound {
    /// Lower-cased type; `None` for `*` or none.
    tag: Option<String>,
    simple: Vec<Simple>,
}

#[derive(Debug, Clone, PartialEq)]
enum Simple {
    Id(String),
    Class(String),
    Attr {
        name: String,
        op: Option<(AttrOp, String)>,
        ignore_case: bool,
    },
    Not(Selector),
    Is(Selector),
    Nth {
        a: i64,
        b: i64,
        last: bool,
        of_type: bool,
    },
    Empty,
    Root,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum AttrOp {
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

/// Why a selector did not parse (message names the problem and offset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectorError(pub(crate) String);

impl std::fmt::Display for SelectorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Selector {
    pub(crate) fn parse(input: &str) -> Result<Self, SelectorError> {
        if input.len() > MAX_LEN {
            return Err(SelectorError(format!(
                "selector longer than {MAX_LEN} bytes"
            )));
        }
        let mut p = Parser {
            s: input.as_bytes(),
            src: input,
            i: 0,
            compounds: 0,
        };
        let list = p.list(0)?;
        p.ws();
        if p.i < p.s.len() {
            return Err(p.err("unexpected character"));
        }
        Ok(list)
    }

    fn new(list: Vec<Complex>) -> Self {
        let mut s = Selector(list, None, false);
        s.1 = s.subject_tag().map(html5ever::LocalName::from);
        // A bare type selector (`nav`): a tag match is the whole match.
        s.2 = s.1.is_some()
            && matches!(&s.0[..], [c] if c.combinators.is_empty()
                && matches!(&c.compounds[..], [k] if k.simple.is_empty()));
        s
    }

    /// The lower-case type every selector in the list requires of its
    /// subject, if they all name the same one.
    pub(crate) fn subject_tag(&self) -> Option<&str> {
        let mut tags = self.0.iter().map(|c| c.compounds.first()?.tag.as_deref());
        let first = tags.next()??;
        tags.all(|t| t == Some(first)).then_some(first)
    }

    #[cfg_attr(debug_assertions, inline)]
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(crate) fn matches(&self, el: &ElementRef<'_>) -> bool {
        // Quick reject by atom: HTML element names are lower case, so an
        // atom mismatch is a name mismatch (foreign elements take the full
        // case-insensitive path).
        if let Some(tag) = &self.1
            && el.value().is_html()
            && el.value().local() != tag
        {
            return false;
        }
        self.matches_slow(el)
    }

    /// Whether any of `sels` matches `el`; the element's name is read once
    /// and bare type selectors are decided by the atom alone.
    pub(crate) fn any_matches(sels: &[Selector], el: &ElementRef<'_>) -> bool {
        let e = el.value();
        if !e.is_html() {
            return sels.iter().any(|s| s.matches(el));
        }
        let local = e.local();
        sels.iter().any(|s| match &s.1 {
            Some(tag) if tag != local => false,
            Some(_) if s.2 => true,
            _ => s.matches_slow(el),
        })
    }

    #[inline(never)]
    fn matches_slow(&self, el: &ElementRef<'_>) -> bool {
        self.0
            .iter()
            .any(|c| match_complex(c, 0, *el) == Match::Yes)
    }
}

// ─── Parsing ────────────────────────────────────────────────────────

struct Parser<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
    compounds: usize,
}

impl Parser<'_> {
    fn err(&self, what: &str) -> SelectorError {
        SelectorError(format!(
            "invalid selector {:?}: {what} at {}",
            self.src, self.i
        ))
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn ws(&mut self) -> bool {
        let start = self.i;
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.i += 1;
        }
        self.i > start
    }

    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn list(&mut self, depth: usize) -> Result<Selector, SelectorError> {
        if depth > MAX_NESTING {
            return Err(self.err("pseudo-classes nested too deep"));
        }
        let mut out = vec![self.complex(depth)?];
        loop {
            self.ws();
            if !self.eat(b',') {
                return Ok(Selector::new(out));
            }
            out.push(self.complex(depth)?);
        }
    }

    fn complex(&mut self, depth: usize) -> Result<Complex, SelectorError> {
        self.ws();
        let mut compounds = vec![self.compound(depth)?];
        let mut combinators = Vec::new();
        loop {
            let had_ws = self.ws();
            let comb = match self.peek() {
                Some(b'>') => Combinator::Child,
                Some(b'+') => Combinator::NextSibling,
                Some(b'~') => Combinator::LaterSibling,
                Some(b',' | b')') | None => break,
                Some(_) if had_ws => Combinator::Descendant,
                Some(_) => return Err(self.err("unexpected character")),
            };
            if comb != Combinator::Descendant {
                self.i += 1;
                self.ws();
            }
            combinators.push(comb);
            compounds.push(self.compound(depth)?);
        }
        compounds.reverse();
        combinators.reverse();
        Ok(Complex {
            compounds,
            combinators,
        })
    }

    fn compound(&mut self, depth: usize) -> Result<Compound, SelectorError> {
        self.compounds += 1;
        if self.compounds > MAX_COMPOUNDS {
            return Err(self.err("too many compound selectors"));
        }
        let mut c = Compound::default();
        let start = self.i;
        if self.eat(b'*') {
        } else if self.ident_start() {
            c.tag = Some(self.ident()?.to_ascii_lowercase());
        }
        loop {
            match self.peek() {
                Some(b'#') => {
                    self.i += 1;
                    c.simple.push(Simple::Id(self.name()?));
                }
                Some(b'.') => {
                    self.i += 1;
                    c.simple.push(Simple::Class(self.ident()?));
                }
                Some(b'[') => {
                    self.i += 1;
                    c.simple.push(self.attr()?);
                }
                Some(b':') => {
                    self.i += 1;
                    if self.peek() == Some(b':') {
                        return Err(self.err("pseudo-elements are not supported"));
                    }
                    c.simple.push(self.pseudo(depth)?);
                }
                _ => break,
            }
        }
        if self.i == start {
            return Err(self.err("expected a selector"));
        }
        Ok(c)
    }

    fn attr(&mut self) -> Result<Simple, SelectorError> {
        self.ws();
        let name = self.ident()?.to_ascii_lowercase();
        self.ws();
        if self.eat(b']') {
            return Ok(Simple::Attr {
                name,
                op: None,
                ignore_case: false,
            });
        }
        let op = match self.peek() {
            Some(b'=') => AttrOp::Equals,
            Some(b'~') => AttrOp::Includes,
            Some(b'|') => AttrOp::DashMatch,
            Some(b'^') => AttrOp::Prefix,
            Some(b'$') => AttrOp::Suffix,
            Some(b'*') => AttrOp::Substring,
            _ => return Err(self.err("expected an attribute operator")),
        };
        self.i += 1;
        if op != AttrOp::Equals && !self.eat(b'=') {
            return Err(self.err("expected `=`"));
        }
        self.ws();
        let value = match self.peek() {
            Some(q @ (b'"' | b'\'')) => self.string(q)?,
            _ => self.ident()?,
        };
        self.ws();
        let mut ignore_case = false;
        if let Some(flag @ (b'i' | b'I' | b's' | b'S')) = self.peek() {
            self.i += 1;
            ignore_case = flag.eq_ignore_ascii_case(&b'i');
            self.ws();
        }
        if !self.eat(b']') {
            return Err(self.err("expected `]`"));
        }
        Ok(Simple::Attr {
            name,
            op: Some((op, value)),
            ignore_case,
        })
    }

    fn pseudo(&mut self, depth: usize) -> Result<Simple, SelectorError> {
        let name = self.ident()?.to_ascii_lowercase();
        let nth = |a, b, last, of_type| Simple::Nth {
            a,
            b,
            last,
            of_type,
        };
        let simple = match name.as_str() {
            "first-child" => nth(0, 1, false, false),
            "last-child" => nth(0, 1, true, false),
            "first-of-type" => nth(0, 1, false, true),
            "last-of-type" => nth(0, 1, true, true),
            "only-child" => Simple::Is(Selector::new(vec![Complex {
                compounds: vec![Compound {
                    tag: None,
                    simple: vec![nth(0, 1, false, false), nth(0, 1, true, false)],
                }],
                combinators: vec![],
            }])),
            "only-of-type" => Simple::Is(Selector::new(vec![Complex {
                compounds: vec![Compound {
                    tag: None,
                    simple: vec![nth(0, 1, false, true), nth(0, 1, true, true)],
                }],
                combinators: vec![],
            }])),
            "empty" => Simple::Empty,
            "root" => Simple::Root,
            "not" | "is" | "where" | "matches" | "any" => {
                if !self.eat(b'(') {
                    return Err(self.err("expected `(`"));
                }
                let list = self.list(depth + 1)?;
                self.ws();
                if !self.eat(b')') {
                    return Err(self.err("expected `)`"));
                }
                if name == "not" {
                    Simple::Not(list)
                } else {
                    Simple::Is(list)
                }
            }
            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                if !self.eat(b'(') {
                    return Err(self.err("expected `(`"));
                }
                let (a, b) = self.an_plus_b()?;
                if !self.eat(b')') {
                    return Err(self.err("expected `)`"));
                }
                nth(a, b, name.contains("last"), name.ends_with("of-type"))
            }
            _ => return Err(self.err(&format!("unsupported pseudo-class `:{name}`"))),
        };
        Ok(simple)
    }

    /// `an+b`, `odd`, `even` (ASCII whitespace allowed around signs).
    fn an_plus_b(&mut self) -> Result<(i64, i64), SelectorError> {
        self.ws();
        let start = self.i;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b' ' | b'\t'))
        {
            self.i += 1;
        }
        let raw: String = self.src[start..self.i]
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        let num = |s: &str| -> Option<i64> {
            if s.len() > 9 {
                return None;
            }
            s.parse::<i64>().ok()
        };
        let parsed = match raw.as_str() {
            "odd" => Some((2, 1)),
            "even" => Some((2, 0)),
            r => match r.split_once('n') {
                Some((a, b)) => {
                    let a = match a {
                        "" | "+" => Some(1),
                        "-" => Some(-1),
                        a => num(a),
                    };
                    let b = match b {
                        "" => Some(0),
                        b if b.starts_with(['+', '-']) && b.len() > 1 => {
                            num(b.trim_start_matches('+'))
                        }
                        _ => None,
                    };
                    a.zip(b)
                }
                None => num(r.trim_start_matches('+')).map(|b| (0, b)),
            },
        };
        parsed.ok_or_else(|| self.err("invalid an+b"))
    }

    fn ident_start(&self) -> bool {
        match self.peek() {
            Some(b) if b.is_ascii_alphabetic() || b == b'_' || b == b'\\' || b >= 0x80 => true,
            Some(b'-') => self.s.get(self.i + 1).is_some_and(|&b| {
                b.is_ascii_alphabetic() || matches!(b, b'_' | b'-' | b'\\') || b >= 0x80
            }),
            _ => false,
        }
    }

    fn ident(&mut self) -> Result<String, SelectorError> {
        if !self.ident_start() {
            return Err(self.err("expected an identifier"));
        }
        self.name()
    }

    /// Name characters (identifier body), with CSS escapes.
    fn name(&mut self) -> Result<String, SelectorError> {
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if b == b'\\' {
                self.i += 1;
                out.push(self.escape()?);
            } else if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') || b >= 0x80 {
                let ch = self.src[self.i..].chars().next().unwrap_or('\u{fffd}');
                out.push(ch);
                self.i += ch.len_utf8();
            } else {
                break;
            }
        }
        if out.is_empty() {
            return Err(self.err("expected a name"));
        }
        Ok(out)
    }

    /// After `\`: up to 6 hex digits (+ one whitespace) or one literal char.
    fn escape(&mut self) -> Result<char, SelectorError> {
        let start = self.i;
        while self.i - start < 6 && self.peek().is_some_and(|b| b.is_ascii_hexdigit()) {
            self.i += 1;
        }
        if self.i > start {
            let v = u32::from_str_radix(&self.src[start..self.i], 16).unwrap_or(0xFFFD);
            self.ws_one();
            return Ok(char::from_u32(v)
                .filter(|&c| c != '\0')
                .unwrap_or('\u{fffd}'));
        }
        let ch = self.src[self.i..]
            .chars()
            .next()
            .filter(|&c| c != '\n')
            .ok_or_else(|| self.err("bad escape"))?;
        self.i += ch.len_utf8();
        Ok(ch)
    }

    fn ws_one(&mut self) {
        if self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    fn string(&mut self, quote: u8) -> Result<String, SelectorError> {
        self.i += 1;
        let mut out = String::new();
        loop {
            match self.peek() {
                None | Some(b'\n') => return Err(self.err("unterminated string")),
                Some(b) if b == quote => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    if self.eat(b'\n') {
                        continue;
                    }
                    out.push(self.escape()?);
                }
                Some(_) => {
                    let ch = self.src[self.i..].chars().next().unwrap_or('\u{fffd}');
                    out.push(ch);
                    self.i += ch.len_utf8();
                }
            }
        }
    }
}

// ─── Matching ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Match {
    Yes,
    /// Retry with another candidate for the nearest later-sibling combinator.
    RestartLaterSibling,
    /// Retry with another candidate for the nearest descendant combinator.
    RestartDescendant,
    /// No candidate further out can match.
    NoGlobally,
}

fn match_complex(c: &Complex, at: usize, el: ElementRef<'_>) -> Match {
    if !match_compound(&c.compounds[at], el) {
        return Match::RestartLaterSibling;
    }
    let Some(&comb) = c.combinators.get(at) else {
        return Match::Yes;
    };
    let not_found = match comb {
        Combinator::NextSibling | Combinator::LaterSibling => Match::RestartDescendant,
        Combinator::Child | Combinator::Descendant => Match::NoGlobally,
    };
    let mut cur = el;
    loop {
        let next = match comb {
            Combinator::Child | Combinator::Descendant => parent_element(*cur),
            Combinator::NextSibling | Combinator::LaterSibling => prev_element(*cur),
        };
        let Some(next) = next else { return not_found };
        let result = match_complex(c, at + 1, next);
        match (result, comb) {
            (Match::Yes | Match::NoGlobally, _) | (_, Combinator::NextSibling) => return result,
            (_, Combinator::Child) => return Match::RestartDescendant,
            (Match::RestartDescendant, Combinator::LaterSibling) => return result,
            _ => {}
        }
        cur = next;
    }
}

fn parent_element(n: NodeRef<'_>) -> Option<ElementRef<'_>> {
    n.parent().and_then(ElementRef::wrap)
}

fn prev_element(n: NodeRef<'_>) -> Option<ElementRef<'_>> {
    std::iter::successors(n.prev_sibling(), |s| s.prev_sibling()).find_map(ElementRef::wrap)
}

fn match_compound(c: &Compound, el: ElementRef<'_>) -> bool {
    let e = el.value();
    if let Some(tag) = &c.tag
        && !e.name().eq_ignore_ascii_case(tag)
    {
        return false;
    }
    c.simple.iter().all(|s| match_simple(s, el))
}

fn match_simple(s: &Simple, el: ElementRef<'_>) -> bool {
    let e = el.value();
    match s {
        Simple::Id(id) => e.attr("id") == Some(id.as_str()),
        Simple::Class(class) => e.has_class(class),
        Simple::Attr {
            name,
            op,
            ignore_case,
        } => {
            let Some(v) = e
                .attrs()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v)
            else {
                return false;
            };
            let Some((op, want)) = op else { return true };
            let (v, want) = if *ignore_case {
                (v.to_lowercase(), want.to_lowercase())
            } else {
                (v.to_string(), want.clone())
            };
            match op {
                AttrOp::Equals => v == want,
                AttrOp::Includes => {
                    !want.is_empty()
                        && !want.contains(char::is_whitespace)
                        && v.split_ascii_whitespace().any(|w| w == want)
                }
                AttrOp::DashMatch => {
                    v == want || v.strip_prefix(&want).is_some_and(|r| r.starts_with('-'))
                }
                AttrOp::Prefix => !want.is_empty() && v.starts_with(&want),
                AttrOp::Suffix => !want.is_empty() && v.ends_with(&want),
                AttrOp::Substring => !want.is_empty() && v.contains(&want),
            }
        }
        Simple::Not(list) => !list.matches(&el),
        Simple::Is(list) => list.matches(&el),
        Simple::Nth {
            a,
            b,
            last,
            of_type,
        } => {
            let name = e.name();
            fn step<'a>(n: &NodeRef<'a>, last: bool) -> Option<NodeRef<'a>> {
                if last {
                    n.next_sibling()
                } else {
                    n.prev_sibling()
                }
            }
            let mut before = 0i64;
            let mut cur = step(&el, *last);
            while let Some(n) = cur {
                if n.value()
                    .as_element()
                    .is_some_and(|x| !of_type || x.name() == name)
                {
                    before += 1;
                }
                cur = step(&n, *last);
            }
            nth_matches(*a, *b, before + 1)
        }
        Simple::Empty => !el.children().any(|c| match c.value() {
            Node::Element(_) => true,
            Node::Text(t) => !t.is_empty(),
            _ => false,
        }),
        Simple::Root => el
            .parent()
            .is_some_and(|p| matches!(p.value(), Node::Document)),
    }
}

/// Is `index` (1-based) of the form `a*n + b` for some n ≥ 0?
fn nth_matches(a: i64, b: i64, index: i64) -> bool {
    if a == 0 {
        return index == b;
    }
    let diff = index - b;
    diff % a == 0 && diff / a >= 0
}

#[cfg(test)]
mod tests {
    use super::super::dom::Html;
    use super::*;

    #[test]
    fn any_matches_agrees_with_matches() {
        let dom = Html::parse_document(
            "<nav id=a><p class=x>t</p></nav><footer><svg><nav/><foreignObject><nav></nav></foreignObject></svg></footer>\
             <aside hidden><header><math><mi>x</mi></math></header></aside><div><span>s</span></div>",
        );
        let lists: [&[&str]; 5] = [
            &["nav", "footer", "header", "aside", "script", "style"],
            &["p.x", "nav"],
            &["*", "div > span"],
            &["NAV", "svg nav", ":not(div)"],
            &[],
        ];
        let all = Selector::parse("*").unwrap();
        for list in lists {
            let sels: Vec<Selector> = list.iter().map(|s| Selector::parse(s).unwrap()).collect();
            for el in dom.select(&all) {
                assert_eq!(
                    Selector::any_matches(&sels, &el),
                    sels.iter().any(|s| s.matches(&el)),
                    "{list:?} on {}",
                    el.value().name()
                );
            }
        }
    }

    fn ids(html: &str, sel: &str) -> Vec<String> {
        let dom = Html::parse_document(html);
        let sel = Selector::parse(sel).unwrap();
        dom.select(&sel)
            .map(|e| e.value().attr("id").unwrap_or("?").to_string())
            .collect()
    }

    const DOC: &str = r#"
        <div id=a class="x y" data-k="foo-bar" lang="en-US">
          <p id=b class=x>t</p>
          <span id=c></span>
          <p id=d title="Hello World">u</p>
          <section id=e><p id=f class="y z">v</p></section>
        </div>
        <nav id=g><a id=h href="https://example.com/x.pdf">l</a></nav>"#;

    #[test]
    fn simple_selectors() {
        assert_eq!(ids(DOC, "p"), ["b", "d", "f"]);
        assert_eq!(ids(DOC, "P"), ["b", "d", "f"]);
        assert_eq!(ids(DOC, "#c"), ["c"]);
        assert_eq!(ids(DOC, ".x"), ["a", "b"]);
        assert_eq!(ids(DOC, ".x.y"), ["a"]);
        assert_eq!(ids(DOC, "p.y"), ["f"]);
        assert_eq!(ids(DOC, "nav, #c"), ["c", "g"]);
        assert_eq!(ids(DOC, "*#h"), ["h"]);
    }

    #[test]
    fn attribute_selectors() {
        assert_eq!(ids(DOC, "[title]"), ["d"]);
        assert_eq!(ids(DOC, "[TITLE]"), ["d"]);
        assert_eq!(ids(DOC, "[title='Hello World']"), ["d"]);
        assert_eq!(ids(DOC, "[title='hello world']"), Vec::<String>::new());
        assert_eq!(ids(DOC, "[title='hello world' i]"), ["d"]);
        assert_eq!(ids(DOC, "[class~=y]"), ["a", "f"]);
        assert_eq!(ids(DOC, "[lang|=en]"), ["a"]);
        assert_eq!(ids(DOC, "[data-k^=foo]"), ["a"]);
        assert_eq!(ids(DOC, "[href$='.pdf']"), ["h"]);
        assert_eq!(ids(DOC, "[href*=example]"), ["h"]);
        assert_eq!(ids(DOC, "[href^='']"), Vec::<String>::new());
    }

    #[test]
    fn combinators() {
        assert_eq!(ids(DOC, "div p"), ["b", "d", "f"]);
        assert_eq!(ids(DOC, "div > p"), ["b", "d"]);
        assert_eq!(ids(DOC, "#b + span"), ["c"]);
        assert_eq!(ids(DOC, "#b ~ p"), ["d"]);
        assert_eq!(ids(DOC, "div>section>p"), ["f"]);
        assert_eq!(ids(DOC, "body div section p.z"), ["f"]);
        assert_eq!(ids(DOC, "nav p"), Vec::<String>::new());
    }

    #[test]
    fn pseudo_classes() {
        assert_eq!(ids(DOC, "div > :first-child"), ["b"]);
        assert_eq!(ids(DOC, "div > :last-child"), ["e"]);
        assert_eq!(ids(DOC, "section > :only-child"), ["f"]);
        assert_eq!(ids(DOC, "div > p:nth-of-type(2)"), ["d"]);
        assert_eq!(ids(DOC, "div > :nth-child(2n+1)"), ["b", "d"]);
        assert_eq!(ids(DOC, "div > :nth-child(odd)"), ["b", "d"]);
        assert_eq!(ids(DOC, "div > :nth-child(even)"), ["c", "e"]);
        assert_eq!(ids(DOC, "div > :nth-last-child(1)"), ["e"]);
        assert_eq!(ids(DOC, "div > :nth-child(-n+2)"), ["b", "c"]);
        assert_eq!(ids(DOC, "div > :nth-child(3)"), ["d"]);
        assert_eq!(ids(DOC, "span:empty"), ["c"]);
        assert_eq!(ids(DOC, "p:not(.x)"), ["d", "f"]);
        assert_eq!(ids(DOC, "p:not(.x, [title])"), ["f"]);
        assert_eq!(ids(DOC, ":is(nav, section) :is(a, p)"), ["f", "h"]);
        assert_eq!(ids(DOC, "div:where(.y)"), ["a"]);
        assert_eq!(ids("<html id=r>", ":root"), ["r"]);
    }

    #[test]
    fn escapes_and_quotes() {
        let html = r#"<p id="a:b">x</p><p id="1st">y</p><p class="a.b" id=c>z</p>"#;
        assert_eq!(ids(html, r"#a\:b"), ["a:b"]);
        assert_eq!(ids(html, r"#\31 st"), ["1st"]);
        assert_eq!(ids(html, r".a\.b"), ["c"]);
        assert_eq!(ids(html, r#"[id="a:b"]"#), ["a:b"]);
    }

    #[test]
    fn rejects_unsupported_and_malformed() {
        for bad in [
            "",
            " ",
            "p,",
            ",p",
            "p >",
            "> p",
            "p::before",
            "p:hover",
            "a:has(b)",
            "[",
            "[a",
            "[a=]",
            "[a==b]",
            "[a='b]",
            "p:nth-child(x)",
            "p:nth-child(2n+)",
            "p:not(",
            "#",
            ".",
            "p..x",
            "svg|rect",
            "p:nth-child(1 of .x)",
            "a b)",
            "1p",
        ] {
            assert!(Selector::parse(bad).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn bounded_size_and_nesting() {
        assert!(Selector::parse(&"a ".repeat(300)).is_err());
        assert!(Selector::parse(&"p".repeat(5000)).is_err());
        let deep = format!("{}p{}", ":not(".repeat(20), ")".repeat(20));
        assert!(Selector::parse(&deep).is_err());
        let ok = format!("{}p{}", ":not(".repeat(10), ")".repeat(10));
        assert!(Selector::parse(&ok).is_ok());
    }

    #[test]
    fn descendant_chains_on_deep_trees_stay_fast() {
        // 2000 nested divs and a selector that almost matches at every level.
        let html = format!("{}<p></p>{}", "<div>".repeat(2000), "</div>".repeat(2000));
        let dom = Html::parse_document(&html);
        let sel = Selector::parse("section div div div div div div div div p").unwrap();
        let start = std::time::Instant::now();
        assert_eq!(dom.select(&sel).count(), 0);
        let sel = Selector::parse("div div div div div div div div ~ div").unwrap();
        let _ = dom.select(&sel).count();
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    /// Same elements as servo `selectors` (via scraper, a dev-dependency) for
    /// every supported construct, over the HTML fixtures.
    #[test]
    fn matches_scraper_on_fixtures() {
        const SELECTORS: &[&str] = &[
            "p",
            "div p",
            "div > p",
            "h1 + p",
            "h2 ~ p",
            "a[href]",
            "a[href^='http']",
            "a[href$='.html']",
            "a[href*=example]",
            "[class~=note]",
            "[lang|=en]",
            "[title='x' i]",
            "li:first-child",
            "li:last-child",
            "li:only-child",
            "li:nth-child(2n+1)",
            "li:nth-child(even)",
            "tr:nth-last-child(2)",
            "td:nth-of-type(2)",
            "td:nth-last-of-type(1)",
            "p:first-of-type",
            "p:last-of-type",
            "*:only-of-type",
            "p:empty",
            "span:empty",
            ":root",
            "p:not(.x)",
            ":is(ul, ol) > li",
            "li:where(:first-child, :last-child)",
            "nav, footer, header, script, style, noscript",
            "table tr > td + td",
            "article p em",
            "body > *",
            "pre > code",
            "blockquote p",
            "ol li ol li",
            "div:not(:has-no-such)",
            "main section > h2 ~ *",
            "#main",
            ".content p",
            "code:not(pre code)",
            "li:nth-child(-n+2)",
            "td:nth-child(3n)",
        ];
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/html");
        let mut pages: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "html"))
            .map(|e| std::fs::read_to_string(e.path()).unwrap())
            .collect();
        pages.push(DOC.to_string());
        let mut checked = 0;
        for page in &pages {
            let ours = Html::parse_document(page);
            let theirs = scraper::Html::parse_document(page);
            let our_els: Vec<_> = ours.select(&Selector::parse("*").unwrap()).collect();
            let their_els: Vec<_> = theirs
                .select(&scraper::Selector::parse("*").unwrap())
                .collect();
            assert_eq!(our_els.len(), their_els.len());
            for sel in SELECTORS {
                let (Ok(o), Ok(t)) = (Selector::parse(sel), scraper::Selector::parse(sel)) else {
                    assert!(Selector::parse(sel).is_err(), "{sel}: only scraper rejects");
                    continue;
                };
                let mine: Vec<bool> = our_els.iter().map(|e| o.matches(e)).collect();
                let want: Vec<bool> = their_els.iter().map(|e| t.matches(e)).collect();
                assert_eq!(mine, want, "{sel}");
                checked += 1;
            }
        }
        assert!(checked > 100);
    }
}
