//! Structure-aware PPTX: fuzzed slide `spTree` XML and notes inside a valid
//! package, so input reaches the PresentationML walker (T6).
#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use markkit::DocumentHint;
use markkit_fuzz::common::{PSlide, pptx};
use markkit_fuzz::{MAX_INPUT, extract_and_check};

#[derive(Arbitrary, Debug)]
struct Slide<'a> {
    shapes: &'a str,
    notes: Option<&'a str>,
    hidden: bool,
    link: Option<(&'a str, &'a str)>,
}

fuzz_target!(|slides: Vec<Slide<'_>>| {
    let size: usize = slides
        .iter()
        .map(|s| s.shapes.len() + s.notes.map_or(0, str::len))
        .sum();
    if size > MAX_INPUT || slides.len() > 16 {
        return;
    }
    let slides: Vec<PSlide<'_>> = slides
        .iter()
        .map(|s| PSlide {
            shapes: s.shapes.to_owned(),
            notes: s.notes,
            hidden: s.hidden,
            links: s.link.into_iter().collect(),
        })
        .collect();
    extract_and_check(&pptx(&slides), DocumentHint::file_name("fuzz.pptx"));
});
