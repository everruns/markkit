//! `Markkit::parse_html_page` with a filter driven by the input: events stay
//! balanced, every render stays under `max_output_size`, and re-serialized
//! HTML carries no script, event handler or `javascript:` URL (S24).
#![no_main]

use libfuzzer_sys::fuzz_target;
use markkit::html::{Action, ElementView, Event, RenderOptions};
use markkit::rules::ElementAction;
use markkit::{Limits, Markkit};
use markkit_fuzz::{MAX_INPUT, check_markdown};

const MAX_OUT: usize = 64 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT || data.is_empty() {
        return;
    }
    let seed = data[0];
    let html = String::from_utf8_lossy(&data[1..]);
    let m = Markkit::builder()
        .limits(Limits::default().max_output_size(MAX_OUT))
        .build();
    let Ok(page) = m.parse_html_page(&html, None) else {
        return;
    };
    let mut depth = 0i64;
    let mut pick = None;
    for (i, e) in page.events().enumerate() {
        match e {
            Event::Start(el) => {
                depth += 1;
                let _ = (el.text_len(), el.hidden(), el.depth());
                if i % 7 == usize::from(seed % 7) {
                    pick = Some(el.key());
                }
            }
            Event::End(_) => depth -= 1,
            Event::Text(_) => {}
        }
        assert!(depth >= 0);
    }
    assert_eq!(depth, 0);
    let mut filter = |el: &ElementView<'_>| {
        let h = el.name().len() as u8 ^ seed ^ el.depth() as u8;
        match h % 5 {
            0 => Action::Skip,
            1 => Action::Unwrap,
            2 => Action::As(ElementAction::Paragraph),
            _ => Action::Keep,
        }
    };
    let opts = RenderOptions::new();
    if let Ok(md) = page.markdown(pick, &opts, &mut filter) {
        assert!(md.len() <= MAX_OUT);
        check_markdown(&md);
    }
    if let Ok(text) = page.text(pick, &opts, &mut filter) {
        assert!(text.len() <= MAX_OUT);
    }
    if let Ok(out) = page.html(pick, &opts, &mut filter) {
        assert!(out.len() <= MAX_OUT);
        // Re-parse: nothing script-capable survives.
        let again = m.parse_html_page(&out, None).unwrap();
        for e in again.events() {
            if let Event::Start(el) = e {
                assert!(!matches!(el.name(), "script" | "iframe" | "object" | "embed"), "{out:?}");
                for (k, v) in el.attrs() {
                    assert!(!k.to_ascii_lowercase().starts_with("on"), "{out:?}");
                    let v: String = v.chars().filter(|c| !c.is_whitespace()).collect();
                    assert!(!v.to_ascii_lowercase().starts_with("javascript:"), "{out:?}");
                }
            }
        }
    }
});
