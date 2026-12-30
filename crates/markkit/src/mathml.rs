//! MathML (presentation markup) → TeX, for ODT formula objects.
//!
//! Decisions:
//! - Same target as [`crate::omml`]: TeX for the IR's `Math` / `MathBlock`; the
//!   character, escape and delimiter tables are shared with it.
//! - Tokens (`mi`, `mn`, `mo`, `mtext`) and layout (`mfrac`, `msqrt`, `mroot`,
//!   scripts, under/over, `mfenced`, `menclose`, `mtable`) map to their TeX
//!   shape; unknown elements keep their children, so no text is lost.
//! - An `application/x-tex` annotation wins when present; other annotations
//!   (LibreOffice's StarMath source) are ignored.
//! - Recursion stops at [`MAX_DEPTH`] structural levels and keeps deeper
//!   subtrees as escaped text, so stack use is fixed whatever the XML depth;
//!   output is cut at 64 KiB like OMML.

use crate::omml::{delimiter, escape, function_name, symbol};
use crate::xml::Element;

/// Structural nesting beyond which a subtree is kept as plain text.
pub(crate) const MAX_DEPTH: usize = 64;

/// Longest TeX produced for one formula; more is cut.
const MAX_TEX: usize = 64 * 1024;

/// TeX for a MathML `<math>` element (or any presentation subtree).
pub(crate) fn to_tex(el: &Element) -> String {
    let tex = match tex_annotation(el) {
        Some(tex) => tex,
        None => {
            let mut tex = Tex::default();
            MathMl.children(el, &mut tex, 0);
            tex.out.split_whitespace().collect::<Vec<_>>().join(" ")
        }
    };
    if tex.len() > MAX_TEX {
        let mut cut = MAX_TEX;
        while !tex.is_char_boundary(cut) {
            cut -= 1;
        }
        return tex[..cut].to_string();
    }
    tex
}

/// `<annotation encoding="application/x-tex">` source, if any.
fn tex_annotation(el: &Element) -> Option<String> {
    let sem = el.child("semantics")?;
    sem.elements()
        .filter(|e| e.name == "annotation")
        .find(|e| {
            e.attr("encoding")
                .is_some_and(|enc| enc.eq_ignore_ascii_case("application/x-tex"))
        })
        .map(|a| a.text().trim().to_string())
        .filter(|t| !t.is_empty())
}

/// TeX builder: separates a control word from a following letter.
#[derive(Default)]
struct Tex {
    out: String,
}

impl Tex {
    fn push(&mut self, s: &str) {
        if s.is_empty() || self.out.len() > MAX_TEX {
            return;
        }
        if s.starts_with(|c: char| c.is_ascii_alphabetic()) && ends_with_control_word(&self.out) {
            self.out.push(' ');
        }
        self.out.push_str(s);
    }
}

fn ends_with_control_word(s: &str) -> bool {
    let trimmed = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    trimmed.len() < s.len() && trimmed.ends_with('\\') && !trimmed.ends_with("\\\\")
}

/// Token text in math mode: symbols to commands, TeX specials escaped.
fn math_text(text: &str) -> String {
    let mut out = Tex::default();
    for c in text.chars().filter(|c| !c.is_control()) {
        out.push(symbol(&c.to_string()).trim_end());
    }
    out.out
}

/// Text for `\text{...}`.
fn text_mode(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .map(|c| escape(c, true))
        .collect()
}

/// `\sin`-style operator for a known function name.
fn function(name: &str) -> Option<String> {
    // `function_name` returns its input unchanged unless it knows the name.
    let f = function_name(name);
    (f != name).then(|| f.trim_end().to_string())
}

struct MathMl;

impl MathMl {
    fn children(&self, el: &Element, tex: &mut Tex, depth: usize) {
        for c in el.elements() {
            self.node(c, tex, depth);
        }
    }

    fn tex_of(&self, el: Option<&Element>, depth: usize) -> String {
        let mut inner = Tex::default();
        if let Some(el) = el {
            self.node(el, &mut inner, depth);
        }
        inner.out.trim().to_string()
    }

