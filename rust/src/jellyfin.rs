//! Jellyfin sign-in's side of Jellyfin (content/library/jellyfin.ts jellyfinConfig and
//! jellyfinAuthenticate; rust/tests/cases/auth-jellyfin.json records what Node sends and how it
//! reads the answer): /Users/AuthenticateByName with the username and password, which are
//! passed on once and never stored.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(15);
const MAX_ANSWER: usize = 4 * 1024 * 1024;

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

/// What Jellyfin said about a username and password.
#[derive(Debug, Clone, PartialEq)]
pub struct SignIn {
    pub user_id: String,
    pub name: String,
    pub is_admin: bool,
    pub token: String,
}

/// The request jellyfinAuthenticate sends: URL, headers, body.
pub fn sign_in_request(
    base: &str,
    username: &str,
    password: &str,
    device: &str,
) -> (String, Vec<(&'static str, String)>, String) {
    let digest = Sha256::digest(format!("portalcast:{device}:{username}").as_bytes());
    let device_id: String = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()[..32]
        .to_string();
    let headers = vec![
        (
            "Authorization",
            format!(
                r#"MediaBrowser Client="PortalCast", Device="PortalCast", DeviceId="{device_id}", Version="1""#
            ),
        ),
        ("Content-Type", "application/json".to_string()),
        ("Accept", "application/json".to_string()),
    ];
    let body = format!(
        "{{\"Username\":{},\"Pw\":{}}}",
        Value::from(username),
        Value::from(password)
    );
    (format!("{base}/Users/AuthenticateByName"), headers, body)
}

fn truthy(v: Option<&Value>) -> bool {
    v.is_some_and(crate::auth::truthy)
}

/// How jellyfinAuthenticate reads Jellyfin's answer: Ok(None) for wrong details or a disabled
/// user, Err when Jellyfin did not answer usefully (shown as "not reachable").
pub fn read_answer(status: u16, body: &[u8], username: &str) -> Result<Option<SignIn>, String> {
    if matches!(status, 400 | 401 | 403) {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(format!("Jellyfin answered {status}"));
    }
    let data: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let user = data.get("User");
    let policy = user.and_then(|u| u.get("Policy"));
    let id = user.and_then(|u| u.get("Id"));
    let token = data.get("AccessToken");
    if !truthy(id) || !truthy(token) || truthy(policy.and_then(|p| p.get("IsDisabled"))) {
        return Ok(None);
    }
    let name = user
        .and_then(|u| u.get("Name"))
        .filter(|n| crate::auth::truthy(n));
    Ok(Some(SignIn {
        user_id: crate::settings::js_string(id.unwrap_or(&Value::Null)),
        name: name.map_or_else(|| username.to_string(), crate::settings::js_string),
        is_admin: truthy(policy.and_then(|p| p.get("IsAdministrator"))),
        token: crate::settings::js_string(token.unwrap_or(&Value::Null)),
    }))
}

/// Asks Jellyfin.
pub async fn authenticate(
    base: &str,
    username: &str,
    password: &str,
    device: &str,
) -> Result<Option<SignIn>, String> {
    let (url, headers, body) = sign_in_request(base, username, password, device);
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let answer = crate::http_out::request(
        &url,
        hyper::Method::POST,
        &headers,
        Some(body),
        LIMIT,
        MAX_ANSWER,
    )
    .await?;
    read_answer(answer.status, &answer.body, username)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_read_as_jellyfin_config_reads_them() {
        assert_eq!(
            base_url(" http://jf.lan:8096// ", "k").as_deref(),
            Some("http://jf.lan:8096")
        );
        assert_eq!(
            base_url("HTTPS://jf.example", "k").as_deref(),
            Some("HTTPS://jf.example")
        );
        assert_eq!(base_url("http://jf.lan", " "), None);
        assert_eq!(base_url("ftp://jf.lan", "k"), None);
        assert_eq!(base_url("http:///x", "k"), None);
        assert_eq!(base_url("", "k"), None);
    }
}
