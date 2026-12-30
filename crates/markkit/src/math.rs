//! Office equations → TeX for [`Node::Math`](crate::ir::Node::Math) /
//! [`Node::MathBlock`](crate::ir::Node::MathBlock).
//!
//! Decisions:
//! - OMML (`m:oMath`, Office Math Markup, ECMA-376 Part 1 §22.1) is the
//!   equation format of DOCX and PPTX. It is converted structurally (fractions,
//!   scripts, radicals, n-ary operators, delimiters, functions, accents,
//!   matrices, equation arrays) to the LaTeX subset that KaTeX/MathJax and
//!   GitHub render; unknown elements fall through to their children so no text
//!   is lost.
//! - Operates on the already-bounded [`xml::Element`] tree (T6: depth, node
//!   count). The converter recurses, so it stops descending past
//!   [`MAX_MATH_DEPTH`] and keeps the deeper subtree as escaped plain text:
//!   stack use stays bounded regardless of the XML depth limit.
//! - Output is TeX source, never HTML: the renderer emits it between `$`
//!   delimiters (`render::markdown`), escaping is the renderer's job for
//!   delimiters and ours for TeX specials in run text.
//! - Text characters map to TeX commands (Greek, relations, arrows, big
//!   operators); other non-ASCII passes through unchanged (KaTeX accepts
//!   Unicode in math).

use crate::xml::Element;

/// Structural nesting beyond which an equation subtree is kept as plain text.
pub(crate) const MAX_MATH_DEPTH: usize = 64;

/// Convert one `m:oMath` (or any OMML container) to TeX. Empty result means the
/// equation had no content.
pub(crate) fn omml_to_tex(el: &Element) -> String {
    let mut tex = Tex::default();
    Omml { eq_array: false }.children(el, &mut tex, 0);
    tex.finish()
}

/// TeX builder: inserts a space between a control word and a following letter
/// (`\alpha x`, not `\alphax`).
#[derive(Default)]
struct Tex {
    out: String,
}

impl Tex {
    fn push(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if s.starts_with(|c: char| c.is_ascii_alphabetic()) && ends_with_control_word(&self.out) {
            self.out.push(' ');
        }
        self.out.push_str(s);
    }

    fn finish(self) -> String {
        self.out.trim().to_string()
    }
}

fn ends_with_control_word(s: &str) -> bool {
    let trimmed = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    trimmed.len() < s.len() && trimmed.ends_with('\\') && !trimmed.ends_with("\\\\")
}

struct Omml {
    /// Inside `m:eqArr`: `&` in run text is an alignment marker, kept raw.
    eq_array: bool,
}

/// Attribute `m:val` of a named property child (`m:chr m:val="∑"`).
fn prop<'e>(pr: Option<&'e Element>, name: &str) -> Option<&'e str> {
    pr?.child(name)?.attr("val")
}

impl Omml {
    fn children(&self, el: &Element, tex: &mut Tex, depth: usize) {
        for c in el.elements() {
            self.node(c, tex, depth);
        }
    }

    /// `{...}` group for an argument element (`m:num`, `m:e`, ...).
    fn group(&self, el: Option<&Element>, depth: usize) -> String {
        let mut inner = Tex::default();
        if let Some(el) = el {
            self.children(el, &mut inner, depth);
        }
        format!("{{{}}}", inner.out.trim())
    }

    fn inner(&self, el: Option<&Element>, depth: usize) -> String {
        let mut inner = Tex::default();
        if let Some(el) = el {
            self.children(el, &mut inner, depth);
        }
        inner.out.trim().to_string()
    }

