//! Legacy Word (.doc) → Markdown integration and security tests.
//!
//! Fixtures are built in code per [MS-DOC]: a FIB, one text piece, PAPX and
//! CHPX FKP pages in `WordDocument`, and the stylesheet, piece table and BTE
//! tables in `1Table`.

#![cfg(feature = "doc")]

use std::io::{Cursor, Write};

use markkit::{DocumentHint, Error, Markkit, WarningCode, format::Format};

const BOLD: &[u8] = &[0x35, 0x08, 1];
const HIDDEN: &[u8] = &[0x3C, 0x08, 1];
const IN_TABLE: &[u8] = &[0x16, 0x24, 1];
const ROW_END: &[u8] = &[0x16, 0x24, 1, 0x17, 0x24, 1];
const TEXT_BASE: usize = 1024;

/// A paragraph (or cell): style, PAPX sprms and runs `(text, CHPX sprms)`;
/// the last run ends with the mark (`\r` or `\x07`).
struct P {
    istd: u16,
    pap: Vec<u8>,
    runs: Vec<(String, Vec<u8>)>,
}

fn p(istd: u16, pap: &[u8], runs: &[(&str, &[u8])]) -> P {
    P {
        istd,
        pap: pap.to_vec(),
        runs: runs
            .iter()
            .map(|(t, c)| (t.to_string(), c.to_vec()))
            .collect(),
    }
}

