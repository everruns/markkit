//! Right-to-left (Arabic, Hebrew, Persian, Urdu) reading order for PDF text.
//!
//! Decisions:
//! - Mainstream producers (Word, LibreOffice, Chrome/Skia, InDesign) paint
//!   shaped glyphs left to right in display (visual) order, and the analyzer
//!   sorts words by x, so a line arrives as its visual string. Recovering the
//!   logical string applies Unicode Bidi rule L2 to that visual string, with
//!   levels from a simplified W/N/I pass (one paragraph, no explicit
//!   embeddings). L2 is an involution for a fixed level assignment, so this
//!   inverts the display of ordinary single-direction lines with embedded
//!   Latin and number runs. It is not a full Unicode Bidi engine.
//! - Some PDFs carry logical order in the text layer instead. `PdfRtl::Auto`
//!   votes per line on word-shape evidence (Arabic joining forms, word-final
//!   letters, the Arabic article, function words, sentence punctuation), then
//!   the page total, then falls back to visual order (the common producer
//!   behaviour). Lines decided without their own evidence are counted so the
//!   caller can flag them (`pdf_rtl_uncertain`).
//! - Clusters (a base plus following marks/joiners) move as units; brackets at
//!   odd levels are mirrored back. Presentation forms (U+FB1D–FDFF,
//!   U+FE70–FEFC) expand to base letters except under `Preserve`.
//! - Lines with explicit bidi controls (LRM/RLM/ALM, embeddings, isolates) or
//!   over `MAX_LINE_BYTES` keep their sequence and count as uncertain. All work
//!   is linear in the line and charged to the analyzer's work budget.
//! - Layout spans/words keep the decoded strings; only semantic text changes.

use std::borrow::Cow;

use super::rtl_tables::{CLASSES, FORMS};

/// Longest line (UTF-8 bytes) that is reordered; longer lines keep sequence.
pub(super) const MAX_LINE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    L,
    R,
    En,
    An,
    Es,
    Et,
    Cs,
    Nsm,
    Bn,
    Ws,
    On,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Form {
    None,
    Isol,
    Init,
    Medi,
    Fina,
}

pub(super) fn class(c: char) -> Class {
    let cp = c as u32;
    match c {
        '0'..='9' => return Class::En,
        '+' | '-' => return Class::Es,
        '#' | '$' | '%' | '°' | '¢' | '£' | '¤' | '¥' | '€' | '±' => return Class::Et,
        ',' | '.' | ':' | '/' | '\u{A0}' => return Class::Cs,
        '\u{200B}'..='\u{200D}' | '\u{FEFF}' | '\u{AD}' => return Class::Bn,
        '\u{0300}'..='\u{036F}' | '\u{FE00}'..='\u{FE0F}' | '\u{FE20}'..='\u{FE2F}' => {
            return Class::Nsm;
        }
        '\u{200F}' => return Class::R,
        _ => {}
    }
    if let Ok(i) = CLASSES.binary_search_by(|&(lo, hi, _)| {
        if hi < cp {
            std::cmp::Ordering::Less
        } else if lo > cp {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        return CLASSES[i].2;
    }
    if c.is_whitespace() {
        Class::Ws
    } else if c.is_alphanumeric() {
        Class::L
    } else {
        Class::On
    }
}

/// Any strong right-to-left character.
pub(super) fn has_rtl(s: &str) -> bool {
    s.chars().any(|c| c >= '\u{0590}' && class(c) == Class::R)
}

/// Explicit bidi formatting characters: the producer already encoded an order.
pub(super) fn has_controls(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
    })
}

fn form(c: char) -> Option<(Form, &'static [u16; 4])> {
    let cp = u16::try_from(c as u32).ok()?;
    if !(0xFB1D..=0xFEFC).contains(&cp) {
        return None;
    }
    let i = FORMS.binary_search_by_key(&cp, |e| e.0).ok()?;
    Some((FORMS[i].1, &FORMS[i].2))
}

fn push_expanded(out: &mut String, c: char) {
    match form(c) {
        Some((_, units)) => out.extend(
            units
                .iter()
                .take_while(|u| **u != 0)
                .filter_map(|u| char::from_u32(u32::from(*u))),
        ),
        None => out.push(c),
    }
}

