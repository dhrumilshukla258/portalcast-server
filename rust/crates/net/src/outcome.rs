//! What a signed-in route answers with, and small readings of settings and values that many of them share.

use hyper::StatusCode;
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
