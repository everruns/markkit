//! Legacy PowerPoint (.ppt) → Markdown integration and security tests.
//!
//! Fixtures are built in code: a CFB container with a `PowerPoint Document`
//! record stream and a `Current User` stream, per [MS-PPT].

#![cfg(feature = "ppt")]

use std::io::{Cursor, Write};

use markkit::{DocumentHint, Error, Markkit, WarningCode, format::Format};

fn rec(ver: u16, inst: u16, typ: u16, body: &[u8]) -> Vec<u8> {
    let mut v = ((inst << 4) | ver).to_le_bytes().to_vec();
    v.extend_from_slice(&typ.to_le_bytes());
    v.extend_from_slice(&(body.len() as u32).to_le_bytes());
    v.extend_from_slice(body);
    v
}

fn container(typ: u16, inst: u16, children: &[Vec<u8>]) -> Vec<u8> {
    rec(0xF, inst, typ, &children.concat())
}

fn header(kind: u32) -> Vec<u8> {
    rec(0, 0, 0x0F9F, &kind.to_le_bytes())
}

fn chars(s: &str) -> Vec<u8> {
    let b: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
    rec(0, 0, 0x0FA0, &b)
}

fn bytes_atom(s: &str) -> Vec<u8> {
    rec(0, 0, 0x0FA8, s.as_bytes())
}

fn persist_atom(persist: u32, slide_id: u32) -> Vec<u8> {
    let mut b = persist.to_le_bytes().to_vec();
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&slide_id.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    rec(0, 0, 0x03F3, &b)
}

fn slide_atom(notes_id: u32) -> Vec<u8> {
    let mut b = vec![0u8; 24];
    b[16..20].copy_from_slice(&notes_id.to_le_bytes());
    rec(2, 0, 0x03EF, &b)
}

fn show_info(hidden: bool) -> Vec<u8> {
    let mut b = vec![0u8; 16];
    if hidden {
        b[10] = 0b100;
    }
    rec(0, 0, 0x03F9, &b)
}

/// A text box shape inside a drawing: PPDrawing → Dg → SpContainer → ClientTextbox.
fn drawing(kind: u32, text: &str) -> Vec<u8> {
    let tb = container(0xF00D, 0, &[header(kind), chars(text)]);
    let sp = container(0xF004, 0, &[tb]);
    let dg = container(0xF002, 0, &[sp]);
    container(0x040C, 0, &[dg])
}

struct Deck {
    /// Records in persist-id order starting at 1; the first is the document.
    persists: Vec<Vec<u8>>,
    current_user: bool,
    token: u32,
}

impl Deck {
    fn build(&self) -> Vec<u8> {
        let mut stream = Vec::new();
        let mut offsets = Vec::new();
        for r in &self.persists {
            offsets.push(stream.len() as u32);
            stream.extend_from_slice(r);
        }
        let dir_off = stream.len() as u32;
        let mut dir = (1u32 | ((offsets.len() as u32) << 20))
            .to_le_bytes()
            .to_vec();
        for o in &offsets {
            dir.extend_from_slice(&o.to_le_bytes());
        }
        stream.extend(rec(0, 0, 0x1772, &dir));
        let edit_off = stream.len() as u32;
        let mut ue = vec![0u8; 28];
        ue[12..16].copy_from_slice(&dir_off.to_le_bytes());
        ue[16..20].copy_from_slice(&1u32.to_le_bytes());
        stream.extend(rec(0, 0, 0x0FF5, &ue));

        let mut comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        comp.create_stream("/PowerPoint Document")
            .unwrap()
            .write_all(&stream)
            .unwrap();
        if self.current_user {
            let mut cu = 20u32.to_le_bytes().to_vec();
            cu.extend_from_slice(&self.token.to_le_bytes());
            cu.extend_from_slice(&edit_off.to_le_bytes());
            cu.extend_from_slice(&[0u8; 8]);
            comp.create_stream("/Current User")
                .unwrap()
                .write_all(&rec(0, 0, 0x0FF6, &cu))
                .unwrap();
        }
        comp.flush().unwrap();
        comp.into_inner().into_inner()
    }
}

/// Two slides (second hidden) with notes on the first.
fn sample(current_user: bool) -> Vec<u8> {
    let slides = container(
        0x0FF0,
        0,
        &[
            persist_atom(2, 256),
            header(0),
            chars("Quarterly plan"),
            header(1),
            bytes_atom("Grow revenue\rHire \u{b}two"),
            persist_atom(4, 258),
            header(0),
            chars("Secret slide"),
        ],
    );
    let notes = container(0x0FF0, 2, &[persist_atom(3, 257)]);
    let doc = container(0x03E8, 0, &[slides, notes]);
    let slide1 = container(0x03EE, 0, &[slide_atom(257), drawing(4, "Free text 平")]);
    let notes1 = container(0x03F0, 0, &[drawing(2, "Say hello\rThen \u{1b}[31mstop")]);
    let slide2 = container(0x03EE, 0, &[slide_atom(0), show_info(true)]);
    Deck {
        persists: vec![doc, slide1, notes1, slide2],
        current_user,
        token: 0xE391_C05F,
    }
    .build()
}

