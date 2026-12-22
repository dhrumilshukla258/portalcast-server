//! Passwords as src/auth/password.ts checks them: PBKDF2-HMAC-SHA512, 64 bytes, the salt's
//! text as salt. A stored hash is `iterations$hex`, or bare hex from before iterations were
//! stored (1000). And jwt.ts secureCompare for the admin password.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha512;

const LEGACY_ITERATIONS: u32 = 1000;
/// password.ts PBKDF2_ITERATIONS, for new passwords.
pub const ITERATIONS: u32 = 210_000;

/// PBKDF2-HMAC-SHA512 with one 64-byte block (Node's pbkdf2Sync(password, salt, n, 64, "sha512")).
pub fn pbkdf2_sha512(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 64] {
    let prf = Hmac::<Sha512>::new_from_slice(password).expect("HMAC takes any key length");
    let mut first = prf.clone();
    first.update(salt);
    first.update(&1u32.to_be_bytes());
    let mut u: [u8; 64] = first.finalize().into_bytes().into();
    let mut out = u;
    for _ in 1..iterations {
        let mut next = prf.clone();
        next.update(&u);
        u = next.finalize().into_bytes().into();
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= x;
        }
    }
    out
}

/// JavaScript's parseInt(text, 10) for the iteration count: leading digits after optional
/// whitespace and sign; None for NaN.
fn js_parse_int(text: &str) -> Option<i64> {
    let t = crate::settings::js_trim(text);
    let (negative, rest) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    // Longer than any real count: treated as too large rather than overflowing.
    let n: i64 = digits.parse().unwrap_or(i64::MAX);
    Some(if negative { -n } else { n })
}

/// Buffer.from(hex, "hex"): pairs of hex digits up to the first that is not one.
fn node_hex(text: &str) -> Vec<u8> {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let val = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    for pair in b.as_chunks::<2>().0 {
        match (val(pair[0]), val(pair[1])) {
            (Some(h), Some(l)) => out.push(h << 4 | l),
            _ => break,
        }
    }
    out
}

/// password.ts verifyPassword. A count that is not a positive whole number fails like a wrong
/// password; None for one too large to compute here (left to Node).
pub fn verify(password: &str, hash: &str, salt: &str) -> Option<bool> {
    let (iterations, stored_hex) = match hash.find('$') {
        None => (Some(i64::from(LEGACY_ITERATIONS)), hash),
        Some(i) => (js_parse_int(&hash[..i]), &hash[i + 1..]),
    };
    let Some(iterations) = iterations.filter(|n| *n > 0) else {
        return Some(false);
    };
    let iterations = u32::try_from(iterations)
        .ok()
        .filter(|n| *n <= 10_000_000)?;
    let computed = pbkdf2_sha512(password.as_bytes(), salt.as_bytes(), iterations);
    let stored = node_hex(stored_hex);
    Some(stored.len() == computed.len() && constant_eq(&stored, &computed))
}

/// The rounds every sign-in is made to cost; fewer in the unit tests, which make many.
const EVEN_ROUNDS: u32 = if cfg!(test) { 3000 } else { ITERATIONS };

