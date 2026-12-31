//! Google sign-in's ID tokens, checked as google-auth-library's verifyIdToken checks them
//! (rust/tests/cases/auth-google.json is recorded from it): an RS256 signature by one of
//! Google's current keys, issued by accounts.google.com, for our client id, and in date (five
//! minutes' leeway; at most a day ahead).
//!
//! Google's keys are fetched over HTTPS (www.googleapis.com/oauth2/v3/certs) and kept for as
//! long as Google's Cache-Control says. A token this cannot judge exactly as Node would (a key
//! not in our copy, an encoding Node reads more loosely, the keys out of reach) is `Unsure` and
//! the request goes to Node. Without Node a key that is not known is asked for once more (`for_token`).

use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CLOCK_SKEW_S: f64 = 300.0;
const MAX_LIFETIME_S: f64 = 86_400.0;
const ISSUERS: [&str; 2] = ["accounts.google.com", "https://accounts.google.com"];
const KEYS_HOST: &str = "www.googleapis.com";
const KEYS_PATH: &str = "/oauth2/v3/certs";
const MAX_KEYS_BODY: usize = 256 * 1024;
/// After a failed fetch, Node answers for this long before Rust tries again.
const RETRY_AFTER_MS: u64 = 30_000;
/// Keys that still hold are fetched anew for a key that is not among them, at most this often.
const RENEW_AFTER_MS: u64 = 5 * 60_000;

/// Google's signing keys: kid → (modulus, exponent).
pub type Keys = HashMap<String, (Vec<u8>, Vec<u8>)>;

pub enum Verdict {
    Valid(Map<String, Value>),
    /// Refused, as Node refuses it (401 Invalid Google ID Token).
    Invalid,
    /// Left to Node.
    Unsure,
}

fn json_object(segment: &str) -> Option<Map<String, Value>> {
    let bytes = crate::secret::b64url_decode(segment)?;
    match serde_json::from_slice(&bytes).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// `if (!payload.iat)` then `Number(payload.iat)`: missing or zero is refused; only a JSON
/// number is read here (Node also reads numeric text).
fn time_claim(payload: &Map<String, Value>, key: &str) -> Result<f64, Verdict> {
    match payload.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Err(Verdict::Invalid),
        Some(Value::String(s)) if s.is_empty() => Err(Verdict::Invalid),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(0.0) => Err(Verdict::Invalid),
            Some(x) => Ok(x),
            None => Err(Verdict::Unsure),
        },
        _ => Err(Verdict::Unsure),
    }
}

/// OAuth2Client.verifySignedJwtWithCertsAsync with the default issuers and lifetime.
pub fn verify(token: &str, keys: &Keys, audience: &str, now_ms: u64) -> Verdict {
    let parts: Vec<&str> = token.split('.').collect();
    let [header, payload, signature] = parts[..] else {
        return Verdict::Unsure;
    };
    let (Some(head), Some(claims), Some(signature)) = (
        json_object(header),
        json_object(payload),
        crate::secret::b64url_decode(signature),
    ) else {
        return Verdict::Unsure;
    };
    let Some((n, e)) = head
        .get("kid")
        .and_then(Value::as_str)
        .and_then(|kid| keys.get(kid))
    else {
        return Verdict::Unsure;
    };
    if head.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Verdict::Unsure;
    }
    let key = ring::signature::RsaPublicKeyComponents {
        n: &n[..],
        e: &e[..],
    };
    let signed = &token[..header.len() + 1 + payload.len()];
    if key
        .verify(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            signed.as_bytes(),
            &signature,
        )
        .is_err()
    {
        return Verdict::Invalid;
    }
    let iat = match time_claim(&claims, "iat") {
        Ok(t) => t,
        Err(v) => return v,
    };
    let exp = match time_claim(&claims, "exp") {
        Ok(t) => t,
        Err(v) => return v,
    };
    let now = now_ms as f64 / 1000.0;
    if exp >= now + MAX_LIFETIME_S || now < iat - CLOCK_SKEW_S || now > exp + CLOCK_SKEW_S {
        return Verdict::Invalid;
    }
    let issuer_ok = claims
        .get("iss")
        .and_then(Value::as_str)
        .is_some_and(|iss| ISSUERS.contains(&iss));
    let audience_ok = claims.get("aud").and_then(Value::as_str) == Some(audience);
    if !issuer_ok || !audience_ok {
        return Verdict::Invalid;
    }
    Verdict::Valid(claims)
}

