//! Structure-aware EPUB: a valid container whose OPF and chapters are fuzzed,
//! so input reaches the spine walk and the XHTML-through-HTML path (T6).
#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use markkit::DocumentHint;
use markkit_fuzz::common::{epub, epub_opf, xhtml};
use markkit_fuzz::{MAX_INPUT, extract_and_check};

#[derive(Arbitrary, Debug)]
struct Input<'a> {
    /// Raw OPF; `None` uses a well-formed OPF over the chapters below.
    opf: Option<&'a str>,
    title: &'a str,
    /// Chapter body, wrapped in XHTML unless `raw` is set.
    chapters: Vec<(&'a str, bool)>,
}

fuzz_target!(|input: Input<'_>| {
    let size = input.opf.map_or(0, str::len)
        + input.title.len()
        + input.chapters.iter().map(|(c, _)| c.len()).sum::<usize>();
    if size > MAX_INPUT || input.chapters.len() > 16 {
        return;
    }
    let ids: Vec<String> = (0..input.chapters.len()).map(|i| format!("c{i}")).collect();
    let hrefs: Vec<String> = ids.iter().map(|id| format!("{id}.xhtml")).collect();
    let paths: Vec<String> = hrefs.iter().map(|h| format!("OEBPS/{h}")).collect();
    let docs: Vec<Vec<u8>> = input
        .chapters
        .iter()
        .map(|(body, raw)| {
            if *raw {
                body.as_bytes().to_vec()
            } else {
                xhtml(body).into_bytes()
            }
        })
        .collect();
    let opf = match input.opf {
        Some(raw) => raw.to_owned(),
        None => {
            let manifest: Vec<(&str, &str, &str)> = ids
                .iter()
                .zip(&hrefs)
                .map(|(id, href)| (id.as_str(), href.as_str(), "application/xhtml+xml"))
                .collect();
            let spine: Vec<(&str, bool)> = ids.iter().map(|id| (id.as_str(), true)).collect();
            epub_opf(input.title, &manifest, &spine)
        }
    };
    let mut entries: Vec<(&str, &[u8])> = vec![("OEBPS/content.opf", opf.as_bytes())];
    entries.extend(
        paths
            .iter()
            .map(String::as_str)
            .zip(docs.iter().map(Vec::as_slice)),
    );
    extract_and_check(&epub(&entries), DocumentHint::file_name("fuzz.epub"));
});