/// Presentation forms expanded to base letters.
pub(super) fn expand(s: &str) -> Cow<'_, str> {
    if !s.chars().any(|c| form(c).is_some()) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        push_expanded(&mut out, c);
    }
    Cow::Owned(out)
}

/// One glyph's multi-character Unicode that must stay together when a visual
/// word is reversed: lam-alef ligatures become their presentation form (the
/// expansion restores the two letters in logical order).
pub(super) fn ligature(t: &str) -> Option<char> {
    let mut it = t.chars();
    let (Some('\u{0644}'), Some(alef), None) = (it.next(), it.next(), it.next()) else {
        return None;
    };
    Some(match alef {
        '\u{0622}' => '\u{FEF5}',
        '\u{0623}' => '\u{FEF7}',
        '\u{0625}' => '\u{FEF9}',
        '\u{0627}' => '\u{FEFB}',
        _ => return None,
    })
}

/// Cluster boundaries: a base plus following marks/joiners.
fn clusters(s: &str) -> impl Iterator<Item = &str> {
    let mut rest = s;
    std::iter::from_fn(move || {
        let mut it = rest.char_indices();
        it.next()?;
        let end = it
            .find(|&(_, c)| !matches!(class(c), Class::Nsm | Class::Bn))
            .map_or(rest.len(), |(i, _)| i);
        let (head, tail) = rest.split_at(end);
        rest = tail;
        Some(head)
    })
}

/// A word painted right to left (glyph advance runs leftwards) carries its
/// characters in logical order; flip it so the line reads as one visual string.
pub(super) fn reverse_clusters(s: &str) -> String {
    let parts = clusters(s).collect::<Vec<_>>();
    parts.into_iter().rev().collect()
}

/// Order votes for one line or page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Votes {
    pub logical: u32,
    pub visual: u32,
}

impl Votes {
    pub fn add(&mut self, o: Votes) {
        self.logical += o.logical;
        self.visual += o.visual;
    }
    /// `Some(true)` = visual order, `Some(false)` = logical, `None` = no evidence.
    pub fn decide(self) -> Option<bool> {
        match self.visual.cmp(&self.logical) {
            std::cmp::Ordering::Greater => Some(true),
            std::cmp::Ordering::Less => Some(false),
            std::cmp::Ordering::Equal => None,
        }
    }
}

/// Letters that only end a word (Hebrew finals; Arabic teh marbuta, alef
/// maksura; Urdu yeh barree, noon ghunna, heh goal with hamza).
const FINAL_ONLY: &[char] = &[
    'ך', 'ם', 'ן', 'ף', 'ץ', '\u{0629}', '\u{0649}', '\u{06D2}', '\u{06BA}', '\u{06C3}',
];
/// Frequent function words, logical spelling; none is a word when reversed.
const FUNCTION_WORDS: &[&str] = &[
    // Arabic
    "في", "من", "عن", "هذا", "هذه", "إلى", "أن", "كان", "مع", "قد", // Persian
    "از", "به", "که", "را", "این", "است", "با", "برای", "شده", "می", // Urdu
    "کے", "کا", "کو", "سے", "ہے", "اور", "پر", "یہ", "وہ", "کہ", // Hebrew
    "של", "את", "הוא", "זה", "כי", "היא", "גם", "אני", "לא", "על",
];
const TERMINAL: &[char] = &['.', '?', '!', ':', '\u{061F}', '\u{06D4}', '\u{061B}', '…'];

fn base_letters(run: &str) -> Vec<char> {
    let mut s = String::new();
    for c in run.chars() {
        push_expanded(&mut s, c);
    }
    s.chars().filter(|c| class(*c) == Class::R).collect()
}

