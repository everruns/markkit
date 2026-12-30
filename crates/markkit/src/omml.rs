//! Office Math (OMML, `m:oMath`) → TeX, for DOCX and PPTX equations.
//!
//! Decisions:
//! - TeX, because the IR's `Math`/`MathBlock` carry TeX and Markdown renders it as
//!   `$…$` / `$$…$$`, which LLMs read well.
//! - Structural elements map to their TeX shape (`f` → `\frac`, `sSup` → `^{}`, `nary` →
//!   `\sum_{}^{}`, `d` → `\left( … \right)`, `m` → `matrix`, ...). Unknown elements keep
//!   their text, so nothing is silently lost.
//! - Common Unicode math characters become TeX commands; anything else stays Unicode
//!   (KaTeX and MathJax accept it). TeX specials in run text are escaped.
//! - Recursion follows the XML tree, whose depth the parser already caps; output length
//!   is capped too.

// The character tables are shared with `crate::mathml` (ODT); an ODT-only build
// uses only those.
#![cfg_attr(not(any(feature = "docx", feature = "pptx")), allow(dead_code))]

use crate::xml::Element;

/// Longest TeX produced for one equation; more is cut.
const MAX_TEX: usize = 64 * 1024;

/// TeX for an `oMath` (or `oMathPara`) element.
pub(crate) fn to_tex(el: &Element) -> String {
    let mut out = String::new();
    write(el, &mut out);
    let tex = tidy(&out);
    if tex.len() > MAX_TEX {
        let mut cut = MAX_TEX;
        while !tex.is_char_boundary(cut) {
            cut -= 1;
        }
        return tex[..cut].to_string();
    }
    tex
}

/// Each `oMath` of an `oMathPara`, as display equations.
#[cfg_attr(not(feature = "docx"), allow(dead_code))] // PPTX has no display paragraphs
pub(crate) fn display_equations(para: &Element) -> Vec<String> {
    para.elements()
        .filter(|e| e.name == "oMath")
        .map(to_tex)
        .filter(|t| !t.is_empty())
        .collect()
}