    fn node(&self, el: &Element, tex: &mut Tex, depth: usize) {
        if depth >= MAX_MATH_DEPTH {
            tex.push(&escape_text(&el.text(), false));
            return;
        }
        let d = depth + 1;
        let pr = |name: &str| el.child(name);
        match el.name.as_str() {
            "r" => self.run(el, tex),
            "f" => {
                let num = el.child("num");
                let den = el.child("den");
                match prop(pr("fPr"), "type") {
                    Some("lin") => {
                        tex.push(&self.group(num, d));
                        tex.push("/");
                        tex.push(&self.group(den, d));
                    }
                    Some("noBar") => {
                        tex.push(&format!(
                            "\\genfrac{{}}{{}}{{0pt}}{{}}{}{}",
                            self.group(num, d),
                            self.group(den, d)
                        ));
                    }
                    _ => {
                        tex.push(&format!(
                            "\\frac{}{}",
                            self.group(num, d),
                            self.group(den, d)
                        ));
                    }
                }
            }
            "sSup" => {
                tex.push(&self.group(el.child("e"), d));
                tex.push(&format!("^{}", self.group(el.child("sup"), d)));
            }
            "sSub" => {
                tex.push(&self.group(el.child("e"), d));
                tex.push(&format!("_{}", self.group(el.child("sub"), d)));
            }
            "sSubSup" => {
                tex.push(&self.group(el.child("e"), d));
                tex.push(&format!(
                    "_{}^{}",
                    self.group(el.child("sub"), d),
                    self.group(el.child("sup"), d)
                ));
            }
            "sPre" => {
                tex.push(&format!(
                    "{{}}_{}^{}",
                    self.group(el.child("sub"), d),
                    self.group(el.child("sup"), d)
                ));
                tex.push(&self.group(el.child("e"), d));
            }
            "rad" => {
                let hide = prop(pr("radPr"), "degHide").is_some_and(on);
                let deg = self.inner(el.child("deg"), d);
                if hide || deg.is_empty() {
                    tex.push(&format!("\\sqrt{}", self.group(el.child("e"), d)));
                } else {
                    tex.push(&format!("\\sqrt[{deg}]{}", self.group(el.child("e"), d)));
                }
            }
            "nary" => {
                let npr = pr("naryPr");
                let chr = prop(npr, "chr").unwrap_or("∫");
                let op = nary_op(chr);
                let sub = (!prop(npr, "subHide").is_some_and(on))
                    .then(|| self.inner(el.child("sub"), d))
                    .filter(|s| !s.is_empty());
                let sup = (!prop(npr, "supHide").is_some_and(on))
                    .then(|| self.inner(el.child("sup"), d))
                    .filter(|s| !s.is_empty());
                let mut s = op;
                let limits = prop(npr, "limLoc") == Some("undOvr") && !s.contains("int");
                if limits && (sub.is_some() || sup.is_some()) {
                    s.push_str("\\limits");
                }
                if let Some(sub) = sub {
                    s.push_str(&format!("_{{{sub}}}"));
                }
                if let Some(sup) = sup {
                    s.push_str(&format!("^{{{sup}}}"));
                }
                tex.push(&s);
                tex.push(&self.group(el.child("e"), d));
            }
            "d" => {
                let dpr = pr("dPr");
                let beg = prop(dpr, "begChr").unwrap_or("(");
                let end = prop(dpr, "endChr").unwrap_or(")");
                let sep = delimiter(prop(dpr, "sepChr").unwrap_or("|"));
                let parts: Vec<String> = el
                    .elements()
                    .filter(|e| e.name == "e")
                    .map(|e| self.inner(Some(e), d))
                    .collect();
                let body = parts.join(&format!(" \\middle{sep} "));
                tex.push(&format!(
                    "\\left{} {body} \\right{}",
                    delimiter(beg),
                    delimiter(end)
                ));
            }
            "func" => {
                let name = self.inner(el.child("fName"), d);
                let name = function_name(&name).map_or(name, str::to_string);
                tex.push(&name);
                tex.push(&self.group(el.child("e"), d));
            }
            "acc" => {
                let chr = prop(pr("accPr"), "chr").unwrap_or("\u{302}");
                tex.push(&format!("{}{}", accent(chr), self.group(el.child("e"), d)));
            }
            "bar" => {
                let cmd = if prop(pr("barPr"), "pos") == Some("top") {
                    "\\overline"
                } else {
                    "\\underline"
                };
                tex.push(&format!("{cmd}{}", self.group(el.child("e"), d)));
            }
            "groupChr" => {
                let gpr = pr("groupChrPr");
                let top = prop(gpr, "pos") == Some("top");
                let cmd = match (prop(gpr, "chr").unwrap_or("\u{23df}"), top) {
                    ("\u{23de}", _) => "\\overbrace",
                    ("\u{23df}", _) => "\\underbrace",
                    (_, true) => "\\overset{\\frown}",
                    (_, false) => "\\underset{\\smile}",
                };
                tex.push(&format!("{cmd}{}", self.group(el.child("e"), d)));
            }
            "limLow" | "limUpp" => {
                let base = self.inner(el.child("e"), d);
                let lim = self.group(el.child("lim"), d);
                let under = el.name == "limLow";
                if base.starts_with('\\') && base[1..].chars().all(|c| c.is_ascii_alphabetic()) {
                    // `\lim`, `\max`, `\sum`: TeX places the limit itself.
                    tex.push(&format!("{base}{}{lim}", if under { "_" } else { "^" }));
                } else if under {
                    tex.push(&format!("\\underset{lim}{{{base}}}"));
                } else {
                    tex.push(&format!("\\overset{lim}{{{base}}}"));
                }
            }
            "m" => {
                let rows: Vec<String> = el
                    .elements()
                    .filter(|e| e.name == "mr")
                    .map(|mr| {
                        mr.elements()
                            .filter(|e| e.name == "e")
                            .map(|e| self.inner(Some(e), d))
                            .collect::<Vec<_>>()
                            .join(" & ")
                    })
                    .collect();
                tex.push(&format!(
                    "\\begin{{matrix}} {} \\end{{matrix}}",
                    rows.join(" \\\\ ")
                ));
            }
            "eqArr" => {
                let inner = Omml { eq_array: true };
                let rows: Vec<String> = el
                    .elements()
                    .filter(|e| e.name == "e")
                    .map(|e| inner.inner(Some(e), d))
                    .collect();
                tex.push(&format!(
                    "\\begin{{aligned}} {} \\end{{aligned}}",
                    rows.join(" \\\\ ")
                ));
            }
            "borderBox" => tex.push(&format!("\\boxed{}", self.group(el.child("e"), d))),
            "phant" => {
                // Zero-width phantoms carry spacing only; visible ones keep content.
                if !prop(pr("phantPr"), "show").is_some_and(|v| !on(v)) {
                    self.children(el, tex, d)
                }
            }
            // Property bags and control properties carry no content.
            name if name.ends_with("Pr") => {}
            // oMath, oMathPara, e, box, num, den, ... and unknown elements.
            _ => self.children(el, tex, d),
        }
    }

