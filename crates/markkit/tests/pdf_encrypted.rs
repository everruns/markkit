//! Encrypted PDFs (Standard security handler R2–R6). Fixtures come from an
//! independent encryptor (pypdf, `scripts/gen_encrypted_pdf_fixtures.py`).

#![cfg(feature = "pdf")]

use markkit::{DocumentHint, Error, Markkit};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/pdf-encrypted");
const ALGORITHMS: [&str; 5] = ["rc4-40", "rc4-128", "aes-128", "aes-256-r5", "aes-256"];

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{FIXTURES}/{name}.pdf")).unwrap()
}

fn run(m: &Markkit, bytes: &[u8]) -> markkit::Result<markkit::Extraction> {
    m.extract_document_sync(bytes, DocumentHint::content_type("application/pdf"))
}

#[test]
fn empty_user_password_opens_without_configuration() {
    for alg in ALGORITHMS {
        let e = run(&Markkit::builder().build(), &fixture(alg))
            .unwrap_or_else(|err| panic!("{alg}: {err}"));
        assert_eq!(e.markdown.trim(), "Encrypted hello", "{alg}");
        // Info strings are decrypted too.
        assert_eq!(e.title.as_deref(), Some("Encrypted title"), "{alg}");
    }
}

#[test]
fn user_and_owner_passwords_open_protected_files() {
    for alg in ALGORITHMS {
        for (role, password) in [("user", "secret"), ("owner", "owner")] {
            let m = Markkit::builder().pdf_password(password).build();
            let e = run(&m, &fixture(&format!("{alg}-user")))
                .unwrap_or_else(|err| panic!("{alg}/{role}: {err}"));
            assert_eq!(e.markdown.trim(), "Encrypted hello", "{alg}/{role}");
        }
    }
}

#[test]
fn missing_or_wrong_password_is_a_password_error() {
    for alg in ALGORITHMS {
        let bytes = fixture(&format!("{alg}-user"));
        for m in [
            Markkit::builder().build(),
            Markkit::builder().pdf_password("wrong").build(),
        ] {
            let err = run(&m, &bytes).unwrap_err();
            assert!(matches!(err, Error::PdfPassword(_)), "{alg}: {err:?}");
            assert!(!err.to_string().contains("wrong"), "password leaked: {err}");
        }
    }
}

#[test]
fn password_is_redacted_from_debug_output() {
    let b = Markkit::builder().pdf_password("hunter2");
    assert!(!format!("{b:?}").contains("hunter2"));
}

#[test]
fn bomb_in_encrypted_object_stream_is_measured_after_decryption() {
    // The ciphertext looks random; only the decrypted bytes inflate to 2 MiB.
    for name in ["rc4-128-bomb", "aes-256-bomb"] {
        let m = Markkit::builder().max_pdf_stream_size(1024 * 1024).build();
        let err = run(&m, &fixture(name)).unwrap_err();
        assert!(
            err.limit_kind() == Some(markkit::LimitKind::MaxPdfStreamSize),
            "{name}: {err:?}"
        );
        // Within the cap the same file extracts normally.
        let e = run(&Markkit::builder().build(), &fixture(name)).unwrap();
        assert_eq!(e.markdown.trim(), "Encrypted hello", "{name}");
    }
}

#[test]
fn unsupported_security_handler_is_explicit() {
    let mut bytes = fixture("rc4-128");
    let at = bytes.windows(9).position(|w| w == b"/Standard").unwrap();
    bytes.splice(at..at + 9, b"/PubSec  ".iter().copied());
    let err = run(&Markkit::builder().build(), &bytes).unwrap_err();
    assert!(matches!(err, Error::UnsupportedFormat(_)), "{err:?}");
}

#[test]
fn corrupted_encrypted_files_never_panic() {
    for alg in ALGORITHMS {
        let bytes = fixture(alg);
        for cut in (0..bytes.len()).step_by(97) {
            let _ = run(&Markkit::builder().build(), &bytes[..cut]);
        }
        for i in (0..bytes.len()).step_by(41) {
            let mut b = bytes.clone();
            b[i] ^= 0x5A;
            let _ = run(&Markkit::builder().build(), &b);
        }
    }
}
