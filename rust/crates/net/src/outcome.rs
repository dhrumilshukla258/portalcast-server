//! What a signed-in route answers with, and small readings of settings and values that many of them share.

use hyper::StatusCode;
use hyper::header::{self, HeaderMap};
use serde_json::Value;

/// A security event to record: kind, detail, user.
pub type Event = (&'static str, Option<String>, Option<i64>);

#[derive(Debug)]
pub struct Outcome {
    pub status: StatusCode,
    pub json: String,
    pub event: Option<Event>,
}

pub fn reply(status: StatusCode, json: String) -> Outcome {
    Outcome {
        status,
        json,
        event: None,
    }
}

/// crypto.randomUUID(): a version 4 UUID.
pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    // The OS random source does not fail in practice; a zero UUID would only collide in a family name.
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// `!!value` for a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// publicUrl.ts getPublicOrigin when PUBLIC_BASE_URL / Admin › Settings gives the address:
/// its scheme and host (port only when not the default). None when unset, not a URL, or not
/// http(s): then Node works the address out from the request, so it answers.
pub fn public_origin(configured: &str) -> Option<String> {
    if configured.is_empty() {
        return None;
    }
    let url = url::Url::parse(configured).ok()?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// jellyfinConfig: the server's address (trimmed, no trailing slash) when it and the API key
/// are set and the address starts like http(s)://host.
pub fn base_url(url: &str, api_key: &str) -> Option<String> {
    let url = crate::settings::js_trim(url).trim_end_matches('/');
    if url.is_empty() || crate::settings::js_trim(api_key).is_empty() {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))?;
    let host_starts = rest
        .chars()
        .next()
        .is_some_and(|c| c != '/' && !c.is_whitespace());
    host_starts.then(|| url.to_string())
}

/// publicUrl.ts getPublicOrigin: the configured address, else the one the request came to. None
/// where Node may read the headers another way (repeated, or a host with unusual characters).
pub fn origin(configured: &str, headers: &HeaderMap) -> Option<String> {
    if !configured.is_empty() {
        let set = public_origin(configured);
        // Node takes the request's when the setting is no address (`play.example.org`), and says so in its log.
        if set.is_some() || !crate::env_file::is_alone() {
            return set;
        }
    }
    // The header's only value: Some(None) when it is not sent.
    let only = |name: &str| -> Option<Option<&str>> {
        let mut values = headers.get_all(name).iter();
        let Some(first) = values.next() else {
            return Some(None);
        };
        values
            .next()
            .is_none()
            .then(|| first.to_str().ok())
            .flatten()
            .map(Some)
    };
    // The first of a proxy's list; an empty header counts as none.
    let forwarded = |name: &str| -> Option<Option<&str>> {
        Some(
            only(name)?
                .filter(|v| !v.is_empty())
                .map(|v| v.split(',').next().unwrap_or("").trim()),
        )
    };
    let proto = match forwarded("x-forwarded-proto")? {
        Some("https") => "https",
        None if crate::tls_listener::is_https() => "https",
        _ => "http",
    };
    let host = match forwarded("x-forwarded-host")? {
        Some(host) => host,
        None => only(header::HOST.as_str())??,
    };
    let plain =
        |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'[' | b']');
    (!host.is_empty() && host.bytes().all(plain)).then(|| format!("{proto}://{host}"))
}

/// shared.ts streamUserLabel: who a link belongs to, from the token's payload.
pub fn viewer_label(user: &Value) -> Option<String> {
    match user.get("email") {
        None | Some(Value::Null) => {}
        Some(Value::String(email)) if email.is_empty() => {}
        Some(Value::String(email)) => return Some(email.clone()),
        Some(_) => return None,
    }
    Some(format!("user:{}", user.get("userId")?.as_i64()?))
}

/// Every name an account's links can have (`viewer_label`): by its email, or by its number.
pub fn viewer_labels(id: i64, email: Option<&str>) -> Vec<String> {
    let email = email.filter(|email| !email.is_empty()).map(String::from);
    email.into_iter().chain([format!("user:{id}")]).collect()
}

/// The Live TV channels' route (GET): the lists' refresh sends the app there.
pub const CHANNELS_PATH: &str = "/api/v2/channels";