/// Whether the token names a signing key that is not among these: Google may have a new one.
fn names_unknown_key(token: &str, keys: &Keys) -> bool {
    let head = token.split('.').next().and_then(json_object);
    let kid = head.as_ref().and_then(|head| head.get("kid")?.as_str());
    kid.is_some_and(|kid| !keys.contains_key(kid))
}

/// Google's keys as /oauth2/v3/certs lists them (JWK: kid, n, e).
pub fn parse_keys(body: &[u8]) -> Option<Keys> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let mut keys = Keys::new();
    for key in json.get("keys")?.as_array()? {
        if key.get("kty").and_then(Value::as_str) != Some("RSA") {
            continue;
        }
        let field = |k: &str| {
            key.get(k)
                .and_then(Value::as_str)
                .and_then(crate::secret::b64url_decode)
        };
        if let (Some(kid), Some(n), Some(e)) = (
            key.get("kid").and_then(Value::as_str),
            field("n"),
            field("e"),
        ) {
            keys.insert(kid.to_string(), (n, e));
        }
    }
    (!keys.is_empty()).then_some(keys)
}

/// Cache-Control max-age in seconds (0 when absent).
fn max_age(cache_control: Option<&str>) -> u64 {
    cache_control
        .into_iter()
        .flat_map(|v| v.split(','))
        .find_map(|d| d.trim().strip_prefix("max-age="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// GET Google's keys: the keys and how long they hold (ms).
async fn fetch() -> Result<(Keys, u64), String> {
    let answer = crate::http_out::request(
        crate::outbound_way::By::Axios,
        &format!("https://{KEYS_HOST}{KEYS_PATH}"),
        hyper::Method::GET,
        &[("user-agent", "portalcast")],
        None,
        Duration::from_secs(10),
        MAX_KEYS_BODY,
    )
    .await?;
    if answer.status != 200 {
        return Err(format!("status {}", answer.status));
    }
    let age = max_age(
        answer
            .headers
            .get(hyper::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
    );
    let keys = parse_keys(&answer.body).ok_or("no keys in the answer")?;
    Ok((keys, age * 1000))
}

enum Held {
    None,
    Keys { keys: Arc<Keys>, until_ms: u64 },
    Failed { until_ms: u64 },
}

/// Google's keys, fetched when needed and kept while Google says they hold.
pub struct GoogleKeys {
    held: Mutex<Held>,
    /// When they were last asked for.
    asked_ms: AtomicU64,
    /// Held while the keys are fetched anew: who comes meanwhile waits for them.
    renewing: tokio::sync::Mutex<()>,
}

impl Default for GoogleKeys {
    fn default() -> Self {
        GoogleKeys {
            held: Mutex::new(Held::None),
            asked_ms: AtomicU64::new(0),
            renewing: tokio::sync::Mutex::new(()),
        }
    }
}

impl GoogleKeys {
    /// The current keys, or None (the request goes to Node) when they cannot be had now.
    pub async fn get(&self) -> Option<Arc<Keys>> {
        self.get_at(crate::time::now_ms(), fetch).await
    }

    /// The keys to judge this token by. A key that is not among those held has them fetched once anew. None: they
    /// cannot be had now, or the key is still unknown: nobody can say whether the token is good.
    pub async fn for_token(&self, token: &str) -> Option<Arc<Keys>> {
        self.for_token_at(token, crate::time::now_ms(), fetch).await
    }

    async fn for_token_at<F, A>(&self, token: &str, now: u64, fetch: F) -> Option<Arc<Keys>>
    where
        F: Fn() -> A,
        A: Future<Output = Result<(Keys, u64), String>>,
    {
        let keys = self.get_at(now, &fetch).await?;
        if !names_unknown_key(token, &keys) {
            return Some(keys);
        }
        let _turn = self.renewing.lock().await;
        let keys = self.get_at(now, &fetch).await?;
        if !names_unknown_key(token, &keys) {
            return Some(keys);
        }
        let is_due = |asked: u64| (now >= asked.saturating_add(RENEW_AFTER_MS)).then_some(now);
        // What fails leaves the keys that are held.
        let order = Ordering::SeqCst;
        self.asked_ms.try_update(order, order, is_due).ok()?;
        match fetch().await {
            Ok((keys, hold_ms)) => {
                let keys = self.hold(keys, now + hold_ms);
                (!names_unknown_key(token, &keys)).then_some(keys)
            }
            Err(error) => {
                crate::log(
                    serde_json::json!({ "event": "google_keys_unavailable", "error": error }),
                );
                None
            }
        }
    }

    fn hold(&self, keys: Keys, until_ms: u64) -> Arc<Keys> {
        let keys = Arc::new(keys);
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = Held::Keys {
            keys: keys.clone(),
            until_ms,
        };
        keys
    }

    async fn get_at<F, A>(&self, now: u64, fetch: F) -> Option<Arc<Keys>>
    where
        F: Fn() -> A,
        A: Future<Output = Result<(Keys, u64), String>>,
    {
        {
            let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            match &*held {
                Held::Keys { keys, until_ms } if now < *until_ms => return Some(keys.clone()),
                Held::Failed { until_ms } if now < *until_ms => return None,
                _ => {}
            }
        }
        self.asked_ms.store(now, Ordering::SeqCst);
        match fetch().await {
            Ok((keys, hold_ms)) => Some(self.hold(keys, now + hold_ms)),
            Err(error) => {
                crate::log(
                    serde_json::json!({ "event": "google_keys_unavailable", "error": error }),
                );
                let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                *held = Held::Failed {
                    until_ms: now + RETRY_AFTER_MS,
                };
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> Value {
        let dir = portalcast_base::testing::cases();
        serde_json::from_str(&std::fs::read_to_string(dir.join("auth-google.json")).unwrap())
            .unwrap()
    }

    fn keys_of(data: &Value) -> Keys {
        let k = &data["key"];
        let body = serde_json::json!({ "keys": [{ "kty": "RSA", "kid": k["kid"], "n": k["n"], "e": k["e"] }] });
        parse_keys(body.to_string().as_bytes()).unwrap()
    }

    pub fn token_of(case: &Value) -> String {
        let hex = case["signatureHex"].as_str().unwrap();
        let sig: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        format!(
            "{}.{}.{}",
            crate::secret::b64url(case["header"].as_str().unwrap().as_bytes()),
            crate::secret::b64url(case["payload"].as_str().unwrap().as_bytes()),
            crate::secret::b64url(&sig)
        )
    }

    /// Every token in auth-google.json, judged as google-auth-library judged it.
    #[test]
    fn tokens_are_judged_as_google_auth_library_judges_them() {
        let data = data();
        let keys = keys_of(&data);
        for case in data["tokens"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let payload: Value = serde_json::from_str(case["payload"].as_str().unwrap()).unwrap();
            // The moment it was recorded: a time claim less its offset.
            let at_s = ["iat", "exp"]
                .iter()
                .find_map(|k| Some(payload[*k].as_f64()? - case[format!("{k}Offset")].as_f64()?))
                .unwrap();
            let verdict = verify(
                &token_of(case),
                &keys,
                case["audience"].as_str().unwrap(),
                (at_s * 1000.0) as u64,
            );
            let got = match verdict {
                Verdict::Valid(_) => "valid",
                Verdict::Invalid => "invalid",
                Verdict::Unsure => "unsure",
            };
            let want = if case["verdict"] == "valid" {
                "valid"
            } else {
                "invalid"
            };
            assert_eq!(got, want, "{name}: Node said {}", case["verdict"]);
        }
    }

    #[tokio::test]
    async fn a_new_key_of_googles_is_fetched_once_and_not_all_the_time() {
        use std::sync::atomic::AtomicUsize;
        let token = |kid: &str| {
            let head = serde_json::json!({ "alg": "RS256", "kid": kid }).to_string();
            format!("{}.e30.AA", crate::secret::b64url(head.as_bytes()))
        };
        let keys = |kid: &str| Keys::from([(kid.to_string(), (vec![1], vec![1]))]);
        let counter = AtomicUsize::new(0);
        let asked = &counter;
        let gives = move |kid: &'static str| {
            move || {
                asked.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Ok((keys(kid), 24 * 3_600_000)))
            }
        };
        let fails = || {
            asked.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Err("no way".to_string()))
        };
        let count = || asked.load(Ordering::SeqCst);
        let held = GoogleKeys::default();
        let (start, later) = (1_000_000, RENEW_AFTER_MS);
        let (old, new) = (token("old"), token("new"));
        assert!(held.for_token_at(&old, start, gives("old")).await.is_some());
        // Too soon after the last time: not known, and nobody is asked.
        assert!(
            held.for_token_at(&new, start + 1, gives("new"))
                .await
                .is_none()
        );
        assert_eq!(count(), 1);
        // Google is away: the keys that are held stay.
        let at = start + later;
        assert!(held.for_token_at(&new, at, fails).await.is_none());
        assert!(held.for_token_at(&old, at + 1, fails).await.is_some());
        assert!(
            held.for_token_at(&new, at + 1, gives("new"))
                .await
                .is_none()
        );
        assert_eq!(count(), 2);
        let at = at + later;
        assert!(held.for_token_at(&new, at, gives("new")).await.is_some());
        assert!(held.for_token_at(&new, at + 1, fails).await.is_some());
        assert_eq!(count(), 3);
        // What is no token needs no new key: it is judged, and refused.
        for odd in ["", "a.b", "e30.e30.AA"] {
            assert!(held.for_token_at(odd, at + later, fails).await.is_some());
        }
        assert_eq!(count(), 3);
        // Two at the same moment: one asks, and both have the new keys.
        let at = at + 2 * later;
        let newer = token("newer");
        let slow = || async {
            tokio::task::yield_now().await;
            gives("newer")().await
        };
        let (one, other) = tokio::join!(
            held.for_token_at(&newer, at, slow),
            held.for_token_at(&newer, at, slow),
        );
        assert!(one.is_some() && other.is_some());
        assert_eq!(count(), 4);
    }

    #[test]
    fn unknown_keys_and_odd_tokens_are_left_to_node() {
        let data = data();
        let valid = &data["tokens"][0];
        let token = token_of(valid);
        let at = serde_json::from_str::<Value>(valid["payload"].as_str().unwrap()).unwrap()["iat"]
            .as_u64()
            .unwrap()
            * 1000
            + 10_000;
        let audience = data["clientId"].as_str().unwrap();
        assert!(matches!(
            verify(&token, &Keys::new(), audience, at),
            Verdict::Unsure
        ));
        assert!(matches!(
            verify("a.b", &keys_of(&data), audience, at),
            Verdict::Unsure
        ));
        assert!(matches!(
            verify(&format!("{token}="), &keys_of(&data), audience, at),
            Verdict::Unsure
        ));
        assert!(matches!(
            verify(&token, &keys_of(&data), audience, at),
            Verdict::Valid(_)
        ));
    }

    /// Fetches Google's real keys over the network: `cargo test -- --ignored google_keys`.
    #[test]
    #[ignore = "network"]
    fn google_keys_can_be_fetched() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (keys, hold_ms) = runtime.block_on(fetch()).unwrap();
        assert!(!keys.is_empty());
        assert!(hold_ms > 0);
        let cache = GoogleKeys::default();
        assert!(runtime.block_on(cache.get()).is_some());
    }

    #[test]
    fn cache_lifetimes_are_read_from_cache_control() {
        assert_eq!(
            max_age(Some("public, max-age=23652, must-revalidate, no-transform")),
            23652
        );
        assert_eq!(max_age(Some("no-cache")), 0);
        assert_eq!(max_age(None), 0);
    }
}