/// The rounds `verify` does for this stored hash.
fn rounds(hash: &str) -> u32 {
    let count = match hash.find('$') {
        None => Some(i64::from(LEGACY_ITERATIONS)),
        Some(i) => js_parse_int(&hash[..i]),
    };
    count
        .filter(|n| *n > 0)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

/// `verify` that takes as long whatever is stored (hash and salt; None: nothing): an old hash with few
/// rounds, one that is damaged, no account at all.
pub fn verify_evenly(password: &str, stored: Option<(&str, &str)>) -> Option<bool> {
    let (is_right, done) = match stored {
        Some((hash, salt)) => (verify(password, hash, salt)?, rounds(hash)),
        None => (false, 0),
    };
    let missing = EVEN_ROUNDS.saturating_sub(done);
    if missing > 0 {
        let hash = pbkdf2_sha512(password.as_bytes(), b"the missing rounds", missing);
        // Used, so that the compiler does not leave it out.
        std::hint::black_box(hash);
    }
    Some(is_right)
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// jwt.ts secureCompare: equal text, compared without an early exit.
pub fn secure_compare(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let len = a.len().max(b.len()).max(1);
    let mut diff = 0u8;
    for i in 0..len {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0 && a.len() == b.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// RFC 6070-style vectors for PBKDF2-HMAC-SHA512 (as Node's crypto.pbkdf2Sync gives them).
    #[test]
    fn pbkdf2_matches_known_vectors() {
        assert_eq!(
            hex(&pbkdf2_sha512(b"password", b"salt", 1)),
            "867f70cf1ade02cff3752599a3a53dc4af34c7a669815ae5d513554e1c8cf252c02d470a285a0501bad999bfe943c08f050235d7d68b1da55e63f73b60a57fce"
        );
        assert_eq!(
            hex(&pbkdf2_sha512(b"password", b"salt", 2)),
            "e1d9c16aa681708a45f5c7c4e215ceb66e011a2e9f0040713f18aefdb866d53cf76cab2868a39b9f7840edce4fef5a82be67335c77a6068e04112754f27ccf4e"
        );
    }

    #[test]
    fn hashes_are_read_as_node_reads_them() {
        let salt = "0123abcd";
        let legacy = hex(&pbkdf2_sha512(b"pw", salt.as_bytes(), 1000));
        assert_eq!(verify("pw", &legacy, salt), Some(true));
        assert_eq!(verify("PW", &legacy, salt), Some(false));
        let current = format!("2000${}", hex(&pbkdf2_sha512(b"pw", salt.as_bytes(), 2000)));
        assert_eq!(verify("pw", &current, salt), Some(true));
        // parseInt reads leading digits; a count that is not positive fails.
        let lenient = format!(
            "2000x${}",
            hex(&pbkdf2_sha512(b"pw", salt.as_bytes(), 2000))
        );
        assert_eq!(verify("pw", &lenient, salt), Some(true));
        assert_eq!(verify("pw", "abc$00", salt), Some(false));
        assert_eq!(verify("pw", "0$00", salt), Some(false));
        assert_eq!(verify("pw", "-5$00", salt), Some(false));
        // Hex is read up to the first character that is not hex (then too short).
        assert_eq!(verify("pw", &format!("{legacy}zz"), salt), Some(true));
        assert_eq!(verify("pw", &format!("zz{legacy}"), salt), Some(false));
        assert_eq!(verify("pw", "99999999999$00", salt), None);
    }

    #[test]
    fn every_check_costs_the_same_rounds() {
        assert_eq!(rounds("00ff"), 1000);
        assert_eq!(rounds("210000$00ff"), 210_000);
        for damaged in ["abc$00", "0$00", "-5$00"] {
            assert_eq!(rounds(damaged), 0, "{damaged}");
        }
        assert_eq!(verify_evenly("pw", None), Some(false));
        let legacy = hex(&pbkdf2_sha512(b"pw", b"salt", 1000));
        assert_eq!(verify_evenly("pw", Some((&legacy, "salt"))), Some(true));
        assert_eq!(verify_evenly("PW", Some((&legacy, "salt"))), Some(false));
        // The fastest of a few, against the rounds alone.
        let fastest = |run: &dyn Fn()| {
            let time = |()| {
                let began = std::time::Instant::now();
                run();
                began.elapsed()
            };
            [(); 5].map(time).into_iter().min().unwrap()
        };
        let whole = fastest(&|| {
            std::hint::black_box(pbkdf2_sha512(b"pw", b"salt", EVEN_ROUNDS));
        });
        for stored in [
            None,
            Some((legacy.as_str(), "salt")),
            Some(("abc$00", "salt")),
        ] {
            let took = fastest(&|| {
                std::hint::black_box(verify_evenly("pw", stored));
            });
            assert!(took * 2 > whole, "{stored:?}: {took:?}, {whole:?}");
        }
    }

    #[test]
    fn secure_compare_is_plain_equality() {
        assert!(secure_compare("abc", "abc"));
        assert!(!secure_compare("abc", "abd"));
        assert!(!secure_compare("abc", "abc\0"));
        assert!(secure_compare("", ""));
    }
}