fn tidy(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn write(el: &Element, out: &mut String) {
    if out.len() > MAX_TEX {
        return;
    }
    match el.name.as_str() {
        "r" => run(el, out),
        "f" => {
            let num = arg(el, "num");
            let den = arg(el, "den");
            let kind = el.child("fPr").and_then(|p| p.child_val("type"));
            match kind {
                Some("lin") => push(out, &format!("{num}/{den}")),
                Some("noBar") => push(
                    out,
                    &format!("\\genfrac{{}}{{}}{{0pt}}{{}}{{{num}}}{{{den}}}"),
                ),
                _ => push(out, &format!("\\frac{{{num}}}{{{den}}}")),
            }
        }
        "sSup" => push(out, &format!("{{{}}}^{{{}}}", arg(el, "e"), arg(el, "sup"))),
        "sSub" => push(out, &format!("{{{}}}_{{{}}}", arg(el, "e"), arg(el, "sub"))),
        "sSubSup" => push(
            out,
            &format!(
                "{{{}}}_{{{}}}^{{{}}}",
                arg(el, "e"),
                arg(el, "sub"),
                arg(el, "sup")
            ),
        ),
        "sPre" => push(
            out,
            &format!(
                "{{}}_{{{}}}^{{{}}}{{{}}}",
                arg(el, "sub"),
                arg(el, "sup"),
                arg(el, "e")
            ),
        ),
        "rad" => {
            let deg = arg(el, "deg");
            let hidden = el
                .child("radPr")
                .and_then(|p| p.child("degHide"))
                .is_some_and(|d| d.attr("val").is_none_or(|v| v != "0" && v != "off"));
            if deg.is_empty() || hidden {
                push(out, &format!("\\sqrt{{{}}}", arg(el, "e")));
            } else {
                push(out, &format!("\\sqrt[{deg}]{{{}}}", arg(el, "e")));
            }
        }
        "d" => {
            let pr = el.child("dPr");
            let beg = pr
                .and_then(|p| p.child_val("begChr"))
                .unwrap_or("(")
                .to_string();
            let end = pr
                .and_then(|p| p.child_val("endChr"))
                .unwrap_or(")")
                .to_string();
            let sep = pr
                .and_then(|p| p.child_val("sepChr"))
                .unwrap_or("|")
                .to_string();
            let parts: Vec<String> = el
                .elements()
                .filter(|e| e.name == "e")
                .map(content)
                .collect();
            push(
                out,
                &format!(
                    "\\left{} {} \\right{}",
                    delimiter(&beg),
                    parts.join(&format!(" {} ", symbol(&sep))),
                    delimiter(&end)
                ),
            );
        }
        "nary" => {
            let pr = el.child("naryPr");
            let chr = pr.and_then(|p| p.child_val("chr")).unwrap_or("∫");
            let op = match chr {
                "∑" => "\\sum",
                "∏" => "\\prod",
                "∐" => "\\coprod",
                "∫" => "\\int",
                "∬" => "\\iint",
                "∭" => "\\iiint",
                "∮" => "\\oint",
                "⋃" => "\\bigcup",
                "⋂" => "\\bigcap",
                "⋁" => "\\bigvee",
                "⋀" => "\\bigwedge",
                other => other,
            };
            let hidden = |name: &str| {
                pr.and_then(|p| p.child(name))
                    .is_some_and(|d| d.attr("val").is_none_or(|v| v != "0" && v != "off"))
            };
            let mut s = op.to_string();
            let sub = arg(el, "sub");
            let sup = arg(el, "sup");
            if !sub.is_empty() && !hidden("subHide") {
                s.push_str(&format!("_{{{sub}}}"));
            }
            if !sup.is_empty() && !hidden("supHide") {
                s.push_str(&format!("^{{{sup}}}"));
            }
            s.push_str(&format!(" {}", arg(el, "e")));
            push(out, &s);
        }
        "func" => push(
            out,
            &format!("{} {}", function_name(&arg(el, "fName")), arg(el, "e")),
        ),
        "acc" => {
            let chr = el
                .child("accPr")
                .and_then(|p| p.child_val("chr"))
                .unwrap_or("\u{302}");
            let cmd = match chr {
                "\u{300}" => "\\grave",
                "\u{301}" => "\\acute",
                "\u{303}" => "\\tilde",
                "\u{304}" | "\u{305}" | "¯" => "\\bar",
                "\u{306}" => "\\breve",
                "\u{307}" | "˙" => "\\dot",
                "\u{308}" | "¨" => "\\ddot",
                "\u{30C}" => "\\check",
                "\u{20D7}" | "→" => "\\vec",
                _ => "\\hat",
            };
            push(out, &format!("{cmd}{{{}}}", arg(el, "e")));
        }
        "bar" => {
            let top = el
                .child("barPr")
                .and_then(|p| p.child_val("pos"))
                .is_some_and(|p| p == "top");
            let cmd = if top { "\\overline" } else { "\\underline" };
            push(out, &format!("{cmd}{{{}}}", arg(el, "e")));
        }
        "groupChr" => {
            let pr = el.child("groupChrPr");
            let top = pr
                .and_then(|p| p.child_val("pos"))
                .is_some_and(|p| p == "top");
            let cmd = if top { "\\overbrace" } else { "\\underbrace" };
            push(out, &format!("{cmd}{{{}}}", arg(el, "e")));
        }
        "limLow" => push(
            out,
            &format!("{}_{{{}}}", function_name(&arg(el, "e")), arg(el, "lim")),
        ),
        "limUpp" => push(
            out,
            &format!("\\overset{{{}}}{{{}}}", arg(el, "lim"), arg(el, "e")),
        ),
        "m" => {
            let rows: Vec<String> = el
                .elements()
                .filter(|e| e.name == "mr")
                .map(|row| {
                    row.elements()
                        .filter(|e| e.name == "e")
                        .map(content)
                        .collect::<Vec<_>>()
                        .join(" & ")
                })
                .collect();
            push(
                out,
                &format!("\\begin{{matrix}} {} \\end{{matrix}}", rows.join(" \\\\ ")),
            );
        }
        "eqArr" => {
            let rows: Vec<String> = el
                .elements()
                .filter(|e| e.name == "e")
                .map(content)
                .collect();
            push(
                out,
                &format!(
                    "\\begin{{aligned}} {} \\end{{aligned}}",
                    rows.join(" \\\\ ")
                ),
            );
        }
        // Property elements carry no content.
        name if name.ends_with("Pr") => {}
        // `oMath`, `oMathPara`, `e`, `box`, `borderBox`, `phant` and anything unknown.
        _ => {
            for child in el.elements() {
                write(child, out);
            }
        }
    }
}

/// TeX of a named child argument (`num`, `e`, ...), empty when missing.
fn arg(el: &Element, name: &str) -> String {
    el.child(name).map(content).unwrap_or_default()
}

fn content(el: &Element) -> String {
    let mut s = String::new();
    for child in el.elements() {
        write(child, &mut s);
    }
    tidy(&s)
}

fn push(out: &mut String, s: &str) {
    if !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
    out.push_str(s);
}

/// `m:r`: text of `m:t`, with characters mapped. Plain (`m:nor`) text goes in `\text{}`.
fn run(el: &Element, out: &mut String) {
    let plain = el
        .child("rPr")
        .and_then(|p| p.child("nor"))
        .is_some_and(|n| n.attr("val").is_none_or(|v| v != "0" && v != "off"));
    let mut text = String::new();
    for t in el.elements().filter(|e| e.name == "t") {
        text.push_str(&t.text());
    }
    if text.is_empty() {
        return;
    }
    if plain {
        let escaped: String = text.chars().map(|c| escape(c, true)).collect();
        push(out, &format!("\\text{{{escaped}}}"));
        return;
    }
    let mut s = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, s: &mut String| {
        if !word.is_empty() {
            s.push_str(&function_name(word));
            word.clear();
        }
    };
    for c in text.chars() {
        if c.is_ascii_alphabetic() {
            word.push(c);
            continue;
        }
        flush(&mut word, &mut s);
        s.push_str(&symbol(&c.to_string()));
    }
    flush(&mut word, &mut s);
    // Separate from what came before only when a command would run into a letter.
    if s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && out.ends_with(|c: char| c.is_ascii_alphabetic())
    {
        out.push(' ');
    }
    out.push_str(&s);
}

const FUNCTIONS: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh",
    "coth", "log", "ln", "lg", "exp", "lim", "max", "min", "sup", "inf", "det", "gcd", "deg",
    "dim", "ker", "arg", "Pr",
];

