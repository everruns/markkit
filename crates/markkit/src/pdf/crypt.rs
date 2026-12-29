//! PDF Standard Security Handler (R2–R6) for the decompression-bomb prescan.
//!
//! Decision: hayro-syntax decrypts while it resolves objects, then decodes
//! object streams with no output limit. The raw-byte prescan (`guard.rs`) must
//! therefore measure the *decrypted* bytes hayro will inflate. hayro keeps its
//! decryptor private, so this module re-derives the same keys from the raw
//! file with audited RustCrypto primitives (`aes`, `md-5`, `sha2`). It mirrors
//! hayro-syntax 0.10 `crypto/mod.rs` exactly (key derivation, per-object keys,
//! crypt filters, V4 short-key padding); any divergence would let a bomb
//! through, so `guard.rs` over-approximates: every candidate encryption
//! dictionary, trailer `/ID` and object header is tried and the largest
//! decode is charged. RC4 is implemented inline (no maintained crate needed).
//!
//! Only the Standard handler is supported, like hayro. Encrypt dictionaries
//! with indirect values are refused: hayro would resolve them, the scan can't.

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use hayro_syntax::object::{Dict, Name, String as PdfString};
use md5::{Digest, Md5};
use sha2::{Sha256, Sha384, Sha512};

/// Why no decryptor could be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CryptError {
    /// Neither the supplied (or empty) user password nor it as owner password fits.
    Password,
    /// Non-Standard handler, unknown V/R or crypt filter method.
    Unsupported,
    /// Missing, malformed or indirect entries.
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Cipher {
    Identity,
    Rc4,
    Aes128,
    Aes256,
}

/// File key plus the ciphers hayro would pick for streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decryptor {
    key: Vec<u8>,
    /// Default stream cipher (`/StmF`, or RC4 for V1/V2).
    pub(crate) streams: Cipher,
    /// Named crypt filters (`/CF`), for streams with a `/Crypt` filter.
    pub(crate) named: Vec<Cipher>,
}

const PASSWORD_PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

/// Keys the Standard handler reads. Present-but-unreadable (indirect) → `Invalid`.
const KEYS: [&[u8]; 13] = [
    b"Filter",
    b"V",
    b"R",
    b"Length",
    b"EncryptMetadata",
    b"O",
    b"U",
    b"P",
    b"OE",
    b"UE",
    b"CF",
    b"StmF",
    b"StrF",
];

impl Decryptor {
    /// Build from an encryption dictionary parsed without a document context
    /// (strings stay raw), the first `/ID` string and a UTF-8 password.
    pub(crate) fn new(dict: &Dict<'_>, id: &[u8], password: &[u8]) -> Result<Self, CryptError> {
        use hayro_syntax::object::Object;
        for key in KEYS {
            if dict.contains_key(key) && dict.get::<Object<'_>>(key).is_none() {
                return Err(CryptError::Invalid);
            }
        }
        let filter = dict.get::<Name<'_>>(b"Filter").ok_or(CryptError::Invalid)?;
        if filter.as_ref() != b"Standard" {
            return Err(CryptError::Unsupported);
        }
        let version = dict.get::<u8>(b"V").ok_or(CryptError::Invalid)?;
        let revision = dict.get::<u8>(b"R").ok_or(CryptError::Invalid)?;
        let encrypt_metadata = dict.get::<bool>(b"EncryptMetadata").unwrap_or(true);
        let length = |default: u16| dict.get::<u16>(b"Length").unwrap_or(default) / 8;
        let (key_length, streams, named) = match version {
            1 => (5, Cipher::Rc4, Vec::new()),
            2 => (length(40), Cipher::Rc4, Vec::new()),
            4 => {
                let (s, n) = crypt_filters(dict)?;
                (length(128), s, n)
            }
            5 => {
                let (s, n) = crypt_filters(dict)?;
                (32, s, n)
            }
            _ => return Err(CryptError::Unsupported),
        };
        let owner = dict.get::<PdfString<'_>>(b"O").ok_or(CryptError::Invalid)?;
        let user = dict.get::<PdfString<'_>>(b"U").ok_or(CryptError::Invalid)?;
        let permissions = dict.get::<i64>(b"P").ok_or(CryptError::Invalid)? as u32;
        let mut key = if revision <= 4 {
            Rev234 {
                revision,
                key_length: usize::from(key_length),
                owner: owner.as_bytes(),
                user: user.as_bytes(),
                permissions,
                id,
                encrypt_metadata,
            }
            .file_key(password)?
        } else {
            file_key_rev56(dict, revision, password, owner.as_bytes(), user.as_bytes())?
        };
        // hayro (after pdf.js issue 19484) pads short V4 keys.
        if version == 4 && key.len() < 16 {
            key.resize(16, 0);
        }
        Ok(Self {
            key,
            streams,
            named,
        })
    }

    /// Decrypt one stream's data with `cipher` for object `num gen`.
    pub(crate) fn decrypt(
        &self,
        cipher: Cipher,
        num: u32,
        generation: i32,
        data: &[u8],
    ) -> Vec<u8> {
        match cipher {
            Cipher::Identity => data.to_vec(),
            Cipher::Rc4 => rc4(&self.object_key(num, generation, false), data),
            Cipher::Aes128 => match data.split_first_chunk::<16>() {
                Some((iv, rest)) => {
                    let key = self.object_key(num, generation, true);
                    aes128_cbc_decrypt(&key, iv, rest, true)
                }
                None => Vec::new(),
            },
            Cipher::Aes256 => match data.split_first_chunk::<16>() {
                Some((iv, rest)) => aes256_cbc_decrypt(&self.key, iv, rest, true),
                None => Vec::new(),
            },
        }
    }

    fn object_key(&self, num: u32, generation: i32, aes: bool) -> Vec<u8> {
        let mut input = self.key.clone();
        input.extend(&num.to_le_bytes()[..3]);
        input.extend(&generation.to_le_bytes()[..2]);
        if aes {
            input.extend(b"sAlT");
        }
        Md5::digest(&input)[..(self.key.len() + 5).min(16)].to_vec()
    }
}

