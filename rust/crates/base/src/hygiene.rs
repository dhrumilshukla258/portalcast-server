//! src/infra/requestHygiene.ts: shapes of request that have no legitimate use here (traversal,
//! null bytes, script/SQL/command injection, scanner paths and tools). Checked on the URL's
//! path and query as the WHATWG URL parser leaves them (what hapi's `request.url` holds), and
//! on their percent-decoded form.

use regex::Regex;
use std::sync::LazyLock;

const MAX_URL_LENGTH: usize = 4096;

// The same patterns as requestHygiene.ts. JavaScript's `\b` is ASCII-only, hence `(?-u:\b)`.
static SUSPICIOUS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"(?i)(^|[/\\])\.\.([/\\]|$)|%2e%2e[/\\%]|%2e%2e$", "path traversal"),
        (r"%00|\x00", "null byte"),
        (r"(?i)<\s*script|javascript:|vbscript:|on(load|error|click)\s*=", "script injection"),
        (
            r"(?i)((?-u:\b)union(?-u:\b)[\s/*]+(?-u:\b)select(?-u:\b)|(?-u:\b)select(?-u:\b).+(?-u:\b)from(?-u:\b).+--|;\s*(drop|alter|insert|update|delete)\s+(table|into|from)(?-u:\b)|'\s*or\s*'?1'?\s*=\s*'?1)",
            "sql injection",
        ),
        (r"(?i)/etc/passwd|/proc/self|(?-u:\b)cmd\.exe(?-u:\b)|/bin/sh(?-u:\b)|\$\{.*\}|\{\{.*\}\}", "command/template injection"),
        (r"(?i)/(wp-admin|wp-login\.php|xmlrpc\.php|phpmyadmin|\.env|\.git/|\.aws/|actuator|cgi-bin)(/|$|\?)", "scanner path"),
    ]
    .into_iter()
    .map(|(re, why)| (Regex::new(re).expect("hygiene pattern"), why))
    .collect()
});

static SCANNER_AGENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)sqlmap|nikto|nmap|masscan|acunetix|nessus|dirbuster|gobuster|wpscan|zgrab")
        .expect("agent pattern")
});

/// JavaScript's `decodeURIComponent`, or None where it throws (a `%` without two hex digits,
/// or bytes that are not UTF-8).
fn decode_uri_component(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |b: u8| (b as char).to_digit(16);
            let hi = bytes.get(i + 1).copied().and_then(hex)?;
            let lo = bytes.get(i + 2).copied().and_then(hex)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Why a request looks hostile, or None. `raw_url` is the path plus `?query` (empty query: no `?`).
pub fn suspicious_reason(raw_url: &str, user_agent: Option<&str>) -> Option<String> {
    // JavaScript counts UTF-16 units; the URL parser leaves only ASCII here.
    let length = raw_url.encode_utf16().count();
    if length > MAX_URL_LENGTH {
        return Some(format!("url length {length}"));
    }
    let Some(decoded) = decode_uri_component(raw_url) else {
        return Some("malformed percent-encoding".into());
    };
    for (re, why) in SUSPICIOUS.iter() {
        if re.is_match(raw_url) || re.is_match(&decoded) {
            return Some((*why).into());
        }
    }
    if user_agent.is_some_and(|ua| SCANNER_AGENT.is_match(ua)) {
        return Some("scanner user-agent".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every case's answer from requestHygiene.ts itself (rust/tests/cases/gen-hygiene.ts).
    #[test]
    fn answers_match_node() {
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../../tests/cases/hygiene.json")).unwrap();
        for case in cases {
            let url = case["url"].as_str().unwrap();
            let agent = case["agent"].as_str();
            let want = case["reason"].as_str();
            assert_eq!(
                suspicious_reason(url, agent).as_deref(),
                want,
                "{url} {agent:?}"
            );
        }
    }

    #[test]
    fn ordinary_requests_pass() {
        for url in [
            "/api/v2/movies?page=2&category=12",
            "/assets/index-AbC123xy.js",
            "/api/v2/search?q=The%20Union%20of%20Friends",
            "/api/images/tmdb/w342/abc.jpg",
            "/",
        ] {
            assert_eq!(suspicious_reason(url, Some("Mozilla/5.0")), None, "{url}");
        }
    }

    #[test]
    fn hostile_shapes_are_named() {
        let cases = [
            ("/a/%2e%2e/etc", "path traversal"),
            ("/x%00y", "null byte"),
            ("/q?x=%3Cscript%3E", "script injection"),
            ("/q?x=1%20union%20select%20pass", "sql injection"),
            ("/q?x=1'%20or%20'1'='1", "sql injection"),
            ("/q?x=${jndi:ldap}", "command/template injection"),
            ("/wp-login.php", "scanner path"),
            ("/.env", "scanner path"),
            ("/x%zz", "malformed percent-encoding"),
            ("/x%C3", "malformed percent-encoding"),
        ];
        for (url, why) in cases {
            assert_eq!(suspicious_reason(url, None).as_deref(), Some(why), "{url}");
        }
        assert_eq!(
            suspicious_reason("/", Some("sqlmap/1.7")).as_deref(),
            Some("scanner user-agent")
        );
        let long = format!("/{}", "a".repeat(4096));
        assert_eq!(
            suspicious_reason(&long, None),
            Some("url length 4097".into())
        );
    }
}
