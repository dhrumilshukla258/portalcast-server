//! The settings Rust reads, with src/config/settings.ts's rules: a value saved in Admin ›
//! Settings (a `system_config` row `setting:<key>` holding `{"v": value}`), else the
//! environment variable, else the default; `envWins` settings keep the environment value
//! when one is set. Node writes the rows; Rust re-reads them when Node says a setting changed
//! (control socket) and every 30 s.

use rusqlite::Connection;
use std::collections::HashMap;

#[derive(Clone, Copy)]
enum Kind {
    Number,
    Text,
    List,
    Bool,
}

struct Def {
    key: &'static str,
    env: Option<&'static str>,
    kind: Kind,
    default: Value,
    env_wins: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Number(f64),
    Text(String),
    List(Vec<String>),
    Bool(bool),
}

/// Only the settings an area moved to Rust reads; each keeps Node's key, variable and default.
const fn number(key: &'static str, env: Option<&'static str>, default: f64) -> Def {
    Def {
        key,
        env,
        kind: Kind::Number,
        default: Value::Number(default),
        env_wins: false,
    }
}

const fn text(key: &'static str, env: Option<&'static str>) -> Def {
    Def {
        key,
        env,
        kind: Kind::Text,
        default: Value::Text(String::new()),
        env_wins: false,
    }
}

const fn flag(key: &'static str, default: bool) -> Def {
    Def {
        key,
        env: None,
        kind: Kind::Bool,
        default: Value::Bool(default),
        env_wins: false,
    }
}

fn defs() -> [Def; 48] {
    [
        Def {
            key: "trustedProxies",
            env: Some("TRUSTED_PROXIES"),
            kind: Kind::Text,
            default: Value::Text(String::new()),
            env_wins: true,
        },
        number("rateLimitMax", Some("RATE_LIMIT_MAX"), 120.0),
        number("rateLimitWindowMs", Some("RATE_LIMIT_WINDOW_MS"), 60_000.0),
        number(
            "adminLoginRateLimitMax",
            Some("ADMIN_LOGIN_RATE_LIMIT_MAX"),
            5.0,
        ),
        number(
            "adminLoginRateLimitWindowMs",
            Some("ADMIN_LOGIN_RATE_LIMIT_WINDOW_MS"),
            300_000.0,
        ),
        number("banAfterFailures", Some("SECURITY_BAN_AFTER"), 20.0),
        number("banMinutes", Some("SECURITY_BAN_MINUTES"), 60.0),
        text("adminEmail", Some("ADMIN_EMAIL")),
        text("publicBaseUrl", Some("PUBLIC_BASE_URL")),
        text("smtpHost", Some("SMTP_HOST")),
        number("smtpPort", Some("SMTP_PORT"), 587.0),
        text("smtpUser", Some("SMTP_USER")),
        text("smtpPass", Some("SMTP_PASS")),
        text("smtpFrom", Some("SMTP_FROM")),
        text("googleClientId", Some("GOOGLE_CLIENT_ID")),
        text("jellyfinUrl", Some("JELLYFIN_URL")),
        text("jellyfinApiKey", Some("JELLYFIN_API_KEY")),
        flag("jellyfinSignIn", false),
        Def {
            key: "jellyfinNewUsers",
            env: None,
            kind: Kind::Text,
            default: Value::Text("approve".into()),
            env_wins: false,
        },
        flag("jellyfinAdmins", false),
        number("imageCacheGb", None, 200.0),
        text("imageCacheFolder", None),
        text("backupFolder", None),
        number("backupKeep", None, 7.0),
        text("openSubtitlesKey", Some("OPENSUBTITLES_API_KEY")),
        text("subdlKey", Some("SUBDL_API_KEY")),
        text("customArtFolder", None),
        text("jellyfinAppUrl", None),
        flag("jellyfinDirectStreams", true),
        flag("browserFallback", true),
        number("apiRetries", Some("API_RETRIES"), 3.0),
        number("providerTimeoutMs", Some("PROVIDER_TIMEOUT"), 120_000.0),
        number(
            "portalBackgroundGapMs",
            Some("PORTAL_BACKGROUND_GAP_MS"),
            1000.0,
        ),
        number("cbFailureThreshold", Some("CB_FAILURE_THRESHOLD"), 5.0),
        number("cbFailureWindowMs", Some("CB_FAILURE_WINDOW_MS"), 60_000.0),
        number("cbCooldownMs", Some("CB_COOLDOWN_MS"), 30_000.0),
        number("epgBatchDelayMs", Some("EPG_FETCH_BATCH_DELAY_MS"), 500.0),
        number(
            "epgEmptyRecheckHours",
            Some("EPG_EMPTY_RECHECK_HOURS"),
            72.0,
        ),
        number("apiTimeoutMs", Some("API_TIMEOUT"), 5000.0),
        Def {
            key: "allowDirectStreams",
            env: Some("ALLOW_DIRECT_STREAMS"),
            kind: Kind::Bool,
            default: Value::Bool(false),
            env_wins: false,
        },
        Def {
            key: "homeNetworkStreams",
            env: Some("HOME_NETWORK_STREAMS"),
            kind: Kind::Bool,
            default: Value::Bool(true),
            env_wins: false,
        },
        Def {
            key: "seriesFlag",
            env: Some("SERIES_FLAG"),
            kind: Kind::Text,
            default: Value::Text("is_series".into()),
            env_wins: false,
        },
        Def {
            key: "adminEmails",
            env: Some("ADMIN_EMAILS"),
            kind: Kind::List,
            default: Value::List(Vec::new()),
            env_wins: false,
        },
        text("tmdbToken", Some("TMDB_API_READ_TOKEN")),
        Def {
            key: "chartCountry",
            env: Some("CHART_COUNTRY"),
            kind: Kind::Text,
            default: Value::Text("US".into()),
            env_wins: false,
        },
        Def {
            key: "sportsExcludedChannels",
            env: None,
            kind: Kind::List,
            default: Value::List(Vec::new()),
            env_wins: false,
        },
        Def {
            key: "sportsLeagues",
            env: None,
            kind: Kind::List,
            default: Value::List(
                [
                    "cricket",
                    "ipl",
                    "tennis",
                    "premier-league",
                    "champions-league",
                    "la-liga",
                    "formula-1",
                    "nba",
                    "nfl",
                ]
                .map(String::from)
                .to_vec(),
            ),
            env_wins: false,
        },
        // Read once, at start (live_connection.rs).
        Def {
            key: "allowedOrigins",
            env: Some("ALLOWED_ORIGINS"),
            kind: Kind::List,
            default: Value::List(Vec::new()),
            env_wins: false,
        },
    ]
}