    fn run(&self, r: &Element, tex: &mut Tex) {
        let rpr = r.child("rPr");
        let normal = rpr.and_then(|p| p.child("nor")).is_some();
        let plain = prop(rpr, "sty") == Some("p");
        let mut text = String::new();
        for t in r.elements().filter(|e| e.name == "t") {
            text.push_str(&t.text());
        }
        if text.is_empty() {
            return;
        }
        if normal {
            tex.push(&format!("\\text{{{}}}", escape_text_mode(&text)));
            return;
        }
        if let Some(f) = function_name(&text) {
            tex.push(f);
            return;
        }
        let body = escape_text(&text, self.eq_array);
        let word = text.chars().count() > 1 && text.chars().all(|c| c.is_ascii_alphabetic());
        if plain && word {
            tex.push(&format!("\\mathrm{{{body}}}"));
        } else {
            tex.push(&body);
        }
    }
}

fn on(v: &str) -> bool {
    matches!(v, "1" | "on" | "true")
}

/// Escape run text for TeX math mode, mapping symbols to control words.
fn escape_text(text: &str, keep_ampersand: bool) -> String {
    let mut out = Tex::default();
    for c in text.chars() {
        match c {
            '&' if keep_ampersand => out.push("&"),
            '#' | '$' | '%' | '&' | '_' | '{' | '}' => {
                out.push("\\");
                out.out.push(c);
            }
            '\\' => out.push("\\backslash "),
            '~' => out.push("\\sim "),
            '^' => out.push("\\hat{}"),
            c if c.is_control() => {}
            c => match symbol(c) {
                Some(cmd) => out.push(cmd),
                None => {
                    let mut buf = [0u8; 4];
                    out.push(c.encode_utf8(&mut buf));
                }
            },
        }
    }
    out.out
}

