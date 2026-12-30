//! Raw DocLang XML (T10): bounded XML tree, flow/inline regrouping, OTSL
//! table spans, list/track splitting, thread merging.
#![no_main]

use libfuzzer_sys::fuzz_target;
use markkit::DocumentHint;
use markkit_fuzz::{MAX_INPUT, extract_and_check};

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT {
        return;
    }
    extract_and_check(data, DocumentHint::file_name("fuzz.dclg"));
});