/// JavaScript's `Number(String(raw).trim())` for the plain decimal values settings hold.
fn js_number(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return Some(0.0);
    }
    s.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn parse(kind: Kind, raw: &serde_json::Value) -> Option<Value> {
    match (kind, raw) {
        (_, serde_json::Value::Null) => None,
        (Kind::Number, serde_json::Value::Number(n)) => n.as_f64().map(Value::Number),
        (Kind::Number, serde_json::Value::String(s)) => js_number(s).map(Value::Number),
        (Kind::Number, other) => js_number(&other.to_string()).map(Value::Number),
        // `typeof raw === "boolean" ? raw : String(raw).trim().toLowerCase() === "true"`
        (Kind::Bool, serde_json::Value::Bool(b)) => Some(Value::Bool(*b)),
        (Kind::Bool, other) => Some(Value::Bool(
            js_trim(&js_string(other)).to_lowercase() == "true",
        )),
        (Kind::Text, serde_json::Value::String(s)) => Some(Value::Text(s.clone())),
        (Kind::Text, other) => Some(Value::Text(other.to_string())),
        // An array's items, or a comma-separated string; trimmed, empty ones dropped.
        (Kind::List, raw) => {
            let items: Vec<String> = match raw {
                serde_json::Value::Array(items) => items.iter().map(js_string).collect(),
                other => js_string(other).split(',').map(String::from).collect(),
            };
            Some(Value::List(
                items
                    .iter()
                    .map(|s| js_trim(s).to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            ))
        }
    }
}

/// `String(value)` for what a setting holds.
pub fn js_string(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => {
            items.iter().map(js_string).collect::<Vec<_>>().join(",")
        }
        serde_json::Value::Object(_) => "[object Object]".into(),
        other => other.to_string(),
    }
}

/// JavaScript's String.prototype.trim (its whitespace and line terminators).
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    })
}

fn env_value(def: &Def) -> Option<Value> {
    let raw = std::env::var(def.env?).ok().filter(|v| !v.is_empty())?;
    parse(def.kind, &serde_json::Value::String(raw))
}

/// One reading of every setting Rust uses.
#[derive(Clone, Debug)]
pub struct Settings {
    values: HashMap<&'static str, Value>,
}

impl Settings {
    /// Environment and defaults only (before the database is open, and in tests).
    pub fn defaults() -> Self {
        Self::resolve(&HashMap::new())
    }

    fn resolve(saved: &HashMap<String, Value>) -> Self {
        let mut values = HashMap::new();
        for def in defs() {
            let env = env_value(&def);
            let value = match (def.env_wins, env, saved.get(def.key)) {
                (true, Some(env), _) => env,
                (_, _, Some(saved)) => saved.clone(),
                (_, Some(env), None) => env,
                (_, None, None) => def.default.clone(),
            };
            values.insert(def.key, value);
        }
        Settings { values }
    }