fn extract_with(m: &Markkit, bytes: &[u8]) -> markkit::Result<markkit::Extraction> {
    m.extract_document_sync(bytes, DocumentHint::default())
}

#[test]
fn slides_titles_bullets_text_boxes_and_notes() {
    let notes = Markkit::builder().include_slide_notes(true).build();
    let e = extract_with(&notes, &sample(true)).unwrap();
    assert_eq!(e.format, Format::Ppt);
    assert_eq!(
        e.markdown,
        "## Slide 1: Quarterly plan\n\n- Grow revenue\n- Hire  \n  two\n\nFree text 平\n\n### Notes\n\nSay hello\n\nThen \\[31mstop\n"
    );
    // Speaker notes are presenter-only: off by default.
    assert_eq!(
        extract_with(&Markkit::builder().build(), &sample(true))
            .unwrap()
            .markdown,
        "## Slide 1: Quarterly plan\n\n- Grow revenue\n- Hire  \n  two\n\nFree text 平\n"
    );
    assert_eq!(e.stats.pages, Some(1));
    assert_eq!(e.title.as_deref(), Some("Quarterly plan"));
    assert!(
        e.warnings
            .iter()
            .any(|w| w.code == WarningCode::HiddenSlideSkipped),
        "{:?}",
        e.warnings
    );
}

#[test]
fn hidden_slides_opt_in() {
    let m = Markkit::builder().include_hidden_content(true).build();
    let e = extract_with(&m, &sample(true)).unwrap();
    assert!(
        e.markdown.contains("## Slide 2: Secret slide"),
        "{}",
        e.markdown
    );
    assert_eq!(e.stats.pages, Some(2));
}

#[test]
fn detected_by_name_content_type_and_bytes() {
    let bytes = sample(true);
    for hint in [
        DocumentHint::default(),
        DocumentHint::file_name("deck.ppt"),
        DocumentHint::content_type("application/vnd.ms-powerpoint"),
    ] {
        let e = Markkit::builder()
            .build()
            .extract_document_sync(&bytes, hint)
            .unwrap();
        assert_eq!(e.format, Format::Ppt);
    }
}

#[test]
fn missing_current_user_falls_back_to_slide_list_text() {
    let e = extract_with(&Markkit::builder().build(), &sample(false)).unwrap();
    assert!(
        e.markdown
            .starts_with("## Slide 1: Quarterly plan\n\n- Grow revenue\n"),
        "{}",
        e.markdown
    );
    // Without the persist directory, slide containers (and notes) are unreachable.
    assert!(!e.markdown.contains("Say hello"));
}

#[test]
fn encrypted_presentations_are_rejected() {
    let mut d = Deck {
        persists: vec![container(0x03E8, 0, &[])],
        current_user: true,
        token: 0xF3D1_C4DF,
    };
    let err = extract_with(&Markkit::builder().build(), &d.build()).unwrap_err();
    assert!(
        matches!(err, Error::PptExtract(ref m) if m.contains("encrypted")),
        "{err:?}"
    );
    d.token = 0xE391_C05F;
    let e = extract_with(&Markkit::builder().build(), &d.build()).unwrap();
    assert_eq!(e.markdown, "");
}

#[test]
fn hostile_ppt_is_bounded() {
    let m = Markkit::builder().build();

    // Not a CFB at all.
    let err = m
        .extract_document_sync(b"junk", DocumentHint::file_name("x.ppt"))
        .unwrap_err();
    assert!(matches!(err, Error::PptExtract(_)), "{err:?}");

    // Deeply nested containers inside a slide.
    let mut nest = container(0xF00D, 0, &[header(4), chars("deep")]);
    for _ in 0..500 {
        nest = container(0xF004, 0, &[nest]);
    }
    let slides = container(0x0FF0, 0, &[persist_atom(2, 256)]);
    let deck = Deck {
        persists: vec![
            container(0x03E8, 0, &[slides]),
            container(0x03EE, 0, &[nest]),
        ],
        current_user: true,
        token: 0xE391_C05F,
    };
    let err = extract_with(&m, &deck.build()).unwrap_err();
    assert!(matches!(err, Error::ResourceLimit(_)), "{err:?}");

    // Record lengths past the stream end, offsets pointing anywhere.
    let mut lying = container(0x0FF0, 0, &[persist_atom(0xFFFF_FFFF, 1)]);
    lying[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    let deck = Deck {
        persists: vec![container(0x03E8, 0, &[lying])],
        current_user: true,
        token: 0xE391_C05F,
    };
    let e = extract_with(&m, &deck.build()).unwrap();
    assert_eq!(e.markdown, "");

    // Many slides with text: node budget applies.
    let mut list = Vec::new();
    for i in 0..2000u32 {
        list.push(persist_atom(1000 + i, 256 + i));
        list.push(header(1));
        list.push(bytes_atom("a\rb\rc\rd"));
    }
    let deck = Deck {
        persists: vec![container(0x03E8, 0, &[container(0x0FF0, 0, &list)])],
        current_user: true,
        token: 0xE391_C05F,
    };
    let small = Markkit::builder().max_nodes(500).build();
    let err = extract_with(&small, &deck.build()).unwrap_err();
    assert!(matches!(err, Error::ResourceLimit(_)), "{err:?}");
}