pub(crate) fn function_name(name: &str) -> String {
    let trimmed = name.trim();
    if FUNCTIONS.contains(&trimmed) {
        format!("\\{trimmed} ")
    } else {
        name.to_string()
    }
}

pub(crate) fn escape(c: char, in_text: bool) -> String {
    match c {
        '\\' => if in_text {
            "\\textbackslash{}"
        } else {
            "\\backslash "
        }
        .to_string(),
        '{' | '}' | '%' | '$' | '#' | '&' | '_' => format!("\\{c}"),
        '^' => "\\hat{}".to_string(),
        '~' => "\\sim ".to_string(),
        _ => c.to_string(),
    }
}

pub(crate) fn delimiter(chr: &str) -> String {
    match chr {
        "" => ".".to_string(),
        "{" => "\\{".to_string(),
        "}" => "\\}".to_string(),
        "⟨" | "〈" => "\\langle".to_string(),
        "⟩" | "〉" => "\\rangle".to_string(),
        "⌊" => "\\lfloor".to_string(),
        "⌋" => "\\rfloor".to_string(),
        "⌈" => "\\lceil".to_string(),
        "⌉" => "\\rceil".to_string(),
        "‖" => "\\|".to_string(),
        "(" | ")" | "[" | "]" | "|" | "/" => chr.to_string(),
        _ => ".".to_string(),
    }
}

