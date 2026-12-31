//! The server's secret and what it signs, as src/infra/serverSecret.ts and src/auth/jwt.ts:
//!
//! - `JWT_SECRET` when set; else `secret.key` in the data folder (32+ characters); else 48
//!   random bytes, base64url, written there (mode 600). Rust resolves it before Node starts,
//!   so a new install's key is made here and Node reads the same file. A key file that is there
//!   and cannot be read is an error: a new key would make every saved secret unreadable.
//! - Tokens are HS256 JWTs: `base64url(header).base64url(payload).base64url(hmac)`, valid when
//!   the signature text matches (compared in constant time) and `exp`, when set, is not past.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::path::Path;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64url without padding (Node's `toString("base64url")`).
pub fn b64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// Strict base64url decoding (no padding, no stray characters). Tokens this server signed
/// are always in this form, so a valid signature never meets Node's more lenient cases.
pub fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut n, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = B64.iter().position(|b| *b == c)? as u32;
        n = (n << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Environment,
    File,
    Generated,
}

#[derive(Clone)]
pub struct Secret {
    value: String,
    pub source: Source,
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secret")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl Secret {
    /// serverSecret.ts resolveSecret, with the data folder given.
    pub fn resolve(data_dir: &Path) -> Result<Secret, String> {
        if let Some(env) = std::env::var("JWT_SECRET").ok().filter(|v| !v.is_empty()) {
            return Ok(Secret {
                value: env,
                source: Source::Environment,
            });
        }
        let file = data_dir.join("secret.key");
        let said = |e: std::io::Error| format!("{}: {e}", file.display());
        match std::fs::read_to_string(&file) {
            Ok(existing) => {
                // As JavaScript: a mark that an editor puts before the text (U+FEFF) is not of the key.
                let existing = crate::settings::js_trim(&existing);
                if existing.len() >= 32 {
                    return Ok(Secret {
                        value: existing.to_string(),
                        source: Source::File,
                    });
                }
                if !existing.is_empty() {
                    // Too short to be used, but somebody's.
                    std::fs::copy(&file, data_dir.join("secret.key.short")).map_err(said)?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(said(e)),
        }
        let mut bytes = [0u8; 48];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let generated = b64url(&bytes);
        write_private(&file, &format!("{generated}\n")).map_err(said)?;
        #[cfg(unix)]
        {
            // Its name in the folder too; some file systems cannot.
            let _ = std::fs::File::open(data_dir).and_then(|folder| folder.sync_all());
        }
        Ok(Secret {
            value: generated,
            source: Source::Generated,
        })
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn from_value(value: &str) -> Secret {
        Secret {
            value: value.into(),
            source: Source::Environment,
        }
    }

    /// auth/crypto.ts KEY: the SHA-256 of the secret, for encrypted secrets (crypto.rs).
    pub fn encryption_key(&self) -> [u8; 32] {
        Sha256::digest(self.value.as_bytes()).into()
    }

    fn mac(&self, signed: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.value.as_bytes())
            .expect("HMAC takes any key length");
        mac.update(signed.as_bytes());
        b64url(&mac.finalize().into_bytes())
    }

    /// portalAssets.ts imageProxySignature: HMAC-SHA256 of `u` keyed by
    /// HMAC-SHA256(secret, "image-proxy"), base64url, its first 22 characters.
    pub fn image_proxy_signature(&self, u: &str) -> String {
        self.signature(b"image-proxy", u)
    }

    /// art.ts: the same for My Library's pictures, keyed by "local-art".
    pub fn local_art_signature(&self, a: &str) -> String {
        self.signature(b"local-art", a)
    }

    /// jellyfinParts.ts partSignature: an address of one of Jellyfin's playlists, for one stream token.
    pub fn jellyfin_part_signature(&self, token: &str, part: &str) -> String {
        self.signature(b"jellyfin-part", &format!("{token}\n{part}"))
    }

    /// jwt.ts successorJti: the `jti` of the refresh token that follows the one with this hash. Nobody without the
    /// secret can tell it.
    pub fn successor_jti(&self, hash: &str) -> String {
        self.keyed(b"refresh-successor", hash)
    }

    fn signature(&self, purpose: &[u8], text: &str) -> String {
        let mut signature = self.keyed(purpose, text);
        signature.truncate(22);
        signature
    }

    /// HMAC-SHA256 of `text`, base64url, with a key of its own for each purpose.
    fn keyed(&self, purpose: &[u8], text: &str) -> String {
        let mut derive = Hmac::<Sha256>::new_from_slice(self.value.as_bytes())
            .expect("HMAC takes any key length");
        derive.update(purpose);
        let key = derive.finalize().into_bytes();
        let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("HMAC takes any key length");
        mac.update(text.as_bytes());
        b64url(&mac.finalize().into_bytes())
    }

    /// jwt.ts createJWT: the fields in order, then `exp` (now + seconds), as
    /// `JSON.stringify({...payload, exp})` writes them.
    pub fn sign(
        &self,
        fields: &[(&str, serde_json::Value)],
        expires_in: u64,
        now_s: u64,
    ) -> String {
        let head = b64url(br#"{"alg":"HS256","typ":"JWT"}"#);
        let mut json = String::from("{");
        for (key, value) in fields.iter().filter(|(k, _)| *k != "exp") {
            json.push_str(&serde_json::Value::from(*key).to_string());
            json.push(':');
            json.push_str(&value.to_string());
            json.push(',');
        }
        json.push_str(&format!("\"exp\":{}}}", now_s + expires_in));
        let body = b64url(json.as_bytes());
        let sig = self.mac(&format!("{head}.{body}"));
        format!("{head}.{body}.{sig}")
    }

    /// The payload of a token of ours, expired or not.
    fn signed(&self, token: &str) -> Option<serde_json::Value> {
        let parts: Vec<&str> = token.split('.').collect();
        let [head, body, sig] = parts[..] else {
            return None;
        };
        let want = self.mac(&format!("{head}.{body}"));
        if want.len() != sig.len() || !constant_time_eq(want.as_bytes(), sig.as_bytes()) {
            return None;
        }
        serde_json::from_slice(&b64url_decode(body)?).ok()
    }

    /// jwt.ts verifyJWT: the payload of a valid, unexpired token.
    pub fn verify(&self, token: &str, now_s: u64) -> Option<serde_json::Value> {
        self.signed(token)
            .filter(|payload| !is_expired(payload, now_s))
    }

    /// jwt.ts isExpiredBearer: a sign-in of ours whose time is over. An app that slept sends one with each of its
    /// first requests.
    pub fn is_expired_bearer(&self, authorization: &str, now_s: u64) -> bool {
        let token = authorization
            .strip_prefix("Bearer ")
            .and_then(|rest| rest.split(' ').next());
        token
            .and_then(|token| self.signed(token))
            .is_some_and(|payload| is_expired(&payload, now_s))
    }

    /// jwt.ts authCheck: the payload of an `Authorization: Bearer <token>` header. A refresh token (it
    /// has a `type`) only gets a new session.
    pub fn check_bearer(
        &self,
        authorization: Option<&str>,
        now_s: u64,
    ) -> Option<serde_json::Value> {
        let header = authorization?;
        if !header.starts_with("Bearer ") {
            return None;
        }
        self.verify(header.split(' ').nth(1)?, now_s)
            .filter(|payload| payload.get("type").is_none_or(serde_json::Value::is_null))
    }
}

/// `payload.exp && payload.exp < now`: no exp (or 0) never expires.
fn is_expired(payload: &serde_json::Value, now_s: u64) -> bool {
    let exp = payload.get("exp").and_then(serde_json::Value::as_f64);
    exp.is_some_and(|exp| exp != 0.0 && exp < now_s as f64)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// On the disk when this returns: nothing may be encrypted with a key that a power loss can take.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_round_trips_as_node_encodes() {
        // Buffer.from("PortalCast?>").toString("base64url") === "UG9ydGFsQ2FzdD8-"
        assert_eq!(b64url(b"PortalCast?>"), "UG9ydGFsQ2FzdD8-");
        assert_eq!(b64url(b"ab"), "YWI");
        assert_eq!(b64url(b"a"), "YQ");
        for len in 0..40 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(b64url_decode(&b64url(&bytes)).unwrap(), bytes);
        }
        assert!(b64url_decode("a+b").is_none());
    }

    /// The token a jwt.json recipe describes (gen-jwt.ts `build`).
    fn build(case: &serde_json::Value, secret: &Secret, other: &Secret) -> String {
        let body = case["body"].as_str().unwrap();
        let head = b64url(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = b64url(body.as_bytes());
        let key = if case["other"].as_bool() == Some(true) {
            other
        } else {
            secret
        };
        let sig = key.mac(&format!("{head}.{payload}"));
        match case["tamper"].as_str() {
            Some("sig") => {
                let last = if sig.ends_with('A') { 'B' } else { 'A' };
                format!("{head}.{payload}.{}{last}", &sig[..sig.len() - 1])
            }
            Some("body") => format!(
                "{head}.{}.{sig}",
                b64url(body.replacen("\"user\"", "\"admin\"", 1).as_bytes())
            ),
            Some("two") => format!("{head}.{payload}"),
            Some("four") => format!("{head}.{payload}.{sig}.x"),
            Some("empty") => String::new(),
            _ => format!("{head}.{payload}.{sig}"),
        }
    }

    /// Every case in rust/tests/cases/jwt.json (recipes and jwt.ts's answers, gen-jwt.ts).
    #[test]
    fn tokens_read_as_node_reads_them() {
        let dir = crate::testing::cases();
        let cases: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("jwt.json")).unwrap()).unwrap();
        let secret = Secret::from_value(cases["secret"].as_str().unwrap());
        let other = Secret::from_value(cases["other"].as_str().unwrap());
        let now = cases["now"].as_u64().unwrap();
        for case in cases["cases"].as_array().unwrap() {
            let header = case["header"]
                .as_str()
                .map(|h| h.replace("{t}", &build(case, &secret, &other)));
            let got = secret
                .check_bearer(header.as_deref(), now)
                .unwrap_or(serde_json::Value::Bool(false));
            assert_eq!(got, case["answer"], "{case}");
        }
        for case in cases["signed"].as_array().unwrap() {
            let fields: Vec<(&str, serde_json::Value)> = case["fields"]
                .as_array()
                .unwrap()
                .iter()
                .map(|pair| (pair[0].as_str().unwrap(), pair[1].clone()))
                .collect();
            let token = secret.sign(&fields, case["expiresIn"].as_u64().unwrap(), now);
            let sha: String = Sha256::digest(token.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(sha, case["signedSha256"].as_str().unwrap(), "{case}");
        }
    }

    #[test]
    fn a_new_install_gets_a_key_file_and_keeps_it() {
        let dir = crate::db::test_folder().join(format!("pc-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join("secret.key"));
        if std::env::var_os("JWT_SECRET").is_some() {
            return; // the environment wins; nothing to check here
        }
        let first = Secret::resolve(&dir).unwrap();
        assert_eq!(first.source, Source::Generated);
        assert_eq!(first.value.len(), 64);
        let again = Secret::resolve(&dir).unwrap();
        assert_eq!(again.source, Source::File);
        assert_eq!(again.value, first.value);
        // Saved again by an editor that puts a mark before the text.
        let marked = format!("\u{feff}{}\r\n", first.value);
        std::fs::write(dir.join("secret.key"), marked).unwrap();
        assert_eq!(Secret::resolve(&dir).unwrap().value, first.value);
        std::fs::write(dir.join("secret.key"), "short\n").unwrap();
        assert_eq!(Secret::resolve(&dir).unwrap().source, Source::Generated);
        let short = std::fs::read_to_string(dir.join("secret.key.short"));
        assert_eq!(short.unwrap(), "short\n");
        // One that is there and cannot be read stays as it is.
        let odd = [0xff; 64];
        std::fs::write(dir.join("secret.key"), odd).unwrap();
        assert!(Secret::resolve(&dir).is_err());
        assert_eq!(std::fs::read(dir.join("secret.key")).unwrap(), odd);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
