//! Structure-aware ODP: fuzzed automatic styles and `<office:presentation>`
//! body inside a valid package, so input reaches the ODF slide walker (T6).
#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use markkit::DocumentHint;
use markkit_fuzz::common::odp_with;
use markkit_fuzz::{MAX_INPUT, extract_and_check};

#[derive(Arbitrary, Debug)]
struct Input<'a> {
    automatic: &'a str,
    body: &'a str,
}

fuzz_target!(|input: Input<'_>| {
    if input.automatic.len() + input.body.len() > MAX_INPUT {
        return;
    }
    let bytes = odp_with(input.automatic, input.body, None);
    extract_and_check(&bytes, DocumentHint::file_name("fuzz.odp"));
});
