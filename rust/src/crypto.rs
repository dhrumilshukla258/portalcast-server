//! auth/crypto.ts: secrets stored encrypted (saved secret settings, users' Jellyfin and
//! OpenSubtitles credentials). AES-256-GCM, the key the SHA-256 of the server secret, stored as
//! base64 of iv (12 bytes) + tag (16) + ciphertext. Rust reads what Node wrote and Node reads
//! what Rust writes (rust/tests/cases/crypto.json is written by Node).

use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Buffer.toString("base64"): standard alphabet, padded.
pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(B64[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Standard base64 with optional padding; None for anything else.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut n, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        n = (n << 6) | B64.iter().position(|b| *b == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

fn key(secret_key: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, secret_key).expect("a 32-byte AES-256 key"))
}

/// encryptSecret.
pub fn encrypt(secret_key: &[u8; 32], plaintext: &str) -> String {
    let mut iv = [0u8; 12];
    getrandom::fill(&mut iv).expect("the system's random source");
    let mut data = plaintext.as_bytes().to_vec();
    let tag = key(secret_key)
        .seal_in_place_separate_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data)
        .expect("AES-GCM sealing");
    let mut out = Vec::with_capacity(28 + data.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(tag.as_ref());
    out.extend_from_slice(&data);
    base64(&out)
}

/// decryptSecret; None when it does not open (another secret, damaged).
pub fn decrypt(secret_key: &[u8; 32], encoded: &str) -> Option<String> {
    let raw = base64_decode(encoded)?;
    if raw.len() < 28 {
        return None;
    }
    let iv: [u8; 12] = raw[..12].try_into().ok()?;
    let mut sealed = raw[28..].to_vec();
    sealed.extend_from_slice(&raw[12..28]);
    let plain = key(secret_key)
        .open_in_place(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut sealed)
        .ok()?;
    String::from_utf8(plain.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_buffer() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"\xff\xfe\x00", "//4A"),
        ] {
            assert_eq!(base64(bytes), text);
            assert_eq!(base64_decode(text).unwrap(), bytes);
        }
        assert_eq!(base64_decode("Zg-_"), None);
    }

    /// Values Node encrypted (gen-crypto.ts) open here; ours open again.
    #[test]
    fn node_and_rust_read_each_others_secrets() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("crypto.json")).unwrap())
                .unwrap();
        let secret = crate::secret::Secret::from_value(data["secret"].as_str().unwrap());
        let k = secret.encryption_key();
        for case in data["cases"].as_array().unwrap() {
            let plain = case["plaintext"].as_str().unwrap();
            assert_eq!(
                decrypt(&k, case["encrypted"].as_str().unwrap()).as_deref(),
                Some(plain)
            );
            assert_eq!(decrypt(&k, &encrypt(&k, plain)).as_deref(), Some(plain));
        }
        let other = crate::secret::Secret::from_value("another secret").encryption_key();
        assert_eq!(
            decrypt(&other, data["cases"][0]["encrypted"].as_str().unwrap()),
            None
        );
    }
}