    fn group(&self, el: Option<&Element>, depth: usize) -> String {
        format!("{{{}}}", self.tex_of(el, depth))
    }

    fn node(&self, el: &Element, tex: &mut Tex, depth: usize) {
        if depth >= MAX_DEPTH {
            tex.push(&math_text(&el.text()));
            return;
        }
        let d = depth + 1;
        let args: Vec<&Element> = el.elements().collect();
        let arg = |i: usize| args.get(i).copied();
        match el.name.as_str() {
            "mi" => {
                let text = el.text();
                let text = text.trim();
                if let Some(f) = function(text) {
                    tex.push(&f);
                } else if text.chars().count() > 1 || el.attr("mathvariant") == Some("normal") {
                    if text.chars().all(|c| c.is_ascii_alphanumeric()) {
                        tex.push(&format!("\\mathrm{{{text}}}"));
                    } else {
                        tex.push(&math_text(text));
                    }
                } else {
                    tex.push(&math_text(text));
                }
            }
            "mn" => tex.push(&math_text(el.text().trim())),
            "mo" => {
                let text = el.text();
                let text = text.trim();
                match function(text) {
                    Some(f) => tex.push(&f),
                    None => tex.push(&math_text(text)),
                }
            }
            "mtext" | "ms" => {
                let text = el.text();
                if !text.trim().is_empty() {
                    tex.push(&format!("\\text{{{}}}", text_mode(&text)));
                }
            }
            "mspace" => tex.push("\\ "),
            "mfrac" => {
                let num = self.group(arg(0), d);
                let den = self.group(arg(1), d);
                // `linethickness="0"` / `"0px"` / `"0.0em"`: a binomial-style stack.
                let thin = el.attr("linethickness").is_some_and(|t| {
                    let n: String = t
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_digit() || *c == '.')
                        .collect();
                    n.parse::<f64>().is_ok_and(|v| v == 0.0)
                });
                if thin {
                    tex.push(&format!("\\genfrac{{}}{{}}{{0pt}}{{}}{num}{den}"));
                } else if el.attr("bevelled") == Some("true") {
                    tex.push(&format!("{num}/{den}"));
                } else {
                    tex.push(&format!("\\frac{num}{den}"));
                }
            }
            "msqrt" => {
                let mut inner = Tex::default();
                self.children(el, &mut inner, d);
                tex.push(&format!("\\sqrt{{{}}}", inner.out.trim()));
            }
            "mroot" => {
                let base = self.group(arg(0), d);
                let index = self.tex_of(arg(1), d);
                tex.push(&format!("\\sqrt[{index}]{base}"));
            }
            "msup" => {
                tex.push(&self.group(arg(0), d));
                tex.push(&format!("^{}", self.group(arg(1), d)));
            }
            "msub" => {
                tex.push(&self.group(arg(0), d));
                tex.push(&format!("_{}", self.group(arg(1), d)));
            }
            "msubsup" => {
                tex.push(&self.group(arg(0), d));
                tex.push(&format!(
                    "_{}^{}",
                    self.group(arg(1), d),
                    self.group(arg(2), d)
                ));
            }
            "munder" | "mover" | "munderover" => {
                let base_el = arg(0);
                let base = self.tex_of(base_el, d);
                let (under, over) = match el.name.as_str() {
                    "munder" => (arg(1), None),
                    "mover" => (None, arg(1)),
                    _ => (arg(1), arg(2)),
                };
                let big_op = base.starts_with('\\')
                    && base[1..].chars().all(|c| c.is_ascii_alphabetic())
                    && base_el.is_some_and(|b| b.name == "mo" || b.name == "mi");
                // Accent: `<mover accent="true">` with a single `mo` mark.
                if el.name == "mover"
                    && let Some(o) = over.filter(|o| o.name == "mo")
                    && (el.attr("accent") == Some("true") || is_accent_mark(&o.text()))
                {
                    tex.push(&format!("{}{{{base}}}", accent(o.text().trim())));
                    return;
                }
                if el.name == "munder"
                    && let Some(u) = under.filter(|u| u.name == "mo")
                    && matches!(u.text().trim(), "\u{332}" | "_" | "¯")
                {
                    tex.push(&format!("\\underline{{{base}}}"));
                    return;
                }
                if big_op {
                    let mut s = base;
                    if let Some(u) = under {
                        s.push_str(&format!("_{}", self.group(Some(u), d)));
                    }
                    if let Some(o) = over {
                        s.push_str(&format!("^{}", self.group(Some(o), d)));
                    }
                    tex.push(&s);
                } else {
                    let mut s = format!("{{{base}}}");
                    if let Some(o) = over {
                        s = format!("\\overset{}{s}", self.group(Some(o), d));
                    }
                    if let Some(u) = under {
                        s = format!("\\underset{}{{{s}}}", self.group(Some(u), d));
                    }
                    tex.push(&s);
                }
            }
            "mfenced" => {
                let open = el.attr("open").unwrap_or("(");
                let close = el.attr("close").unwrap_or(")");
                let seps: Vec<char> = el
                    .attr("separators")
                    .unwrap_or(",")
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                let mut body = String::new();
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        let sep = seps.get(i - 1).or(seps.last()).copied().unwrap_or(',');
                        body.push_str(&math_text(&sep.to_string()));
                    }
                    body.push_str(&self.tex_of(Some(a), d));
                }
                tex.push(&format!(
                    "\\left{} {body} \\right{}",
                    delimiter(open),
                    delimiter(close)
                ));
            }
            "menclose" => {
                let mut inner = Tex::default();
                self.children(el, &mut inner, d);
                let body = inner.out.trim();
                match el.attr("notation") {
                    Some(n) if n.contains("box") || n.contains("roundedbox") => {
                        tex.push(&format!("\\boxed{{{body}}}"))
                    }
                    Some(n) if n.contains("updiagonalstrike") => {
                        tex.push(&format!("\\cancel{{{body}}}"))
                    }
                    Some(n) if n.contains("top") => tex.push(&format!("\\overline{{{body}}}")),
                    Some(n) if n.contains("bottom") => tex.push(&format!("\\underline{{{body}}}")),
                    _ => tex.push(body),
                }
            }
            "mtable" => {
                let rows: Vec<String> = el
                    .elements()
                    .filter(|r| r.name == "mtr" || r.name == "mlabeledtr")
                    .map(|r| {
                        r.elements()
                            .filter(|c| c.name == "mtd")
                            .map(|c| {
                                let mut inner = Tex::default();
                                self.children(c, &mut inner, d);
                                inner.out.trim().to_string()
                            })
                            .collect::<Vec<_>>()
                            .join(" & ")
                    })
                    .collect();
                tex.push(&format!(
                    "\\begin{{matrix}} {} \\end{{matrix}}",
                    rows.join(" \\\\ ")
                ));
            }
            "semantics" => {
                // First child is the presentation tree; annotations follow.
                if let Some(first) = arg(0) {
                    self.node(first, tex, d);
                }
            }
            "annotation" | "annotation-xml" | "mphantom" | "maligngroup" | "malignmark" => {}
            // math, mrow, mstyle, mpadded, merror, mprescripts, ...: children.
            _ => self.children(el, tex, d),
        }
    }
}