    /// The saved rows (`setting:<key>`), parsed as Node parses them. A row that is not JSON or
    /// not a known key is skipped, as Node skips it. A secret is saved encrypted
    /// (`{"enc": ...}`, crypto.rs) and opened with the server secret's key; one that does not
    /// open is skipped (Node: "JWT_SECRET changed?").
    pub fn load(conn: &Connection, secret_key: Option<&[u8; 32]>) -> rusqlite::Result<Self> {
        let mut statement =
            conn.prepare_cached("SELECT key, value FROM system_config WHERE key LIKE 'setting:%'")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let kinds: HashMap<&str, Kind> = defs().iter().map(|d| (d.key, d.kind)).collect();
        let mut saved = HashMap::new();
        for row in rows {
            let (key, value) = row?;
            let key = key.trim_start_matches("setting:").to_string();
            let Some(kind) = kinds.get(key.as_str()) else {
                continue;
            };
            let Some(json) = value.and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
            else {
                continue;
            };
            let json = match json.get("enc").and_then(serde_json::Value::as_str) {
                Some(enc) => {
                    let opened = secret_key
                        .and_then(|k| crate::crypto::decrypt(k, enc))
                        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
                    let Some(value) = opened else { continue };
                    serde_json::json!({ "v": value })
                }
                None => json,
            };
            if let Some(parsed) = json.get("v").and_then(|v| parse(*kind, v)) {
                saved.insert(key, parsed);
            }
        }
        Ok(Self::resolve(&saved))
    }

    pub fn number(&self, key: &str) -> f64 {
        match self.values.get(key) {
            Some(Value::Number(n)) => *n,
            _ => 0.0,
        }
    }

    pub fn text(&self, key: &str) -> &str {
        match self.values.get(key) {
            Some(Value::Text(s)) => s,
            _ => "",
        }
    }

    pub fn flag(&self, key: &str) -> bool {
        matches!(self.values.get(key), Some(Value::Bool(true)))
    }

    pub fn list(&self, key: &str) -> &[String] {
        match self.values.get(key) {
            Some(Value::List(items)) => items,
            _ => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_rows(rows: &[(&str, &str)]) -> Settings {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE system_config (key VARCHAR(255) PRIMARY KEY, value JSON, createdAt DATETIME, updatedAt DATETIME);")
            .unwrap();
        for (k, v) in rows {
            conn.execute(
                "INSERT INTO system_config (key, value) VALUES (?1, ?2)",
                [k, v],
            )
            .unwrap();
        }
        Settings::load(&conn, None).unwrap()
    }

    #[test]
    fn defaults_apply_without_rows() {
        let s = with_rows(&[]);
        assert_eq!(s.number("rateLimitMax"), 120.0);
        assert_eq!(s.number("banMinutes"), 60.0);
    }

    #[test]
    fn saved_values_win_and_strings_parse_as_numbers() {
        let s = with_rows(&[
            ("setting:rateLimitMax", r#"{"v":300}"#),
            ("setting:banAfterFailures", r#"{"v":" 7 "}"#),
            ("setting:banMinutes", r#"not json"#),
            ("setting:unknownKey", r#"{"v":1}"#),
        ]);
        assert_eq!(s.number("rateLimitMax"), 300.0);
        assert_eq!(s.number("banAfterFailures"), 7.0);
        assert_eq!(s.number("banMinutes"), 60.0);
    }

    #[test]
    fn lists_and_text_parse_as_node_parses_them() {
        let s = with_rows(&[
            ("setting:adminEmails", r#"{"v":" a@x.org, ,b@x.org "}"#),
            ("setting:adminEmail", r#"{"v":"Boss@X.org"}"#),
        ]);
        assert_eq!(s.list("adminEmails"), ["a@x.org", "b@x.org"]);
        assert_eq!(s.text("adminEmail"), "Boss@X.org");
        let s = with_rows(&[("setting:adminEmails", r#"{"v":["  c@x.org", "", 5]}"#)]);
        assert_eq!(s.list("adminEmails"), ["c@x.org", "5"]);
        assert_eq!(js_trim("\u{feff}\u{b} a \u{a0}"), "a");
    }

    #[test]
    fn flags_and_secrets_read_as_node_reads_them() {
        let s = with_rows(&[
            ("setting:jellyfinSignIn", r#"{"v":" TRUE "}"#),
            ("setting:jellyfinAdmins", r#"{"v":1}"#),
        ]);
        assert!(s.flag("jellyfinSignIn"));
        assert!(!s.flag("jellyfinAdmins"));
        let key = crate::secret::Secret::from_value("k").encryption_key();
        let enc = crate::crypto::encrypt(&key, r#""a-key""#);
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE system_config (key VARCHAR(255) PRIMARY KEY, value JSON, createdAt DATETIME, updatedAt DATETIME);").unwrap();
        conn.execute(
            "INSERT INTO system_config (key, value) VALUES ('setting:jellyfinApiKey', ?1)",
            [serde_json::json!({ "enc": enc }).to_string()],
        )
        .unwrap();
        assert_eq!(
            Settings::load(&conn, Some(&key))
                .unwrap()
                .text("jellyfinApiKey"),
            "a-key"
        );
        // Without the right key it is as if unsaved.
        assert_eq!(
            Settings::load(&conn, None).unwrap().text("jellyfinApiKey"),
            ""
        );
    }

    #[test]
    fn js_numbers() {
        assert_eq!(js_number(""), Some(0.0));
        assert_eq!(js_number("12.5"), Some(12.5));
        assert_eq!(js_number("abc"), None);
    }
}
