//! Differential: the streaming HTML builder (`HtmlRenderer::Auto`) must give
//! byte-identical Markdown to html5ever (`Tree`) for every input, and when
//! `Streaming` accepts an input its output must equal `Tree`'s too.
#![no_main]

use libfuzzer_sys::fuzz_target;
use markkit::{HtmlRenderer, Markkit};
use markkit_fuzz::{MAX_INPUT, check_markdown};

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT {
        return;
    }
    let html = String::from_utf8_lossy(data);
    let with = |r| Markkit::builder().html_renderer(r).build().extract_html_sync(&html);
    let tree = with(HtmlRenderer::Tree);
    let auto = with(HtmlRenderer::Auto);
    assert_eq!(tree.as_ref().ok(), auto.as_ref().ok(), "auto differs for {html:?}");
    if let Ok(streaming) = with(HtmlRenderer::Streaming) {
        assert_eq!(tree.as_ref().ok(), Some(&streaming), "streaming differs for {html:?}");
    }
    if let Ok(md) = auto {
        check_markdown(&md);
    }
});