pub(crate) fn symbol(s: &str) -> String {
    let mut chars = s.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return s.chars().map(|c| symbol(&c.to_string())).collect();
    };
    let cmd = match c {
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
        'φ' => "\\phi",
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
        '∂' => "\\partial",
        '∇' => "\\nabla",
        '∅' => "\\emptyset",
        '±' => "\\pm",
        '∓' => "\\mp",
        '×' => "\\times",
        '÷' => "\\div",
        '·' | '⋅' => "\\cdot",
        '∘' => "\\circ",
        '∗' => "\\ast",
        '≤' => "\\leq",
        '≥' => "\\geq",
        '≠' => "\\neq",
        '≈' => "\\approx",
        '≡' => "\\equiv",
        '∼' => "\\sim",
        '≃' => "\\simeq",
        '≅' => "\\cong",
        '∝' => "\\propto",
        '≪' => "\\ll",
        '≫' => "\\gg",
        '∈' => "\\in",
        '∉' => "\\notin",
        '∋' => "\\ni",
        '⊂' => "\\subset",
        '⊃' => "\\supset",
        '⊆' => "\\subseteq",
        '⊇' => "\\supseteq",
        '∪' => "\\cup",
        '∩' => "\\cap",
        '∧' => "\\wedge",
        '∨' => "\\vee",
        '¬' => "\\neg",
        '∀' => "\\forall",
        '∃' => "\\exists",
        '→' => "\\to",
        '←' => "\\leftarrow",
        '↔' => "\\leftrightarrow",
        '⇒' => "\\Rightarrow",
        '⇐' => "\\Leftarrow",
        '⇔' => "\\Leftrightarrow",
        '↦' => "\\mapsto",
        '…' => "\\ldots",
        '⋯' => "\\cdots",
        '⋮' => "\\vdots",
        '⋱' => "\\ddots",
        '′' => "'",
        '″' => "''",
        'ℏ' => "\\hbar",
        'ℓ' => "\\ell",
        'ℝ' => "\\mathbb{R}",
        'ℕ' => "\\mathbb{N}",
        'ℤ' => "\\mathbb{Z}",
        'ℚ' => "\\mathbb{Q}",
        'ℂ' => "\\mathbb{C}",
        '√' => "\\surd",
        '∠' => "\\angle",
        '⊥' => "\\perp",
        '∥' => "\\parallel",
        '⊕' => "\\oplus",
        '⊗' => "\\otimes",
        '∑' => "\\sum",
        '∏' => "\\prod",
        '∫' => "\\int",
        '∮' => "\\oint",
        '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{2064}' | '\u{200B}' => "",
        _ => return escape(c, false),
    };
    if cmd.starts_with('\\') && cmd[1..].chars().all(|c| c.is_ascii_alphabetic()) {
        format!("{cmd} ")
    } else {
        cmd.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{Budget, Limits};

    fn tex(inner: &str) -> String {
        let xml = format!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">{inner}</m:oMath>"#
        );
        let el = crate::xml::parse(xml.as_bytes(), 64, &Budget::new(&Limits::default())).unwrap();
        to_tex(&el)
    }

    fn r(t: &str) -> String {
        format!("<m:r><m:t>{t}</m:t></m:r>")
    }

    #[test]
    fn fractions_scripts_and_roots() {
        assert_eq!(
            tex(&format!(
                "<m:f><m:num>{}</m:num><m:den>{}</m:den></m:f>",
                r("a+b"),
                r("2")
            )),
            "\\frac{a+b}{2}"
        );
        assert_eq!(
            tex(&format!(
                "{}<m:sSup><m:e>{}</m:e><m:sup>{}</m:sup></m:sSup>",
                r("E=m"),
                r("c"),
                r("2")
            )),
            "E=m {c}^{2}"
        );
        assert_eq!(
            tex(&format!(
                "<m:sSub><m:e>{}</m:e><m:sub>{}</m:sub></m:sSub>",
                r("x"),
                r("i")
            )),
            "{x}_{i}"
        );
        assert_eq!(
            tex(&format!(
                "<m:rad><m:radPr><m:degHide m:val=\"1\"/></m:radPr><m:deg/><m:e>{}</m:e></m:rad>",
                r("x")
            )),
            "\\sqrt{x}"
        );
        assert_eq!(
            tex(&format!(
                "<m:rad><m:deg>{}</m:deg><m:e>{}</m:e></m:rad>",
                r("3"),
                r("y")
            )),
            "\\sqrt[3]{y}"
        );
    }

    #[test]
    fn operators_delimiters_functions_and_matrices() {
        let sum = format!(
            "<m:nary><m:naryPr><m:chr m:val=\"∑\"/></m:naryPr><m:sub>{}</m:sub><m:sup>{}</m:sup><m:e>{}</m:e></m:nary>",
            r("i=1"),
            r("n"),
            r("i")
        );
        assert_eq!(tex(&sum), "\\sum_{i=1}^{n} i");
        let paren = format!("<m:d><m:e>{}</m:e></m:d>", r("x+1"));
        assert_eq!(tex(&paren), "\\left( x+1 \\right)");
        let set = format!(
            "<m:d><m:dPr><m:begChr m:val=\"{{\"/><m:endChr m:val=\"}}\"/></m:dPr><m:e>{}</m:e></m:d>",
            r("a")
        );
        assert_eq!(tex(&set), "\\left\\{ a \\right\\}");
        let func = format!(
            "<m:func><m:fName>{}</m:fName><m:e>{}</m:e></m:func>",
            r("sin"),
            r("θ")
        );
        assert_eq!(tex(&func), "\\sin \\theta");
        let matrix = format!(
            "<m:m><m:mr><m:e>{}</m:e><m:e>{}</m:e></m:mr><m:mr><m:e>{}</m:e><m:e>{}</m:e></m:mr></m:m>",
            r("1"),
            r("0"),
            r("0"),
            r("1")
        );
        assert_eq!(
            tex(&matrix),
            "\\begin{matrix} 1 & 0 \\\\ 0 & 1 \\end{matrix}"
        );
    }

    #[test]
    fn symbols_text_and_escapes() {
        assert_eq!(tex(&r("α≤β")), "\\alpha \\leq \\beta");
        assert_eq!(tex(&r("100%")), "100\\%");
        assert_eq!(
            tex("<m:r><m:rPr><m:nor/></m:rPr><m:t>if x_1</m:t></m:r>"),
            "\\text{if x\\_1}"
        );
        assert_eq!(tex(&r("x\u{2061}")), "x");
    }

    #[test]
    fn unknown_elements_keep_their_text_and_output_is_bounded() {
        assert_eq!(tex(&format!("<m:newThing>{}</m:newThing>", r("z"))), "z");
        let big = r(&"x".repeat(MAX_TEX + 10));
        assert!(tex(&big).len() <= MAX_TEX);
    }
}