fn is_accent_mark(t: &str) -> bool {
    matches!(
        t.trim(),
        "^" | "ˆ"
            | "\u{302}"
            | "~"
            | "˜"
            | "\u{303}"
            | "¯"
            | "‾"
            | "\u{305}"
            | "˙"
            | "\u{307}"
            | "¨"
            | "\u{308}"
            | "→"
            | "\u{20d7}"
            | "ˇ"
            | "˘"
    )
}

/// Accent character (combining or spacing) → TeX accent command.
fn accent(chr: &str) -> &'static str {
    match chr {
        "\u{302}" | "^" | "ˆ" => "\\hat",
        "\u{303}" | "~" | "˜" => "\\tilde",
        "\u{304}" | "\u{305}" | "¯" | "‾" => "\\bar",
        "\u{307}" | "˙" => "\\dot",
        "\u{308}" | "¨" => "\\ddot",
        "\u{20db}" => "\\dddot",
        "\u{30c}" | "ˇ" => "\\check",
        "\u{306}" | "˘" => "\\breve",
        "\u{301}" | "´" => "\\acute",
        "\u{300}" | "`" => "\\grave",
        "\u{30a}" | "˚" => "\\mathring",
        "\u{20d7}" | "→" | "\u{20d1}" => "\\vec",
        "\u{20d6}" | "←" => "\\overleftarrow",
        "\u{20e1}" | "↔" => "\\overleftrightarrow",
        _ => "\\hat",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{Budget, Limits};

    fn mml(inner: &str) -> String {
        let xml = format!("<math xmlns=\"http://www.w3.org/1998/Math/MathML\">{inner}</math>");
        let budget = Budget::new(&Limits::default());
        let root = crate::xml::parse(xml.as_bytes(), 512, &budget).unwrap();
        to_tex(root.find("math").unwrap())
    }

    #[test]
    fn mathml_layout() {
        assert_eq!(mml("<mfrac><mi>a</mi><mi>b</mi></mfrac>"), "\\frac{a}{b}");
        assert_eq!(
            mml("<msubsup><mi>x</mi><mi>i</mi><mn>2</mn></msubsup>"),
            "{x}_{i}^{2}"
        );
        assert_eq!(mml("<mroot><mi>x</mi><mn>3</mn></mroot>"), "\\sqrt[3]{x}");
        assert_eq!(
            mml("<msqrt><mi>x</mi><mo>+</mo><mn>1</mn></msqrt>"),
            "\\sqrt{x+1}"
        );
        assert_eq!(
            mml(
                "<munderover><mo>∑</mo><mrow><mi>i</mi><mo>=</mo><mn>1</mn></mrow><mi>n</mi></munderover><mi>i</mi>"
            ),
            "\\sum_{i=1}^{n}i"
        );
        assert_eq!(
            mml("<mover accent=\"true\"><mi>v</mi><mo>→</mo></mover>"),
            "\\vec{v}"
        );
        assert_eq!(
            mml("<mfenced open=\"[\" close=\"]\"><mi>a</mi><mi>b</mi></mfenced>"),
            "\\left[ a,b \\right]"
        );
        assert_eq!(
            mml("<mtable><mtr><mtd><mn>1</mn></mtd><mtd><mn>0</mn></mtd></mtr></mtable>"),
            "\\begin{matrix} 1 & 0 \\end{matrix}"
        );
        assert_eq!(
            mml("<mi>sin</mi><mi>θ</mi><mtext>if x</mtext>"),
            "\\sin\\theta\\text{if x}"
        );
    }

    #[test]
    fn mathml_prefers_tex_annotation_and_skips_starmath() {
        assert_eq!(
            mml(
                "<semantics><mi>x</mi><annotation encoding=\"application/x-tex\">x^2</annotation></semantics>"
            ),
            "x^2"
        );
        assert_eq!(
            mml(
                "<semantics><mrow><mi>a</mi><mo>+</mo><mi>b</mi></mrow><annotation encoding=\"StarMath 5.0\">a + b</annotation></semantics>"
            ),
            "a+b"
        );
    }

    #[test]
    fn mathml_text_is_escaped_and_depth_capped() {
        assert_eq!(mml("<mi>\\input</mi>"), "\\backslash input");
        assert_eq!(mml("<mo>\\def</mo>"), "\\backslash def");
        let mut inner = "<mi>x</mi>".to_string();
        for _ in 0..200 {
            inner = format!("<msqrt>{inner}</msqrt>");
        }
        let out = mml(&inner);
        assert!(out.matches("\\sqrt").count() <= MAX_DEPTH);
        assert!(out.contains('x'));
    }
}
