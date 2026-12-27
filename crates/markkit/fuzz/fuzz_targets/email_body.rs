//! Provider-decoded email bodies (`email::extract_body`, T7): quote/signature
//! cleanup on text and HTML alternatives. Oracle: `clean` is a prefix of
//! `full`; omission spans are non-empty, disjoint, in bounds and on UTF-8
//! boundaries of `full`; HTML-sourced `full` (Markdown) passes S17.
#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use markkit::Limits;
use markkit::email::{EmailBody, extract_body};
use markkit_fuzz::{MAX_INPUT, check_markdown};

#[derive(Arbitrary, Debug)]
struct Input<'a> {
    text: Option<&'a str>,
    html: Option<&'a str>,
}

fuzz_target!(|input: Input<'_>| {
    let size = input.text.map_or(0, str::len) + input.html.map_or(0, str::len);
    if size > MAX_INPUT {
        return;
    }
    let body = EmailBody {
        text: input.text,
        html: input.html,
    };
    let Ok(view) = extract_body(body, Limits::default()) else {
        return;
    };
    assert!(
        view.full.starts_with(&view.clean),
        "clean is not a prefix of full: {view:?}"
    );
    if view.source == "html" {
        check_markdown(&view.full);
    }
    let mut spans: Vec<_> = view.omitted.iter().map(|o| (o.start, o.end)).collect();
    spans.sort_unstable();
    let mut prev_end = 0;
    for (start, end) in spans {
        assert!(
            start < end,
            "empty or inverted span {start}..{end} in {view:?}"
        );
        assert!(start >= prev_end, "overlapping spans in {view:?}");
        assert!(
            end <= view.full.len(),
            "span past end {start}..{end} in {view:?}"
        );
        assert!(
            view.full.is_char_boundary(start) && view.full.is_char_boundary(end),
            "span off a char boundary {start}..{end} in {view:?}"
        );
        prev_end = end;
    }
});