/// Escape for `\text{...}`.
fn escape_text_mode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '#' | '$' | '%' | '&' | '_' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            '\\' => out.push_str("\\textbackslash{}"),
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Unicode math symbol → TeX control word.
pub(crate) fn symbol(c: char) -> Option<&'static str> {
    Some(match c {
        'α' => "\\alpha",
        'β' => "\\beta",
        'γ' => "\\gamma",
        'δ' => "\\delta",
        'ε' => "\\epsilon",
        'ϵ' => "\\epsilon",
        'ζ' => "\\zeta",
        'η' => "\\eta",
        'θ' => "\\theta",
        'ϑ' => "\\vartheta",
        'ι' => "\\iota",
        'κ' => "\\kappa",
        'λ' => "\\lambda",
        'μ' => "\\mu",
        'ν' => "\\nu",
        'ξ' => "\\xi",
        'π' => "\\pi",
        'ϖ' => "\\varpi",
        'ρ' => "\\rho",
        'ϱ' => "\\varrho",
        'σ' => "\\sigma",
        'ς' => "\\varsigma",
        'τ' => "\\tau",
        'υ' => "\\upsilon",
        'φ' => "\\varphi",
        'ϕ' => "\\phi",
        'χ' => "\\chi",
        'ψ' => "\\psi",
        'ω' => "\\omega",
        'Γ' => "\\Gamma",
        'Δ' => "\\Delta",
        'Θ' => "\\Theta",
        'Λ' => "\\Lambda",
        'Ξ' => "\\Xi",
        'Π' => "\\Pi",
        'Σ' => "\\Sigma",
        'Υ' => "\\Upsilon",
        'Φ' => "\\Phi",
        'Ψ' => "\\Psi",
        'Ω' => "\\Omega",
        '∞' => "\\infty",
        '±' => "\\pm",
        '∓' => "\\mp",
        '×' => "\\times",
        '÷' => "\\div",
        '·' | '⋅' => "\\cdot",
        '∘' => "\\circ",
        '∙' => "\\bullet",
        '≤' => "\\le",
        '≥' => "\\ge",
        '≠' => "\\neq",
        '≈' => "\\approx",
        '≡' => "\\equiv",
        '≅' => "\\cong",
        '∼' => "\\sim",
        '≃' => "\\simeq",
        '∝' => "\\propto",
        '≪' => "\\ll",
        '≫' => "\\gg",
        '≺' => "\\prec",
        '≻' => "\\succ",
        '∈' => "\\in",
        '∉' => "\\notin",
        '∋' => "\\ni",
        '⊂' => "\\subset",
        '⊃' => "\\supset",
        '⊆' => "\\subseteq",
        '⊇' => "\\supseteq",
        '∪' => "\\cup",
        '∩' => "\\cap",
        '∅' => "\\emptyset",
        '∀' => "\\forall",
        '∃' => "\\exists",
        '∄' => "\\nexists",
        '¬' => "\\neg",
        '∧' => "\\wedge",
        '∨' => "\\vee",
        '⊕' => "\\oplus",
        '⊗' => "\\otimes",
        '⊥' => "\\perp",
        '∥' => "\\parallel",
        '∠' => "\\angle",
        '∂' => "\\partial",
        '∇' => "\\nabla",
        'ℏ' => "\\hbar",
        'ℓ' => "\\ell",
        'ℜ' => "\\Re",
        'ℑ' => "\\Im",
        'ℵ' => "\\aleph",
        'ℝ' => "\\mathbb{R}",
        'ℕ' => "\\mathbb{N}",
        'ℤ' => "\\mathbb{Z}",
        'ℚ' => "\\mathbb{Q}",
        'ℂ' => "\\mathbb{C}",
        '→' => "\\to",
        '←' => "\\leftarrow",
        '↔' => "\\leftrightarrow",
        '⇒' => "\\Rightarrow",
        '⇐' => "\\Leftarrow",
        '⇔' => "\\Leftrightarrow",
        '↦' => "\\mapsto",
        '↑' => "\\uparrow",
        '↓' => "\\downarrow",
        '…' => "\\ldots",
        '⋯' => "\\cdots",
        '⋮' => "\\vdots",
        '⋱' => "\\ddots",
        '′' => "'",
        '″' => "''",
        '°' => "^\\circ",
        '∑' => "\\sum",
        '∏' => "\\prod",
        '∐' => "\\coprod",
        '∫' => "\\int",
        '∬' => "\\iint",
        '∭' => "\\iiint",
        '∮' => "\\oint",
        '⋃' => "\\bigcup",
        '⋂' => "\\bigcap",
        '√' => "\\surd",
        '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{200b}' => "",
        _ => return None,
    })
}

/// N-ary operator character → TeX operator.
fn nary_op(chr: &str) -> String {
    let mut chars = chr.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => match symbol(c) {
            Some(cmd) if cmd.starts_with('\\') => cmd.to_string(),
            _ => escape_text(chr, false),
        },
        _ => escape_text(chr, false),
    }
}