fn cipher_of(dict: &Dict<'_>) -> Option<Cipher> {
    match dict.get::<Name<'_>>(b"CFM").as_deref() {
        None | Some(b"None") => Some(Cipher::Identity),
        Some(b"V2") => Some(Cipher::Rc4),
        Some(b"AESV2") => Some(Cipher::Aes128),
        Some(b"AESV3") => Some(Cipher::Aes256),
        Some(_) => None,
    }
}

/// Default stream cipher and every named filter's cipher (`None` entries,
/// unknown methods, are skipped: hayro fails such streams).
fn crypt_filters(dict: &Dict<'_>) -> Result<(Cipher, Vec<Cipher>), CryptError> {
    let mut named: Vec<(Vec<u8>, Option<Cipher>)> = Vec::new();
    if let Some(filters) = dict.get::<Dict<'_>>(b"CF") {
        for name in filters.keys() {
            if name.as_ref() == b"Identity" {
                continue;
            }
            match filters.get::<Dict<'_>>(name.as_ref()) {
                Some(f) => {
                    if f.contains_key(b"CFM") && f.get::<Name<'_>>(b"CFM").is_none() {
                        return Err(CryptError::Invalid);
                    }
                    named.push((name.to_vec(), cipher_of(&f)));
                }
                None => return Err(CryptError::Invalid),
            }
        }
    }
    let streams = match dict.get::<Name<'_>>(b"StmF") {
        Some(name) => match named.iter().find(|(n, _)| n.as_slice() == name.as_ref()) {
            Some((_, Some(c))) => *c,
            Some((_, None)) => return Err(CryptError::Unsupported),
            None => Cipher::Identity,
        },
        None => Cipher::Identity,
    };
    Ok((streams, named.into_iter().filter_map(|(_, c)| c).collect()))
}

struct Rev234<'a> {
    revision: u8,
    key_length: usize,
    owner: &'a [u8],
    user: &'a [u8],
    permissions: u32,
    id: &'a [u8],
    encrypt_metadata: bool,
}

