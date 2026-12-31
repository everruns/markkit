//! Base64 (RFC 4648 §4, standard alphabet) decoding.
//!
//! Decision (2026-12-31): own code instead of the `base64` crate. Markkit only
//! decodes, in two places with different rules, and the crate (≈9k lines,
//! unsafe SIMD paths) was a dependency of every `tool` build for one call:
//! - [`decode_strict`]: the LLM tool's `content_base64`. Canonical input only,
//!   like `base64::engine::general_purpose::STANDARD`: length a multiple of 4,
//!   at most two `=` and only at the end, no whitespace, zero trailing bits.
//! - [`decode_lenient`]: MIME bodies and encoded words. Real mail wraps lines,
//!   drops padding and carries junk; whitespace is skipped, decoding stops at
//!   `=`, anything else is reported but never fatal.
//!
//! Both allocate at most `input.len() / 4 * 3 + 2` bytes, so callers bound the
//! work by bounding the input.

/// Value of one standard-alphabet character.
pub(crate) fn value(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Canonical padded base64 → bytes; `None` on any deviation.
#[cfg(feature = "tool")]
pub(crate) fn decode_strict(input: &[u8]) -> Option<Vec<u8>> {
    if !input.len().is_multiple_of(4) {
        return None;
    }
    let pad = input
        .iter()
        .rev()
        .take(2)
        .take_while(|&&b| b == b'=')
        .count();
    let body = &input[..input.len() - pad];
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in body {
        acc = (acc << 6) | u32::from(value(b)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // Leftover bits must be zero padding: "QR==" and "QQ==" both name "A" only
    // in a non-canonical encoder; the crate rejects the former, so do we.
    (acc == 0).then_some(out)
}

/// Lenient base64: whitespace skipped, decoding stops at `=`; any other
/// character, or data after the padding, sets the returned problem flag.
#[cfg(feature = "email")]
pub(crate) fn decode_lenient(data: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut problem = false;
    let mut padded = false;
    for &b in data {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            padded = true;
            continue;
        }
        match value(b) {
            Some(v) if !padded => {
                acc = (acc << 6) | u32::from(v);
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    out.push((acc >> bits) as u8);
                    acc &= (1 << bits) - 1;
                }
            }
            _ => problem = true,
        }
    }
    (out, problem)
}

/// Test-only encoder (padded, standard alphabet).
#[cfg(test)]
pub(crate) fn encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RFC4648: [(&str, &str); 7] = [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ];

    #[test]
    fn encode_matches_rfc4648_vectors() {
        for (plain, enc) in RFC4648 {
            assert_eq!(encode(plain.as_bytes()), enc);
        }
    }

    #[cfg(feature = "tool")]
    #[test]
    fn strict_decodes_rfc4648_vectors() {
        for (plain, enc) in RFC4648 {
            assert_eq!(decode_strict(enc.as_bytes()).unwrap(), plain.as_bytes());
        }
    }

    #[cfg(feature = "tool")]
    #[test]
    fn strict_round_trips_every_byte_and_length() {
        let data: Vec<u8> = (0..=255).collect();
        for len in 0..data.len() {
            let enc = encode(&data[..len]);
            assert_eq!(decode_strict(enc.as_bytes()).unwrap(), &data[..len]);
        }
    }

    #[cfg(feature = "tool")]
    #[test]
    fn strict_rejects_non_canonical_input() {
        for bad in [
            "Zg",       // missing padding
            "Zg=",      // short padding
            "Zg===",    // length not a multiple of 4
            "Z===",     // three pad chars
            "=Zg=",     // padding not at the end
            "Zg==Zg==", // data after padding
            "Zh==",     // non-zero trailing bits
            "Zm8 ",     // whitespace
            "Zm9v\n",   // newline
            "Zm9-",     // URL-safe alphabet
            "not base64!!",
        ] {
            assert_eq!(decode_strict(bad.as_bytes()), None, "{bad:?}");
        }
    }

    #[cfg(feature = "email")]
    #[test]
    fn lenient_skips_whitespace_and_reports_junk() {
        assert_eq!(decode_lenient(b"SGVs\r\nbG8="), (b"Hello".to_vec(), false));
        assert_eq!(decode_lenient(b"SGVsbG8"), (b"Hello".to_vec(), false));
        assert!(decode_lenient(b"SGVsbG8=%%%").1);
        assert!(decode_lenient(b"SGVs=bG8=").1);
    }
}