/// Order evidence in one line's visual string (words joined left to right).
pub(super) fn evidence(line: &str) -> Votes {
    let mut v = Votes::default();
    for token in line.split_whitespace() {
        // Maximal runs of RTL letters (with their marks) inside the token.
        let mut start = None;
        let mut runs = Vec::new();
        for (i, c) in token.char_indices() {
            let rtl =
                matches!(class(c), Class::R | Class::Nsm | Class::Bn) && !TERMINAL.contains(&c);
            match (rtl, start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    runs.push(&token[s..i]);
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            runs.push(&token[s..]);
        }
        for run in runs {
            let raw = run
                .chars()
                .filter(|c| class(*c) == Class::R)
                .collect::<Vec<_>>();
            if raw.len() < 2 {
                continue;
            }
            let (first, last) = (raw[0], raw[raw.len() - 1]);
            match form(first).map(|f| f.0) {
                Some(Form::Fina) => v.visual += 1,
                Some(Form::Init) => v.logical += 1,
                _ => {}
            }
            match form(last).map(|f| f.0) {
                Some(Form::Init) => v.visual += 1,
                Some(Form::Fina) => v.logical += 1,
                _ => {}
            }
            let letters = base_letters(run);
            if letters.len() < 2 {
                continue;
            }
            let (first, last) = (letters[0], letters[letters.len() - 1]);
            if FINAL_ONLY.contains(&last) {
                v.logical += 1;
            }
            if FINAL_ONLY.contains(&first) {
                v.visual += 1;
            }
            if letters.len() >= 4 {
                if letters[..2] == ['\u{0627}', '\u{0644}'] {
                    v.logical += 1;
                }
                if letters[letters.len() - 2..] == ['\u{0644}', '\u{0627}'] {
                    v.visual += 1;
                }
            }
            for w in FUNCTION_WORDS {
                if letters.iter().copied().eq(w.chars()) {
                    v.logical += 1;
                } else if letters.iter().copied().eq(w.chars().rev()) {
                    v.visual += 1;
                }
            }
        }
    }
    // Sentence punctuation follows the last letter in logical order, so it
    // sits at the left end of a visual right-to-left line.
    let t = line.trim();
    let strong = |c: Option<char>| c.map(class);
    let mut chars = t.chars();
    if let (Some(p), next) = (chars.next(), strong(chars.find(|c| !c.is_whitespace())))
        && TERMINAL.contains(&p)
        && next == Some(Class::R)
    {
        v.visual += 1;
    }
    let mut rev = t.chars().rev();
    if let (Some(p), prev) = (rev.next(), strong(rev.find(|c| !c.is_whitespace())))
        && TERMINAL.contains(&p)
        && prev == Some(Class::R)
    {
        v.logical += 1;
    }
    v
}

/// Paragraph direction of a visual line: its logical start is the right end
/// of an RTL paragraph and the left end of an LTR one, so matching strong ends
/// decide; otherwise the page direction `fallback` (`true` = RTL).
fn visual_base(words: &[&str], fallback: bool) -> bool {
    let strong = |c: char| match class(c) {
        Class::R => Some(true),
        Class::L => Some(false),
        _ => None,
    };
    let left = words.iter().flat_map(|w| w.chars()).find_map(strong);
    let right = words
        .iter()
        .rev()
        .flat_map(|w| w.chars().rev())
        .find_map(strong);
    match (left, right) {
        (Some(a), Some(b)) if a == b => a,
        _ => fallback,
    }
}

/// One reordered fragment: text from source word `word`, preceded by a space
/// when `space`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Piece {
    pub word: usize,
    pub text: String,
    pub space: bool,
}

const SPACE: usize = usize::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    L,
    R,
    Num,
    Neutral,
}