impl Rev234<'_> {
    fn file_key(&self, password: &[u8]) -> Result<Vec<u8>, CryptError> {
        if !(2..=4).contains(&self.revision) || !(1..=16).contains(&self.key_length) {
            return Err(CryptError::Invalid);
        }
        let password = pdf_doc_encode(password).ok_or(CryptError::Password)?;
        let user_key = |password: &[u8]| {
            let key = self.user_password_key(password);
            self.authenticates_user(&key).then_some(key)
        };
        user_key(&password)
            .or_else(|| user_key(&self.user_password_from_owner(&password)))
            .ok_or(CryptError::Password)
    }

    fn user_password_key(&self, password: &[u8]) -> Vec<u8> {
        let mut input = pad_password(password).to_vec();
        input.extend(self.owner);
        input.extend(self.permissions.to_le_bytes());
        input.extend(self.id);
        if self.revision >= 4 && !self.encrypt_metadata {
            input.extend([0xff; 4]);
        }
        let mut hash = Md5::digest(&input);
        if self.revision >= 3 {
            for _ in 0..50 {
                hash = Md5::digest(&hash[..self.key_length]);
            }
        }
        hash[..self.key_length].to_vec()
    }

    fn authenticates_user(&self, key: &[u8]) -> bool {
        if self.revision == 2 {
            return rc4_rounds(key, &PASSWORD_PADDING, self.rounds()) == self.user;
        }
        let hash = Md5::digest([&PASSWORD_PADDING[..], self.id].concat());
        self.user.get(..16) == Some(rc4_rounds(key, &hash, self.rounds()).as_slice())
    }

    fn user_password_from_owner(&self, owner_password: &[u8]) -> Vec<u8> {
        let mut hash = Md5::digest(pad_password(owner_password));
        if self.revision >= 3 {
            for _ in 0..50 {
                hash = Md5::digest(hash);
            }
        }
        let key_length = if self.revision == 2 {
            5
        } else {
            self.key_length
        };
        rc4_rounds(&hash[..key_length], self.owner, self.rounds().rev())
    }

    fn rounds(&self) -> std::ops::RangeInclusive<u8> {
        if self.revision == 2 { 0..=0 } else { 0..=19 }
    }
}

fn file_key_rev56(
    dict: &Dict<'_>,
    revision: u8,
    password: &[u8],
    owner: &[u8],
    user: &[u8],
) -> Result<Vec<u8>, CryptError> {
    let password = &password[..password.len().min(127)];
    let owner = owner.get(..48).ok_or(CryptError::Invalid)?;
    let user = user.get(..48).ok_or(CryptError::Invalid)?;
    let (salt, user_key, encrypted): (&[u8], &[u8], &[u8]) =
        if hash_rev56(password, &owner[32..40], user, revision) == owner[..32] {
            (&owner[40..], user, b"OE")
        } else if hash_rev56(password, &user[32..40], &[], revision) == user[..32] {
            (&user[40..], &[], b"UE")
        } else {
            return Err(CryptError::Password);
        };
    let intermediate = hash_rev56(password, salt, user_key, revision);
    let encrypted = dict
        .get::<PdfString<'_>>(encrypted)
        .ok_or(CryptError::Invalid)?;
    if encrypted.as_bytes().len() != 32 {
        return Err(CryptError::Invalid);
    }
    Ok(aes256_cbc_decrypt(
        &intermediate,
        &[0; 16],
        encrypted.as_bytes(),
        false,
    ))
}

/// ISO 32000-2 Algorithm 2.A (R5) / 2.B (R6).
fn hash_rev56(password: &[u8], salt: &[u8], user_key: &[u8], revision: u8) -> [u8; 32] {
    let first: [u8; 32] = Sha256::digest([password, salt, user_key].concat()).into();
    if revision == 5 {
        return first;
    }
    let mut k = first.to_vec();
    let mut round = 0u16;
    loop {
        let k1 = [password, &k, user_key].concat().repeat(64);
        let iv: [u8; 16] = k[16..32].try_into().expect("32-byte hash");
        let e = aes128_cbc_encrypt(&k[..16], &iv, &k1);
        let selector = u128::from_be_bytes(e[..16].try_into().expect("16 bytes")) % 3;
        k = match selector {
            0 => Sha256::digest(&e).to_vec(),
            1 => Sha384::digest(&e).to_vec(),
            _ => Sha512::digest(&e).to_vec(),
        };
        round += 1;
        if round >= 64 && u16::from(*e.last().expect("non-empty")) <= round - 32 {
            break;
        }
    }
    k[..32].try_into().expect("32 bytes")
}

fn pad_password(password: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let n = password.len().min(32);
    out[..n].copy_from_slice(&password[..n]);
    out[n..].copy_from_slice(&PASSWORD_PADDING[..32 - n]);
    out
}

