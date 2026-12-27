//! Structure-aware ODT: fuzzed automatic styles and `<office:text>` body
//! inside a valid package, so input reaches the ODF text walker (T6).
#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use markkit::DocumentHint;
use markkit_fuzz::common::odt_with;
use markkit_fuzz::{MAX_INPUT, extract_and_check};

#[derive(Arbitrary, Debug)]
struct Input<'a> {
    automatic: &'a str,
    body: &'a str,
    styles: Option<&'a str>,
}

fuzz_target!(|input: Input<'_>| {
    let size = input.automatic.len() + input.body.len() + input.styles.map_or(0, str::len);
    if size > MAX_INPUT {
        return;
    }
    let bytes = odt_with(input.automatic, input.body, input.styles, None);
    extract_and_check(&bytes, DocumentHint::file_name("fuzz.odt"));
});