/// Reorder one visual-order line (words left to right; `spaces[i]` = a space
/// precedes word `i`) into logical order. `base`: `Some(true)` RTL paragraph,
/// `Some(false)` LTR, `None` = from the line's strong ends, else `fallback`.
pub(super) fn reorder(
    words: &[&str],
    spaces: &[bool],
    base: Option<bool>,
    fallback: bool,
) -> Vec<Piece> {
    let mut units: Vec<(usize, Cow<'_, str>)> = Vec::new();
    for (i, w) in words.iter().enumerate() {
        let space = i > 0 && spaces.get(i).copied().unwrap_or(false);
        if space {
            units.push((SPACE, Cow::Borrowed(" ")));
        }
        for c in clusters(w) {
            // A mark painted as its own glyph run still belongs to its base.
            let attach = !space
                && c.chars()
                    .next()
                    .is_some_and(|ch| matches!(class(ch), Class::Nsm | Class::Bn));
            match units.last_mut() {
                Some((word, prev)) if attach && *word != SPACE => prev.to_mut().push_str(c),
                _ => units.push((i, Cow::Borrowed(c))),
            }
        }
    }
    let rtl = base.unwrap_or_else(|| visual_base(words, fallback));
    let classes = units
        .iter()
        .map(|(_, c)| c.chars().next().map_or(Class::Ws, class))
        .collect::<Vec<_>>();
    let n = units.len();
    let mut dirs = classes
        .iter()
        .map(|c| match c {
            Class::L => Dir::L,
            Class::R => Dir::R,
            Class::En | Class::An => Dir::Num,
            _ => Dir::Neutral,
        })
        .collect::<Vec<_>>();
    // W4: a single separator between numbers joins them; W5: terminators
    // touching a number belong to it.
    for i in 1..n.saturating_sub(1) {
        if matches!(classes[i], Class::Es | Class::Cs)
            && dirs[i - 1] == Dir::Num
            && dirs[i + 1] == Dir::Num
        {
            dirs[i] = Dir::Num;
        }
    }
    for i in 0..n {
        if classes[i] == Class::Et && dirs[i] == Dir::Neutral {
            let touches = |mut j: usize, step: isize| loop {
                match j.checked_add_signed(step) {
                    Some(k) if k < n => {
                        if dirs[k] == Dir::Num {
                            return true;
                        }
                        if classes[k] != Class::Et {
                            return false;
                        }
                        j = k;
                    }
                    _ => return false,
                }
            };
            if touches(i, -1) || touches(i, 1) {
                dirs[i] = Dir::Num;
            }
        }
    }
    let edge = if rtl { Dir::R } else { Dir::L };
    // W7 (visual): European numbers continuing Latin text (left neighbour
    // strong L, as `ABC-123` or `PDF 2026`) are part of that L run.
    let mut cur = edge;
    for i in 0..n {
        match dirs[i] {
            Dir::Num if rtl && cur == Dir::L && classes[i] != Class::An => dirs[i] = Dir::L,
            Dir::L | Dir::R => cur = dirs[i],
            _ => {}
        }
    }
    // Nearest non-neutral direction on each side (edges = base).
    let strong_side = |dirs: &[Dir], forward: bool, numbers_as_r: bool| {
        let mut out = vec![edge; n];
        let mut cur = edge;
        let idx: Box<dyn Iterator<Item = usize>> = if forward {
            Box::new(0..n)
        } else {
            Box::new((0..n).rev())
        };
        for i in idx {
            out[i] = cur;
            match dirs[i] {
                Dir::Num if numbers_as_r => cur = Dir::R,
                Dir::Neutral | Dir::Num => {}
                d => cur = d,
            }
        }
        out
    };
    let (left, right) = (
        strong_side(&dirs, true, true),
        strong_side(&dirs, false, true),
    );
    let right_strong = strong_side(&dirs, false, false);
    let mut levels = vec![0u8; n];
    for i in 0..n {
        let d = match dirs[i] {
            Dir::Neutral if rtl && left[i] == right[i] => left[i],
            d => d,
        };
        levels[i] = match (rtl, d) {
            (true, Dir::R) => 1,
            (true, Dir::Neutral) => 1,
            (true, _) => 2,
            (false, Dir::R) => 1,
            // In an LTR paragraph a number rises only when it belongs to the
            // right-to-left text on its right (displayed to the run's left).
            (false, Dir::Num) if right_strong[i] == Dir::R => 2,
            (false, _) => 0,
        };
    }
    // LTR paragraph: neutrals inside right-to-left text join it.
    if !rtl {
        let mut prev = 0u8;
        let mut next = vec![0u8; n];
        let mut cur = 0u8;
        for i in (0..n).rev() {
            next[i] = cur;
            if dirs[i] != Dir::Neutral {
                cur = levels[i];
            }
        }
        for i in 0..n {
            if dirs[i] == Dir::Neutral {
                levels[i] = u8::from(prev >= 1 && next[i] >= 1);
            } else {
                prev = levels[i];
            }
        }
    }
    // L2: reverse every maximal run at or above each level, highest first.
    let mut order = (0..n).collect::<Vec<_>>();
    let max = levels.iter().copied().max().unwrap_or(0);
    for level in (1..=max).rev() {
        let mut i = 0;
        while i < n {
            if levels[order[i]] >= level {
                let start = i;
                while i < n && levels[order[i]] >= level {
                    i += 1;
                }
                order[start..i].reverse();
            } else {
                i += 1;
            }
        }
    }
    let mut pieces: Vec<Piece> = Vec::new();
    let mut space = false;
    let mut prev = SPACE;
    for k in order {
        let (word, ref text) = units[k];
        if word == SPACE {
            space = true;
            prev = SPACE;
            continue;
        }
        if word != prev || space || pieces.is_empty() {
            pieces.push(Piece {
                word,
                text: String::new(),
                space,
            });
        }
        let piece = pieces.last_mut().expect("pushed above");
        for c in text.chars() {
            let c = if levels[k] % 2 == 1 { mirror(c) } else { c };
            push_expanded(&mut piece.text, c);
        }
        space = false;
        prev = word;
    }
    pieces
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        c => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(s: &str, base: Option<bool>) -> String {
        let words = s.split(' ').collect::<Vec<_>>();
        let spaces = vec![true; words.len()];
        let mut out = String::new();
        for p in reorder(&words, &spaces, base, true) {
            if p.space {
                out.push(' ');
            }
            out.push_str(&p.text);
        }
        out
    }
    fn visual(s: &str) -> String {
        // Display of a simple RTL line: reverse, keeping LTR runs.
        line(s, Some(true))
    }

    #[test]
    fn reverses_rtl_and_keeps_ltr_runs() {
        assert_eq!(line("םלוע םולש", Some(true)), "שלום עולם");
        assert_eq!(line("ديدج PDF فلم", Some(true)), "ملف PDF جديد");
        assert_eq!(
            line("ﺭﻻﻭﺩ 1,234.50 ﻎﻠﺒﻤﻟﺍ", Some(true)),
            "المبلغ 1,234.50 دولار"
        );
        assert_eq!(
            line("2026 (ABC-123) תינובשח", Some(true)),
            "חשבונית (ABC-123) 2026"
        );
        assert_eq!(line("ABC 123 םולש", Some(true)), "שלום ABC 123");
    }

    #[test]
    fn involution_on_simple_lines() {
        for s in [
            "שלום עולם",
            "ملف PDF جديد",
            "رقم الطلب 12345",
            "תאריך 2026/04/18",
        ] {
            assert_eq!(visual(&visual(s)), s);
        }
    }

    #[test]
    fn ltr_paragraph_reverses_only_rtl_spans() {
        assert_eq!(
            line("Item: 12345 הנמזה רפסמ / END", Some(false)),
            "Item: מספר הזמנה 12345 / END"
        );
        assert_eq!(line("Item: םולש / END", None), "Item: שלום / END");
        // Mixed ends follow the page direction.
        assert_eq!(line("test@example.org ראוד", None), "דואר test@example.org");
    }

    #[test]
    fn marks_stay_with_their_base() {
        // Visual order keeps each base before its marks.
        assert_eq!(line("םוֹלָשׁ", Some(true)), "שׁלָוֹם");
        assert_eq!(line("ﺎﺒًﺣَﺮْﻣَ", Some(true)), "مَرْحَبًا");
    }

    #[test]
    fn lam_alef_ligature_expands_in_logical_order() {
        assert_eq!(ligature("لا"), Some('\u{FEFB}'));
        assert_eq!(ligature("ل"), None);
        // visual "م" + lam-alef + "س" → "سلام"
        assert_eq!(line("م\u{FEFB}س", Some(true)), "سلام");
    }

    #[test]
    fn evidence_votes() {
        assert_eq!(evidence("שלום עולם").decide(), Some(false));
        assert_eq!(evidence("םלוע םולש").decide(), Some(true));
        assert_eq!(evidence("السلام عليكم").decide(), Some(false));
        assert_eq!(evidence("ﻢﻜﻴﻠﻋ ﻡﻼﺴﻟﺍ").decide(), Some(true));
        assert_eq!(evidence("؟ﻝﺍﺆﺳ").decide(), Some(true));
        assert_eq!(evidence("hello world").decide(), None);
        assert_eq!(evidence("").decide(), None);
    }

    #[test]
    fn controls_and_classes() {
        assert!(has_controls("a\u{202E}b"));
        assert!(!has_controls("שלום"));
        assert!(has_rtl("abc ש"));
        assert!(!has_rtl("abc 123"));
        assert_eq!(class('\u{0661}'), Class::An);
        assert_eq!(class('\u{06F1}'), Class::En);
        assert_eq!(expand("ﻡﻼﺴﻟﺍ"), "ملاسلا");
    }

    #[test]
    fn empty_and_hostile_inputs() {
        assert!(reorder(&[], &[], None, true).is_empty());
        let marks = "\u{064B}".repeat(1000);
        let out = reorder(&[&marks], &[false], Some(true), true);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, marks);
    }
}