/// UTF-8 → PDFDocEncoding (R2–R4 passwords), as hayro does.
fn pdf_doc_encode(password: &[u8]) -> Option<Vec<u8>> {
    const AT_0X18: [char; 8] = [
        '\u{02D8}', '\u{02C7}', '\u{02C6}', '\u{02D9}', '\u{02DD}', '\u{02DB}', '\u{02DA}',
        '\u{02DC}',
    ];
    const AT_0X80: [char; 31] = [
        '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}',
        '\u{2044}', '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}',
        '\u{201D}', '\u{2018}', '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}',
        '\u{0141}', '\u{0152}', '\u{0160}', '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}',
        '\u{0153}', '\u{0161}', '\u{017E}',
    ];
    std::str::from_utf8(password)
        .ok()?
        .chars()
        .map(|c| match c {
            '\t' | '\n' | '\r' | ' '..='~' | '\u{A1}'..='\u{AC}' | '\u{AE}'..='\u{FF}' => {
                Some(c as u8)
            }
            '\u{20AC}' => Some(0xA0),
            _ => AT_0X18
                .iter()
                .position(|&b| b == c)
                .map(|i| 0x18 + i as u8)
                .or_else(|| AT_0X80.iter().position(|&b| b == c).map(|i| 0x80 + i as u8)),
        })
        .collect()
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect()
}

fn rc4_rounds(key: &[u8], data: &[u8], rounds: impl Iterator<Item = u8>) -> Vec<u8> {
    let mut data = data.to_vec();
    for round in rounds {
        let key: Vec<u8> = key.iter().map(|b| b ^ round).collect();
        data = rc4(&key, &data);
    }
    data
}

fn cbc_decrypt<C: BlockCipherDecrypt<BlockSize = aes::cipher::consts::U16>>(
    cipher: &C,
    iv: &[u8; 16],
    data: &[u8],
    unpad: bool,
) -> Vec<u8> {
    // Whole blocks only; trailing bytes (EOL before `endstream`) are ignored.
    let mut out = Vec::with_capacity(data.len());
    let mut prev = *iv;
    for chunk in data.as_chunks::<16>().0 {
        let mut block = Array::from(*chunk);
        cipher.decrypt_block(&mut block);
        out.extend(block.iter().zip(prev).map(|(a, b)| a ^ b));
        prev = *chunk;
    }
    if unpad
        && let Some(&n) = out.last()
        && (1..=16).contains(&n)
        && out.len() >= usize::from(n)
    {
        out.truncate(out.len() - usize::from(n));
    }
    out
}

fn aes128_cbc_decrypt(key: &[u8], iv: &[u8; 16], data: &[u8], unpad: bool) -> Vec<u8> {
    match aes::Aes128::new_from_slice(key) {
        Ok(c) => cbc_decrypt(&c, iv, data, unpad),
        Err(_) => Vec::new(),
    }
}

fn aes256_cbc_decrypt(key: &[u8], iv: &[u8; 16], data: &[u8], unpad: bool) -> Vec<u8> {
    match aes::Aes256::new_from_slice(key) {
        Ok(c) => cbc_decrypt(&c, iv, data, unpad),
        Err(_) => Vec::new(),
    }
}

/// CBC encrypt without padding (Algorithm 2.B input is a multiple of 64 bytes).
fn aes128_cbc_encrypt(key: &[u8], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let cipher = aes::Aes128::new_from_slice(key).expect("16-byte key");
    let mut out = Vec::with_capacity(data.len());
    let mut prev = *iv;
    for chunk in data.as_chunks::<16>().0 {
        let mixed: [u8; 16] = std::array::from_fn(|i| chunk[i] ^ prev[i]);
        let mut block = Array::from(mixed);
        cipher.encrypt_block(&mut block);
        prev.copy_from_slice(&block);
        out.extend_from_slice(&block);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc4_known_vector() {
        // RFC 6229-style classic vector: key "Key", plaintext "Plaintext".
        assert_eq!(
            rc4(b"Key", b"Plaintext"),
            [0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]
        );
    }

    #[test]
    fn aes_cbc_round_trip() {
        let key = [7u8; 16];
        let iv = [9u8; 16];
        let data = [42u8; 64];
        let enc = aes128_cbc_encrypt(&key, &iv, &data);
        assert_eq!(aes128_cbc_decrypt(&key, &iv, &enc, false), data);
        // Trailing partial block is ignored, not a panic.
        let mut tail = enc.clone();
        tail.extend(b"\r\n");
        assert_eq!(aes128_cbc_decrypt(&key, &iv, &tail, false), data);
    }

    #[test]
    fn pdf_doc_encoding_rejects_unmappable() {
        assert_eq!(pdf_doc_encode("a€".as_bytes()), Some(vec![b'a', 0xA0]));
        assert_eq!(pdf_doc_encode("日".as_bytes()), None);
    }
}