/// Delimiter character → `\left` / `\right` argument.
fn delimiter(chr: &str) -> &'static str {
    match chr {
        "" => ".",
        "(" => "(",
        ")" => ")",
        "[" => "[",
        "]" => "]",
        "{" => "\\{",
        "}" => "\\}",
        "|" => "|",
        "‖" | "∥" => "\\|",
        "⟨" | "〈" => "\\langle",
        "⟩" | "〉" => "\\rangle",
        "⌊" => "\\lfloor",
        "⌋" => "\\rfloor",
        "⌈" => "\\lceil",
        "⌉" => "\\rceil",
        "/" => "/",
        _ => ".",
    }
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

/// Upright function names TeX knows as operators.
fn function_name(name: &str) -> Option<&'static str> {
    Some(match name.trim() {
        "sin" | "\\mathrm{sin}" => "\\sin",
        "cos" | "\\mathrm{cos}" => "\\cos",
        "tan" | "\\mathrm{tan}" => "\\tan",
        "cot" | "\\mathrm{cot}" => "\\cot",
        "sec" | "\\mathrm{sec}" => "\\sec",
        "csc" | "\\mathrm{csc}" => "\\csc",
        "arcsin" | "\\mathrm{arcsin}" => "\\arcsin",
        "arccos" | "\\mathrm{arccos}" => "\\arccos",
        "arctan" | "\\mathrm{arctan}" => "\\arctan",
        "sinh" | "\\mathrm{sinh}" => "\\sinh",
        "cosh" | "\\mathrm{cosh}" => "\\cosh",
        "tanh" | "\\mathrm{tanh}" => "\\tanh",
        "log" | "\\mathrm{log}" => "\\log",
        "ln" | "\\mathrm{ln}" => "\\ln",
        "lg" | "\\mathrm{lg}" => "\\lg",
        "exp" | "\\mathrm{exp}" => "\\exp",
        "lim" | "\\mathrm{lim}" => "\\lim",
        "max" | "\\mathrm{max}" => "\\max",
        "min" | "\\mathrm{min}" => "\\min",
        "sup" | "\\mathrm{sup}" => "\\sup",
        "inf" | "\\mathrm{inf}" => "\\inf",
        "det" | "\\mathrm{det}" => "\\det",
        "gcd" | "\\mathrm{gcd}" => "\\gcd",
        "deg" | "\\mathrm{deg}" => "\\deg",
        "dim" | "\\mathrm{dim}" => "\\dim",
        "ker" | "\\mathrm{ker}" => "\\ker",
        "arg" | "\\mathrm{arg}" => "\\arg",
        "Pr" | "\\mathrm{Pr}" => "\\Pr",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Budget;

    const NS: &str = r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math""#;

    fn tex(inner: &str) -> String {
        let xml = format!("<m:oMath {NS}>{inner}</m:oMath>");
        let budget = Budget::new(&crate::limits::Limits::default());
        let root = crate::xml::parse(xml.as_bytes(), 512, &budget).unwrap();
        let math = root.find("oMath").unwrap();
        omml_to_tex(math)
    }

    fn r(t: &str) -> String {
        format!("<m:r><m:t>{t}</m:t></m:r>")
    }

    #[test]
    fn fraction_and_scripts() {
        let f = format!(
            "<m:f><m:num>{}</m:num><m:den>{}</m:den></m:f>",
            r("a"),
            r("b")
        );
        assert_eq!(tex(&f), "\\frac{a}{b}");
        let s = format!(
            "<m:sSup><m:e>{}</m:e><m:sup>{}</m:sup></m:sSup>",
            r("x"),
            r("2")
        );
        assert_eq!(tex(&s), "{x}^{2}");
        let s = format!(
            "<m:sSubSup><m:e>{}</m:e><m:sub>{}</m:sub><m:sup>{}</m:sup></m:sSubSup>",
            r("x"),
            r("i"),
            r("2")
        );
        assert_eq!(tex(&s), "{x}_{i}^{2}");
    }

    #[test]
    fn quadratic_formula() {
        let x = format!(
            "{}<m:f><m:num>{}<m:rad><m:radPr><m:degHide m:val=\"1\"/></m:radPr><m:deg/><m:e>\
             <m:sSup><m:e>{}</m:e><m:sup>{}</m:sup></m:sSup>{}</m:e></m:rad></m:num>\
             <m:den>{}</m:den></m:f>",
            r("x="),
            r("−b±"),
            r("b"),
            r("2"),
            r("−4ac"),
            r("2a")
        );
        assert_eq!(tex(&x), "x=\\frac{−b\\pm\\sqrt{{b}^{2}−4ac}}{2a}");
    }

    #[test]
    fn nary_with_limits() {
        let n = format!(
            "<m:nary><m:naryPr><m:chr m:val=\"∑\"/><m:limLoc m:val=\"undOvr\"/></m:naryPr>\
             <m:sub>{}</m:sub><m:sup>{}</m:sup><m:e>{}</m:e></m:nary>",
            r("i=1"),
            r("n"),
            r("i")
        );
        assert_eq!(tex(&n), "\\sum\\limits_{i=1}^{n}{i}");
        // Default operator is the integral; hidden limits are dropped.
        let n = format!(
            "<m:nary><m:naryPr><m:subHide m:val=\"1\"/><m:supHide m:val=\"1\"/></m:naryPr>\
             <m:sub/><m:sup/><m:e>{}</m:e></m:nary>",
            r("f")
        );
        assert_eq!(tex(&n), "\\int{f}");
    }

    #[test]
    fn delimiters_functions_accents() {
        let d = format!(
            "<m:d><m:dPr><m:begChr m:val=\"[\"/><m:endChr m:val=\"]\"/></m:dPr>\
             <m:e>{}</m:e><m:e>{}</m:e></m:d>",
            r("a"),
            r("b")
        );
        assert_eq!(tex(&d), "\\left[ a \\middle| b \\right]");
        let f = format!(
            "<m:func><m:fName><m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>sin</m:t></m:r>\
             </m:fName><m:e>{}</m:e></m:func>",
            r("θ")
        );
        assert_eq!(tex(&f), "\\sin{\\theta}");
        let a = format!(
            "<m:acc><m:accPr><m:chr m:val=\"\u{20d7}\"/></m:accPr><m:e>{}</m:e></m:acc>",
            r("v")
        );
        assert_eq!(tex(&a), "\\vec{v}");
        let lim = format!(
            "<m:limLow><m:e>{}</m:e><m:lim>{}</m:lim></m:limLow>",
            "<m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>lim</m:t></m:r>",
            r("n→∞")
        );
        assert_eq!(tex(&lim), "\\lim_{n\\to\\infty}");
    }

    #[test]
    fn matrix_and_eq_array() {
        let m = format!(
            "<m:m><m:mr><m:e>{}</m:e><m:e>{}</m:e></m:mr><m:mr><m:e>{}</m:e><m:e>{}</m:e></m:mr></m:m>",
            r("1"),
            r("0"),
            r("0"),
            r("1")
        );
        assert_eq!(tex(&m), "\\begin{matrix} 1 & 0 \\\\ 0 & 1 \\end{matrix}");
        let e = format!(
            "<m:eqArr><m:e>{}</m:e><m:e>{}</m:e></m:eqArr>",
            r("x&amp;=1"),
            r("y&amp;=2")
        );
        assert_eq!(tex(&e), "\\begin{aligned} x&=1 \\\\ y&=2 \\end{aligned}");
    }

    #[test]
    fn text_is_escaped() {
        assert_eq!(tex(&r("a_b{c}%$#")), "a\\_b\\{c\\}\\%\\$\\#");
        assert_eq!(tex(&r("αx")), "\\alpha x");
        let nor = "<m:r><m:rPr><m:nor/></m:rPr><m:t>if x_1 &amp; {y}</m:t></m:r>";
        assert_eq!(tex(nor), "\\text{if x\\_1 \\& \\{y\\}}");
        // A backslash in run text never starts a TeX command.
        assert_eq!(tex(&r("\\input{x}")), "\\backslash input\\{x\\}");
    }

    #[test]
    fn deep_nesting_falls_back_to_text() {
        let mut inner = r("x");
        for _ in 0..200 {
            inner = format!(
                "<m:sSup><m:e>{inner}</m:e><m:sup>{}</m:sup></m:sSup>",
                r("2")
            );
        }
        let out = tex(&inner);
        assert!(out.contains('x'));
        assert!(out.matches("^{").count() <= MAX_MATH_DEPTH);
    }

    #[test]
    fn unknown_elements_keep_text() {
        assert_eq!(
            tex(&format!(
                "<m:box><m:e><m:foo>{}</m:foo></m:e></m:box>",
                r("z")
            )),
            "z"
        );
        assert_eq!(tex(""), "");
    }
}