fn plain(text: &str) -> P {
    p(0, &[], &[(text, &[])])
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn std_entry(sti: u16, name: &str) -> Vec<u8> {
    let mut std = vec![0u8; 10];
    std[0..2].copy_from_slice(&sti.to_le_bytes());
    std.extend((name.encode_utf16().count() as u16).to_le_bytes());
    std.extend(utf16(name));
    std.extend([0, 0]);
    let mut v = (std.len() as u16).to_le_bytes().to_vec();
    v.extend(std);
    v
}

/// FKP pages: PAPX when `papx`, else CHPX. Runs are `(fc_start, fc_end, istd, grpprl)`.
fn fkps(runs: &[(u32, u32, u16, Vec<u8>)], papx: bool) -> Vec<Vec<u8>> {
    runs.chunks(8)
        .map(|chunk| {
            let mut page = vec![0u8; 512];
            let crun = chunk.len();
            for (i, r) in chunk.iter().enumerate() {
                page[4 * i..4 * i + 4].copy_from_slice(&r.0.to_le_bytes());
            }
            let last = chunk.last().unwrap().1;
            page[4 * crun..4 * crun + 4].copy_from_slice(&last.to_le_bytes());
            let mut top = 510usize;
            for (i, r) in chunk.iter().enumerate() {
                if papx {
                    let mut data = r.2.to_le_bytes().to_vec();
                    data.extend(&r.3);
                    if data.len() % 2 == 1 {
                        data.push(0);
                    }
                    top = (top - 2 - data.len()) & !1;
                    page[top] = 0;
                    page[top + 1] = (data.len() / 2) as u8;
                    page[top + 2..top + 2 + data.len()].copy_from_slice(&data);
                    page[4 * (crun + 1) + 13 * i] = (top / 2) as u8;
                } else if !r.3.is_empty() {
                    top = (top - 1 - r.3.len()) & !1;
                    page[top] = r.3.len() as u8;
                    page[top + 1..top + 1 + r.3.len()].copy_from_slice(&r.3);
                    page[4 * (crun + 1) + i] = (top / 2) as u8;
                }
            }
            page[511] = crun as u8;
            page
        })
        .collect()
}

struct Doc {
    paras: Vec<P>,
    compressed: bool,
    flags: u16,
    nfib: u16,
}

impl Doc {
    fn new(paras: Vec<P>) -> Self {
        Doc {
            paras,
            compressed: false,
            flags: 0x0200,
            nfib: 0x00C1,
        }
    }

    fn build(&self) -> Vec<u8> {
        let width = if self.compressed { 1 } else { 2 };
        let mut text = Vec::new();
        let (mut paps, mut chps) = (Vec::new(), Vec::new());
        let mut cp = 0usize;
        for para in &self.paras {
            let start = TEXT_BASE + cp * width;
            for (t, chpx) in &para.runs {
                let s = TEXT_BASE + cp * width;
                if self.compressed {
                    text.extend(t.chars().map(|c| c as u32 as u8));
                } else {
                    text.extend(utf16(t));
                }
                cp += if self.compressed {
                    t.chars().count()
                } else {
                    t.encode_utf16().count()
                };
                chps.push((s as u32, (TEXT_BASE + cp * width) as u32, 0, chpx.clone()));
            }
            paps.push((
                start as u32,
                (TEXT_BASE + cp * width) as u32,
                para.istd,
                para.pap.clone(),
            ));
        }

        let mut word = vec![0u8; TEXT_BASE];
        word[0..2].copy_from_slice(&0xA5ECu16.to_le_bytes());
        word[2..4].copy_from_slice(&self.nfib.to_le_bytes());
        word[10..12].copy_from_slice(&self.flags.to_le_bytes());
        word[32..34].copy_from_slice(&14u16.to_le_bytes());
        word[62..64].copy_from_slice(&22u16.to_le_bytes());
        word[76..80].copy_from_slice(&(cp as u32).to_le_bytes());
        word[152..154].copy_from_slice(&93u16.to_le_bytes());
        word.extend(&text);
        while !word.len().is_multiple_of(512) {
            word.push(0);
        }
        let mut plc = |pages: Vec<Vec<u8>>, runs: &[(u32, u32, u16, Vec<u8>)]| {
            let mut fcs = Vec::new();
            let mut pns = Vec::new();
            for (k, page) in pages.into_iter().enumerate() {
                fcs.push(runs[k * 8].0);
                pns.push((word.len() / 512) as u32);
                word.extend(page);
            }
            fcs.push(runs.last().map_or(0, |r| r.1));
            let mut v: Vec<u8> = fcs.iter().flat_map(|f| f.to_le_bytes()).collect();
            v.extend(pns.iter().flat_map(|p| p.to_le_bytes()));
            v
        };
        let papx_plc = plc(fkps(&paps, true), &paps);
        let chpx_plc = plc(fkps(&chps, false), &chps);

        // Table stream: STSH, piece table, BTEs.
        let mut tbl = Vec::new();
        let mut entries = vec![(0usize, 0usize); 93];
        let mut stsh = 6u16.to_le_bytes().to_vec();
        stsh.extend(3u16.to_le_bytes());
        stsh.extend(10u16.to_le_bytes());
        stsh.extend([0, 0]);
        stsh.extend(std_entry(0, "Normal"));
        stsh.extend(std_entry(1, "heading 1"));
        stsh.extend(std_entry(0x0FFE, "Title"));
        entries[1] = (tbl.len(), stsh.len());
        tbl.extend(&stsh);
        let fc_raw = if self.compressed {
            ((TEXT_BASE * 2) as u32) | 0x4000_0000
        } else {
            TEXT_BASE as u32
        };
        let mut pcd = 0u32.to_le_bytes().to_vec();
        pcd.extend((cp as u32).to_le_bytes());
        pcd.extend([0, 0]);
        pcd.extend(fc_raw.to_le_bytes());
        pcd.extend([0, 0]);
        let mut clx = vec![0x02];
        clx.extend((pcd.len() as u32).to_le_bytes());
        clx.extend(&pcd);
        entries[33] = (tbl.len(), clx.len());
        tbl.extend(&clx);
        entries[12] = (tbl.len(), chpx_plc.len());
        tbl.extend(&chpx_plc);
        entries[13] = (tbl.len(), papx_plc.len());
        tbl.extend(&papx_plc);
        for (i, (fc, lcb)) in entries.iter().enumerate() {
            let at = 154 + 8 * i;
            word[at..at + 4].copy_from_slice(&(*fc as u32).to_le_bytes());
            word[at + 4..at + 8].copy_from_slice(&(*lcb as u32).to_le_bytes());
        }

        let mut comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        comp.create_stream("/WordDocument")
            .unwrap()
            .write_all(&word)
            .unwrap();
        comp.create_stream("/1Table")
            .unwrap()
            .write_all(&tbl)
            .unwrap();
        comp.flush().unwrap();
        comp.into_inner().into_inner()
    }
}

fn sample() -> Vec<P> {
    vec![
        p(1, &[], &[("Annual report\r", &[])]),
        p(
            0,
            &[],
            &[
                ("Plain ", &[]),
                ("bold", BOLD),
                (
                    " and \u{13} HYPERLINK \"https://example.com\" \u{14}link\u{15} 平",
                    &[],
                ),
                ("secret", HIDDEN),
                ("\r", &[]),
            ],
        ),
        p(0, &[0x0B, 0x46, 1, 0], &[("One\r", &[])]),
        p(0, &[0x0B, 0x46, 1, 0, 0x0A, 0x26, 1], &[("Nested\r", &[])]),
        p(0, IN_TABLE, &[("A\u{7}", &[])]),
        p(0, IN_TABLE, &[("B\u{7}", &[])]),
        p(0, ROW_END, &[("\u{7}", &[])]),
        p(0, IN_TABLE, &[("C\u{7}", &[])]),
        p(0, IN_TABLE, &[("D\u{7}", &[])]),
        p(0, ROW_END, &[("\u{7}", &[])]),
        p(2, &[], &[("Closing\u{b}line\r", &[])]),
        p(0, &[0x40, 0x26, 1], &[("Outlined\r", &[])]),
        plain("Tab\there \u{1b}[31m end\r"),
    ]
}

fn extract_with(m: &Markkit, bytes: &[u8]) -> markkit::Result<markkit::Extraction> {
    m.extract_document_sync(bytes, DocumentHint::default())
}

#[test]
fn paragraphs_headings_lists_tables_links_and_emphasis() {
    let e = extract_with(&Markkit::builder().build(), &Doc::new(sample()).build()).unwrap();
    assert_eq!(e.format, Format::Doc);
    assert_eq!(
        e.markdown,
        "# Annual report\n\nPlain **bold** and [link](https://example.com) 平\n\n- One\n  - Nested\n\n| A | B |\n| --- | --- |\n| C | D |\n\n# Closing line\n\n## Outlined\n\nTab here \\[31m end\n"
    );
    assert_eq!(e.stats.tables, Some(1));
    assert!(
        e.warnings
            .iter()
            .any(|w| w.code == WarningCode::HiddenContentSkipped),
        "{:?}",
        e.warnings
    );
}

#[test]
fn hidden_text_opt_in() {
    let m = Markkit::builder().include_hidden_content(true).build();
    let e = extract_with(&m, &Doc::new(sample()).build()).unwrap();
    assert!(e.markdown.contains("平secret"), "{}", e.markdown);
}

#[test]
fn compressed_pieces_are_windows_1252() {
    let mut d = Doc::new(vec![plain("Caf\u{e9} \u{93}quoted\u{94}\r")]);
    d.compressed = true;
    let e = extract_with(&Markkit::builder().build(), &d.build()).unwrap();
    assert_eq!(e.markdown, "Café “quoted”\n");
}

/// A `WordDocument` with only a `FibBase` (no CLX entry) and text at fcMin..fcMac.
fn fib_base_only(lid: u16, flags: u16, text: &[u8], table: bool) -> Vec<u8> {
    let mut word = vec![0u8; TEXT_BASE];
    word[0..2].copy_from_slice(&0xA5ECu16.to_le_bytes());
    word[2..4].copy_from_slice(&0x00C1u16.to_le_bytes());
    word[6..8].copy_from_slice(&lid.to_le_bytes());
    word[10..12].copy_from_slice(&flags.to_le_bytes());
    word[24..28].copy_from_slice(&(TEXT_BASE as u32).to_le_bytes());
    word[28..32].copy_from_slice(&((TEXT_BASE + text.len()) as u32).to_le_bytes());
    word.extend(text);
    word.resize(word.len().max(4096), 0);
    let mut comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    comp.create_stream("/WordDocument")
        .unwrap()
        .write_all(&word)
        .unwrap();
    if table {
        comp.create_stream("/0Table").unwrap();
    }
    comp.flush().unwrap();
    comp.into_inner().into_inner()
}

#[test]
fn fib_base_only_files_read_fc_range_in_lid_code_page() {
    let m = Markkit::builder().build();
    // Russian (lid 0x0419): Windows-1251, no table stream.
    let ru = b"\xcf\xf0\xe8\xe2\xe5\xf2, \xec\xe8\xf0!\r\xc2\xf2\xee\xf0\xee\xe9.\r";
    let e = extract_with(&m, &fib_base_only(0x0419, 0, ru, false)).unwrap();
    assert_eq!(e.markdown, "Привет, мир\\!\n\nВторой.\n");
    // No lid, fFarEast: Shift_JIS.
    let ja = b"\x82\xb1\x82\xf1\x82\xc9\x82\xbf\x82\xcd\r";
    let e = extract_with(&m, &fib_base_only(0, 0x4000, ja, false)).unwrap();
    assert_eq!(e.markdown, "こんにちは\n");
    // English with an (empty) table stream: Windows-1252.
    let e = extract_with(&m, &fib_base_only(0x0409, 0, b"Caf\xe9\rEnd\r", true)).unwrap();
    assert_eq!(e.markdown, "Café\n\nEnd\n");
}

#[test]
fn fib_base_only_bad_range_is_rejected() {
    let m = Markkit::builder().build();
    let mut bytes = fib_base_only(0x0409, 0, b"x\r", false);
    // fcMac before fcMin / past the stream end: rejected, no panic.
    for (min, mac) in [(2000u32, 1000u32), (1024, 1_000_000)] {
        let word_at = bytes
            .windows(4)
            .position(|w| w == (TEXT_BASE as u32).to_le_bytes())
            .unwrap()
            - 24;
        bytes[word_at + 24..word_at + 28].copy_from_slice(&min.to_le_bytes());
        bytes[word_at + 28..word_at + 32].copy_from_slice(&mac.to_le_bytes());
        let err = extract_with(&m, &bytes).unwrap_err();
        assert!(
            matches!(err, Error::DocExtract(ref s) if s.contains("text range")),
            "{err:?}"
        );
        bytes = fib_base_only(0x0409, 0, b"x\r", false);
    }
}

#[test]
fn detected_by_name_content_type_and_bytes() {
    let bytes = Doc::new(sample()).build();
    for hint in [
        DocumentHint::default(),
        DocumentHint::file_name("letter.doc"),
        DocumentHint::content_type("application/msword"),
    ] {
        let e = Markkit::builder()
            .build()
            .extract_document_sync(&bytes, hint)
            .unwrap();
        assert_eq!(e.format, Format::Doc);
    }
}

#[test]
fn encrypted_and_old_versions_are_rejected() {
    let m = Markkit::builder().build();
    let mut d = Doc::new(vec![plain("x\r")]);
    d.flags |= 0x0100;
    let err = extract_with(&m, &d.build()).unwrap_err();
    assert!(
        matches!(err, Error::DocExtract(ref s) if s.contains("encrypted")),
        "{err:?}"
    );
    let mut d = Doc::new(vec![plain("x\r")]);
    d.nfib = 0x0065;
    let err = extract_with(&m, &d.build()).unwrap_err();
    assert!(
        matches!(err, Error::DocExtract(ref s) if s.contains("Word 6")),
        "{err:?}"
    );
}

#[test]
fn hostile_doc_is_bounded() {
    let m = Markkit::builder().build();

    // Not a CFB.
    let err = m
        .extract_document_sync(b"junk", DocumentHint::file_name("x.doc"))
        .unwrap_err();
    assert!(matches!(err, Error::DocExtract(_)), "{err:?}");

    // Missing table stream (FIB says 0Table).
    let mut d = Doc::new(vec![plain("x\r")]);
    d.flags = 0;
    let err = extract_with(&m, &d.build()).unwrap_err();
    assert!(matches!(err, Error::DocExtract(_)), "{err:?}");

    // Field bomb: deep nesting and never-closed fields stay bounded.
    let bomb = "\u{13}".repeat(5000) + "visible" + &"\u{15}".repeat(10) + "\r";
    let e = extract_with(&m, &Doc::new(vec![plain(&bomb)]).build()).unwrap();
    assert!(!e.markdown.contains("visible"));

    // Many paragraphs: node budget applies.
    let paras: Vec<P> = (0..3000).map(|_| plain("para\r")).collect();
    let small = Markkit::builder().max_nodes(500).build();
    let err = extract_with(&small, &Doc::new(paras).build()).unwrap_err();
    assert!(matches!(err, Error::ResourceLimit(_)), "{err:?}");

    // Corrupt piece table and FKPs: truncated bytes never panic.
    let bytes = Doc::new(sample()).build();
    for cut in [600, 1500, 3000, bytes.len() - 100] {
        let _ = extract_with(&m, &bytes[..cut.min(bytes.len())]);
    }
    let mut flipped = bytes.clone();
    for i in (512..flipped.len()).step_by(97) {
        flipped[i] ^= 0xA5;
    }
    let _ = extract_with(&m, &flipped);
}
