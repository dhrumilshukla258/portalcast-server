//! Admin › Settings, the background jobs and the set-up guide (src/config/settings.ts, src/routes/admin/
//! settings.ts and setupGuide.ts). rust/tests/cases/admin-settings.json is recorded from them. The security page
//! is admin_security.rs, which `answer` here passes on to.
//!
//! - **One list of settings**: setting_list.in, with everything Admin shows of each. What a setting is worth is a
//!   saved value, else the environment, else the preset; `env_wins` ones (the trusted proxies) keep the
//!   environment's, which is the way back in after a wrong one was saved.
//! - **A secret leaves as dots and its last four signs, a short one as dots alone.** `read` masks it as it reads the row, so `describe` never
//!   has the plain one. An address with a user or password in it (saving refuses one, the environment may
//!   hold one) is shown without them. No message and no event names a value.
//! - **Nothing is saved that would not be read at the next start**: what was written is read back as the start
//!   reads it, in the same transaction, and does not stay if it is not the same. Text for the trusted proxies
//!   that names none is refused: it would count as no proxy at all, and everybody would have the proxy's
//!   address. So is a range so wide that strangers are in it: they could say which address they have.
//! - **A stored secret goes only to the address it was entered for** (`SENT_TO`, `alter`): with a new address it is
//!   emptied in the same transaction unless the request brings one (`secret`), and the answer's `notice` says so.
//! - A number that is left empty is refused; Node takes it for 0, which turns backups or a cache off.
//! - The role is read again with every request, in the transaction that writes.
//!
//! Rows: `system_config`, `setting:<key>` holding `{"v": value}` or `{"enc": sealed}`, and `setupGuide:dismissed`.

use crate::admin::{Admin, After, Refused, Said, must_be_admin, part};
use crate::admin_security::changed;
use crate::api::object;
use crate::auth::truthy;
use crate::catalog_page::json_str;
use crate::client_ip::TrustedProxies;
use crate::jobs::Jobs;
use crate::security::Security;
pub use crate::setting_list::{Def, Kind, LIST};
use crate::settings::{Settings, Value, js_trim};
use crate::time::sequelize_date;
use bytes::Bytes;
use hyper::Method;
use rusqlite::types::Value as Stored;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

/// The largest body of any route here (settings.ts maxBytes).
const MAX_BODY: usize = 64 * 1024;
const ROW: &str = "setting:";
const DISMISSED: &str = "setupGuide:dismissed";
/// Settings that hold a web address.
const ADDRESSES: [&str; 3] = ["publicBaseUrl", "jellyfinUrl", "jellyfinAppUrl"];
const DOTS: &str = "••••";

// ── the settings ────────────────────────────────────────────────────────────────

fn def_of(name: &str) -> Result<&'static Def, Refused> {
    let found = LIST.iter().find(|def| def.key == name);
    found.ok_or_else(|| Refused::new(404, "Unknown setting"))
}

/// A variable of the environment; None when it is not set or empty.
pub fn environment(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Every variable this page shows something of. Where only a `.env` file of Node's sets one of them
/// (env_file.rs), the page is Node's.
pub fn variables() -> Vec<&'static str> {
    let fixed = [
        "PORT",
        "TLS_CERT_PATH",
        "UV_THREADPOOL_SIZE",
        "JWT_SECRET",
        "ADMIN_PASSWORD",
    ];
    LIST.iter().filter_map(|def| def.env).chain(fixed).collect()
}

// ── values as JavaScript reads and writes them ─────────────────────────────────

/// `String(value)`.
pub fn as_text(value: &Json) -> String {
    match value {
        Json::Null => "null".into(),
        Json::Bool(b) => b.to_string(),
        Json::Number(n) => n.as_f64().map_or_else(|| n.to_string(), number_text),
        Json::String(text) => text.clone(),
        Json::Array(items) => {
            let inner = |item: &Json| {
                if item.is_null() {
                    String::new()
                } else {
                    as_text(item)
                }
            };
            items.iter().map(inner).collect::<Vec<_>>().join(",")
        }
        Json::Object(_) => "[object Object]".into(),
    }
}

/// `String(n)`.
pub fn number_text(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if (1e-6..1e21).contains(&n.abs()) {
        return n.to_string();
    }
    let text = format!("{n:e}");
    match text.split_once('e') {
        Some((digits, power)) if !power.starts_with('-') => format!("{digits}e+{power}"),
        _ => text,
    }
}

/// `Number("0x10")` and the like. None: not written that way.
fn number_in_base(text: &str) -> Option<f64> {
    let base = match text.get(..2)? {
        "0x" | "0X" => 16,
        "0o" | "0O" => 8,
        "0b" | "0B" => 2,
        _ => return None,
    };
    let digits = &text[2..];
    let mut n = if digits.is_empty() { f64::NAN } else { 0.0 };
    for c in digits.chars() {
        let digit = c.to_digit(base).map_or(f64::NAN, f64::from);
        n = n * f64::from(base) + digit;
    }
    Some(n)
}

/// `Number(text)`; NaN for what is no number.
pub fn number_of(text: &str) -> f64 {
    let text = js_trim(text);
    if let Some(n) = number_in_base(text) {
        return n;
    }
    // Rust also reads words ("inf", "nan").
    let is_plain = |b: u8| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-');
    match text {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if text.bytes().all(is_plain) => text.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// settings.ts parse. None: nothing, or no number where one is needed.
fn parse(kind: Kind, raw: &Json) -> Option<Value> {
    if raw.is_null() {
        return None;
    }
    Some(match kind {
        Kind::Number => {
            let n = match raw {
                Json::Number(n) => n.as_f64()?,
                other => number_of(&as_text(other)),
            };
            if !n.is_finite() {
                return None;
            }
            Value::Number(n)
        }
        Kind::Flag => Value::Bool(match raw {
            Json::Bool(is_on) => *is_on,
            other => js_trim(&as_text(other)).eq_ignore_ascii_case("true"),
        }),
        Kind::List => {
            let items: Vec<String> = match raw {
                Json::Array(items) => items.iter().map(as_text).collect(),
                other => as_text(other).split(',').map(String::from).collect(),
            };
            let items = items.iter().map(|item| js_trim(item));
            let items = items.filter(|item| !item.is_empty());
            Value::List(items.map(String::from).collect())
        }
        Kind::Text => Value::Text(as_text(raw)),
    })
}

/// `JSON.stringify(value)`.
fn json_of(value: &Value) -> String {
    match value {
        Value::Number(n) => number_text(*n),
        Value::Text(text) => json_str(text),
        Value::Bool(is_on) => is_on.to_string(),
        Value::List(items) => serde_json::to_string(items).unwrap_or_default(),
    }
}

// ── reading ─────────────────────────────────────────────────────────────────────

/// A setting as the page shows it. It holds nothing secret.
pub struct Shown {
    def: &'static Def,
    source: &'static str,
    /// JSON; masked.
    value: String,
    is_set: bool,
}

/// A stored row's value. None: not one, as the next start would say too.
fn opened(def: &Def, row: &str, key: &[u8; 32]) -> Option<Value> {
    let row: Json = serde_json::from_str(row).ok()?;
    match row.get("enc").and_then(Json::as_str) {
        Some(sealed) => {
            let plain = crate::crypto::decrypt(key, sealed)?;
            parse(def.kind, &serde_json::from_str(&plain).ok()?)
        }
        None => parse(def.kind, row.get("v")?),
    }
}

/// Which of the environment's value and the saved one counts, and where it is from.
fn counting(def: &Def, outside: Option<Value>, typed: Option<Value>) -> (Value, &'static str) {
    match (outside, typed) {
        (Some(value), _) if def.env_wins => (value, "environment"),
        (_, Some(value)) => (value, "admin"),
        (Some(value), None) => (value, "environment"),
        (None, None) => (def.preset.value(), "default"),
    }
}

/// Every setting as it is now, for the page.
pub fn read(c: &Connection, key: &[u8; 32], env: Env<'_>) -> rusqlite::Result<Vec<Shown>> {
    let mut saved: HashMap<String, String> = HashMap::new();
    let mut statement =
        c.prepare_cached("SELECT key, value FROM system_config WHERE key LIKE 'setting:%'")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if let (Stored::Text(name), Stored::Text(value)) =
            (row.get::<_, Stored>(0)?, row.get::<_, Stored>(1)?)
        {
            saved.insert(name, value);
        }
    }
    let shown = LIST.iter().map(|def| {
        let outside = def.env.and_then(env);
        let outside = outside.and_then(|raw| parse(def.kind, &Json::String(raw)));
        let row = saved.get(&format!("{ROW}{}", def.key));
        let typed = row.and_then(|row| opened(def, row, key));
        let (value, source) = counting(def, outside, typed);
        Shown {
            def,
            source,
            value: shown_value(def, &value),
            is_set: match &value {
                Value::Text(text) => !text.is_empty(),
                Value::List(items) => !items.is_empty(),
                Value::Number(_) | Value::Bool(_) => true,
            },
        }
    });
    Ok(shown.collect())
}

fn shown_value(def: &Def, value: &Value) -> String {
    if def.secret {
        return json_str(&match value {
            Value::Text(text) => masked(text),
            Value::List(items) => masked(&items.join(",")),
            Value::Number(_) | Value::Bool(_) => DOTS.into(),
        });
    }
    match value {
        Value::Text(text) if ADDRESSES.contains(&def.key) => json_str(&without_sign_in(text)),
        _ => json_of(value),
    }
}

/// A secret of fewer signs shows none of them: four would be most of it.
const LONG: usize = 8;

/// Dots and the last four signs (as JavaScript counts them; never half of one).
fn masked(secret: &str) -> String {
    if secret.is_empty() {
        return String::new();
    }
    if secret.encode_utf16().count() < LONG {
        return DOTS.into();
    }
    let mut units = 0;
    let mut start = secret.len();
    for (at, c) in secret.char_indices().rev() {
        units += c.len_utf16();
        if units > 4 {
            break;
        }
        start = at;
    }
    format!("{DOTS}{}", &secret[start..])
}

/// A web address without a user or password.
fn is_web_address(text: &str) -> bool {
    url::Url::parse(text).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none_or(str::is_empty)
    })
}

fn without_sign_in(text: &str) -> String {
    if !text.contains('@') || is_web_address(text) {
        return text.into();
    }
    let cut = text.split_once("//").and_then(|(before, rest)| {
        let at = rest.find('@')?;
        // Another @, or a / before it: where the password ends is not certain.
        let is_certain = !rest[at + 1..].contains('@') && !rest[..at].contains(['/', '\\']);
        is_certain.then(|| format!("{before}//{DOTS}{}", &rest[at..]))
    });
    cut.unwrap_or_else(|| DOTS.into())
}

/// What the page shows and cannot change: it is set outside.
#[derive(Clone, Debug, Default)]
pub struct Fixed {
    data_folder: String,
    port: String,
    has_certificate: bool,
    threads: String,
    is_secret_outside: bool,
    has_password: bool,
}

impl Fixed {
    /// `is_secret_outside`: the server secret comes from `JWT_SECRET`, not from the data folder.
    pub fn of(database: &Path, is_secret_outside: bool, env: Env<'_>) -> Fixed {
        let folder = database.parent().unwrap_or(Path::new("."));
        let port = env("PORT").map(|port| number_of(&port));
        let port = port.filter(|port| !port.is_nan() && *port != 0.0);
        Fixed {
            data_folder: folder.to_string_lossy().into_owned(),
            port: number_text(port.unwrap_or(3000.0)),
            has_certificate: env("TLS_CERT_PATH").is_some(),
            threads: env("UV_THREADPOOL_SIZE").unwrap_or_else(|| "4".into()),
            is_secret_outside,
            has_password: env("ADMIN_PASSWORD").is_some(),
        }
    }

    /// The rows, with commas between them.
    fn json(&self) -> String {
        let certificate = if self.has_certificate {
            "set"
        } else {
            "not set (plain HTTP; a reverse proxy usually adds HTTPS)"
        };
        let secret = if self.is_secret_outside {
            "set in the environment (JWT_SECRET)"
        } else {
            "generated, kept in the data folder (secret.key)"
        };
        let password = if self.has_password { "set" } else { "not set" };
        // Key, label, value, help.
        let rows: [[&str; 4]; 6] = [
            [
                "dataFolder",
                "Data folder",
                &self.data_folder,
                "Database, key file, uploads and backups. Set in the compose file (SQLITE_DB_PATH).",
            ],
            [
                "port",
                "Port inside the container",
                &self.port,
                "Set in the compose file; the port mapping there must match.",
            ],
            [
                "https",
                "HTTPS certificate",
                certificate,
                "TLS_CERT_PATH and TLS_KEY_PATH in the compose file.",
            ],
            [
                "threadPool",
                "Thread pool size",
                &self.threads,
                "UV_THREADPOOL_SIZE; read before the server starts.",
            ],
            [
                "jwtSecret",
                "Encryption and login key",
                secret,
                "Signs logins and encrypts saved secrets; changing it signs everyone out and makes saved secrets unreadable. Keep a copy of secret.key somewhere safe.",
            ],
            [
                "adminPassword",
                "Recovery admin password",
                password,
                "ADMIN_PASSWORD. An emergency way in if a setting locks you out.",
            ],
        ];
        let row = |[key, label, value, help]: [&str; 4]| {
            object(&[
                ("key", Some(key.into())),
                ("label", Some(label.into())),
                ("value", Some(value.into())),
                ("help", Some(help.into())),
            ])
        };
        rows.map(row).join(",")
    }
}

/// `{settings: [...], fixed: [...]}`.
pub fn describe(settings: &[Shown], facts: &Fixed) -> String {
    let text = |value: Option<&str>| value.map_or("null".to_string(), json_str);
    let number = |value: Option<f64>| value.map_or("null".to_string(), number_text);
    let one = |s: &Shown| {
        let def = s.def;
        let options = def.options.map_or("null".to_string(), |options| {
            serde_json::to_string(options).unwrap_or_default()
        });
        let fields: [(&str, String); 15] = [
            ("key", json_str(def.key)),
            ("group", json_str(def.group)),
            ("label", json_str(def.label)),
            ("help", text(def.help)),
            ("type", json_str(def.kind.name())),
            ("env", text(def.env)),
            ("secret", def.secret.to_string()),
            (
                "apply",
                json_str(if def.restart { "restart" } else { "live" }),
            ),
            ("envWins", def.env_wins.to_string()),
            ("min", number(def.min)),
            ("max", number(def.max)),
            ("options", options),
            ("source", json_str(s.source)),
            ("value", s.value.clone()),
            ("isSet", s.is_set.to_string()),
        ];
        let fields = fields.map(|(name, value)| format!("\"{name}\":{value}"));
        format!("{{{}}}", fields.join(","))
    };
    let all: Vec<String> = settings.iter().map(one).collect();
    format!(
        r#"{{"settings":[{}],"fixed":[{}]}}"#,
        all.join(","),
        facts.json()
    )
}

// ── writing ─────────────────────────────────────────────────────────────────────

fn store(c: &Connection, name: &str, value: &str, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
        params![name, value, sequelize_date(now)],
    )?;
    Ok(())
}

/// What settings.ts saveSetting refuses, and trusted proxies that are none. The messages name no value.
fn check(def: &Def, value: &Value) -> Result<(), Refused> {
    let label = def.label;
    if let Value::Number(n) = value {
        if let Some(min) = def.min.filter(|min| n < min) {
            let min = number_text(min);
            return Err(Refused::bad(format!("\"{label}\" must be at least {min}")));
        }
        if let Some(max) = def.max.filter(|max| n > max) {
            let max = number_text(max);
            return Err(Refused::bad(format!("\"{label}\" must be at most {max}")));
        }
    }
    let Value::Text(text) = value else {
        return Ok(());
    };
    if let Some(options) = def.options
        && !options.contains(&text.as_str())
    {
        let all = options.join(", ");
        return Err(Refused::bad(format!("\"{label}\" must be one of {all}")));
    }
    if ADDRESSES.contains(&def.key) && !text.is_empty() && !is_web_address(text) {
        return Err(Refused::bad(if def.key == "publicBaseUrl" {
            "Public base URL must look like https://stream.example.com"
        } else {
            "The Jellyfin address must look like http://192.168.1.10:8096 (the key goes in its own setting)"
        }));
    }
    if def.key == "trustedProxies" && !are_proxies(text) {
        return Err(Refused::bad(format!(
            "\"{label}\" must be \"private\" alone, or addresses and IPv4 ranges like 10.0.0.5, 172.18.0.0/16 (none wider than /8)"
        )));
    }
    Ok(())
}

/// The widest range of trusted proxies: the widest private one.
const WIDEST: u32 = 8;

/// Every part names a proxy (client_ip.rs leaves out what it cannot read, IPv6 ranges among it), and none a
/// good part of the internet.
fn are_proxies(text: &str) -> bool {
    let is_private = |text: &str| js_trim(text).eq_ignore_ascii_case("private");
    let is_narrow = |part: &str| {
        let bits = part.split_once('/').map(|(_, bits)| js_trim(bits).parse());
        bits.is_none_or(|bits: Result<u32, _>| bits.is_ok_and(|bits| bits >= WIDEST))
    };
    let is_proxy = |part: &str| {
        !is_private(part) && is_narrow(part) && TrustedProxies::parse(part).configured()
    };
    let mut parts = text.split(',').filter(|part| !js_trim(part).is_empty());
    is_private(text) || parts.all(is_proxy)
}

/// Checks and saves a setting. In a transaction of the caller's, which ends without a commit when it is
/// refused.
pub fn save(
    c: &Connection,
    key: &[u8; 32],
    name: &str,
    raw: &Json,
    now: u64,
) -> Result<(), Refused> {
    let def = def_of(name)?;
    let is_empty = !raw.is_null() && js_trim(&as_text(raw)).is_empty();
    if def.kind == Kind::Number && is_empty {
        return Err(Refused::bad(format!("\"{}\": enter a number", def.label)));
    }
    let Some(value) = parse(def.kind, raw) else {
        let kind = def.kind.name();
        return Err(Refused::bad(format!("\"{}\" needs a {kind}", def.label)));
    };
    check(def, &value)?;
    let plain = json_of(&value);
    let row = if def.secret {
        object(&[("enc", Some(crate::crypto::encrypt(key, &plain).into()))])
    } else {
        format!(r#"{{"v":{plain}}}"#)
    };
    let name = format!("{ROW}{name}");
    store(c, &name, &row, now)?;
    let stored: String = c.query_row(
        "SELECT value FROM system_config WHERE key = ?1",
        [&name],
        |r| r.get(0),
    )?;
    if opened(def, &stored, key).as_ref() != Some(&value) {
        return Err(Refused::broken("a saved setting does not read back"));
    }
    Ok(())
}

/// Forgets the saved value: the environment's or the preset counts again. Whether there was one.
pub fn reset(c: &Connection, name: &str) -> Result<bool, Refused> {
    let name = format!("{ROW}{}", def_of(name)?.key);
    let gone = c.execute("DELETE FROM system_config WHERE key = ?1", [name])?;
    Ok(gone > 0)
}

// ── secrets and where they are sent ─────────────────────────────────────────────

/// A stored secret, the settings that say where it is sent, and what an admin reads when it was emptied (the same in
/// src/config/settings.ts).
struct SentTo {
    secret: &'static str,
    addresses: &'static [&'static str],
    notice: &'static str,
}

const SENT_TO: [SentTo; 2] = [
    SentTo {
        secret: "smtpPass",
        addresses: &["smtpHost", "smtpPort"],
        notice: "Enter the password again for the new address.",
    },
    SentTo {
        secret: "jellyfinApiKey",
        addresses: &["jellyfinUrl"],
        notice: "Enter the API key again for the new address.",
    },
];

#[derive(PartialEq)]
struct Place {
    scheme: String,
    host: String,
    port: String,
}

impl Place {
    fn of(address: &[String]) -> Place {
        let text = js_trim(&address[0]);
        if let Some(port) = address.get(1) {
            return Place {
                scheme: String::new(),
                host: text.to_lowercase(),
                port: port.clone(),
            };
        }
        let url = url::Url::parse(text).ok();
        let read = url.as_ref().and_then(|url| {
            Some(Place {
                scheme: url.scheme().into(),
                host: url.host_str()?.into(),
                port: url.port_or_known_default()?.to_string(),
            })
        });
        read.unwrap_or_else(|| Place {
            scheme: String::new(),
            host: text.into(),
            port: String::new(),
        })
    }

    /// Whether what was entered for this place may go to `to`: the same one, or the same by https.
    fn may_follow(&self, to: &Place) -> bool {
        let is_upgrade = self.scheme == "http" && to.scheme == "https" && self.host == to.host;
        let is_usual = self.port == "80" && to.port == "443";
        self == to || (is_upgrade && (self.port == to.port || is_usual))
    }
}

/// What the settings are worth now, as text; `saved` false: as if nothing were saved.
fn worth(
    c: &Connection,
    key: &[u8; 32],
    env: Env<'_>,
    names: &[&str],
    saved: bool,
) -> Result<Vec<String>, Refused> {
    let one = |name: &&str| -> Result<String, Refused> {
        let def = def_of(name)?;
        let outside = def.env.and_then(env);
        let outside = outside.and_then(|raw| parse(def.kind, &Json::String(raw)));
        let sql = "SELECT value FROM system_config WHERE key = ?1";
        let row = c.query_row(sql, [format!("{ROW}{name}")], |r| {
            Ok(match r.get::<_, Stored>(0)? {
                Stored::Text(row) => Some(row),
                _ => None,
            })
        });
        let row = row.optional()?.flatten().filter(|_| saved);
        let typed = row.and_then(|row| opened(def, &row, key));
        Ok(match counting(def, outside, typed).0 {
            Value::Text(text) => text,
            other => json_of(&other),
        })
    };
    names.iter().map(one).collect()
}

/// What an admin saves (`body`: `value`, and `secret` with a new address), or resets (None). A secret whose address
/// changes is emptied, unless a new one comes along; it is saved as empty, for else the environment's would count.
/// What the admin has to be told. In a transaction of the caller's, as `save`.
fn alter(
    c: &Connection,
    key: &[u8; 32],
    env: Env<'_>,
    name: &str,
    body: Option<&Json>,
    now: u64,
) -> Result<Option<&'static str>, Refused> {
    let is_part = |sent: &&SentTo| sent.secret == name || sent.addresses.contains(&name);
    let sent = SENT_TO.iter().find(is_part);
    let place = |sent: &SentTo, saved: bool| -> Result<Place, Refused> {
        Ok(Place::of(&worth(c, key, env, sent.addresses, saved)?))
    };
    let before = sent.map(|sent| place(sent, true)).transpose()?;
    match body {
        Some(body) => save(c, key, name, &body["value"], now)?,
        None => {
            reset(c, name)?;
        }
    }
    let (Some(sent), Some(before)) = (sent, before) else {
        return Ok(None);
    };
    let is_kept = if name == sent.secret {
        // The environment's secret is for the environment's address.
        body.is_some() || place(sent, false)?.may_follow(&before)
    } else {
        let brought = body.map(|body| &body["secret"]);
        let is_text = |raw: &&Json| raw.as_str().is_some_and(|text| !js_trim(text).is_empty());
        if let Some(secret) = brought.filter(is_text) {
            save(c, key, sent.secret, secret, now)?;
            return Ok(None);
        }
        before.may_follow(&place(sent, true)?)
    };
    if is_kept || worth(c, key, env, &[sent.secret], true)?[0].is_empty() {
        return Ok(None);
    }
    save(c, key, sent.secret, &json!(""), now)?;
    Ok(Some(sent.notice))
}

// ── the routes ──────────────────────────────────────────────────────────────────

/// One request. The caller makes sure that its body is JSON by its headers, or that there is none.
pub struct Asked {
    pub method: Method,
    /// As it was sent, percent-encoded.
    pub path: String,
    pub query: Option<String>,
    pub body: Bytes,
}

pub type Later<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A question to Node (`/__front/...`), at most this long.
pub type Call = std::sync::Arc<
    dyn Fn(
            &'static str,
            serde_json::Value,
            std::time::Duration,
        ) -> Later<'static, Result<serde_json::Value, String>>
        + Send
        + Sync,
>;

/// How long after news did not reach Node it is told again (at once in tests).
const TELL_AGAIN: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 20 } else { 30_000 });

/// Tells Node of a change it keeps a copy of, and waits for its answer, at most `limit`. If there is none it is told
/// once more, when it may be itself again: it would go on with the old copy till its next start. `lost`: the log's
/// names for the first and the second time.
pub async fn tell(
    node: &Call,
    path: &'static str,
    message: Json,
    limit: std::time::Duration,
    lost: [&'static str; 2],
) {
    let node = node.clone();
    let ask = move || node(path, message.clone(), limit);
    let Err(error) = ask().await else { return };
    crate::log(json!({ "event": lost[0], "error": error }));
    tokio::spawn(async move {
        tokio::time::sleep(TELL_AGAIN).await;
        if let Err(error) = ask().await {
            crate::log(json!({ "event": lost[1], "error": error }));
        }
    });
}

/// The jobs Node still has. None: Node did not answer.
pub trait NodeJobs: Send + Sync {
    /// In the form of jobs.ts listJobs.
    fn list(&self) -> Later<'_, Option<Vec<Json>>>;
    /// Whether it was started: not when it runs or waits already.
    fn run<'a>(&'a self, name: &'a str) -> Later<'a, Option<bool>>;
}

pub struct Ctx<'a> {
    pub db: Arc<Mutex<Connection>>,
    /// The key secrets are sealed with (secret.rs encryption_key).
    pub key: [u8; 32],
    pub facts: Fixed,
    pub security: &'a Security,
    /// An OpenSubtitles key is built into the server.
    pub has_built_in_key: bool,
    /// The jobs that run here.
    pub jobs: Option<&'a Jobs>,
    /// None: there is no Node.
    pub node: Option<&'a dyn NodeJobs>,
    /// The time now, each time it is asked: what is stored has the time of its own transaction.
    pub clock: Clock,
    /// The database's file, for what reads long (a connection of its own: nobody waits). None: `db`.
    pub database: Option<PathBuf>,
}

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

impl Ctx<'_> {
    /// Runs `work` where it may block, for somebody who is an admin now, in one transaction that is only kept
    /// when it succeeds.
    pub async fn writing<T: Send + 'static>(
        &self,
        who: &Admin,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        let behavior = TransactionBehavior::Immediate;
        self.in_database(who, behavior, work).await
    }

    /// The same for what only reads: it waits for nobody's write.
    pub async fn reading<T: Send + 'static>(
        &self,
        who: &Admin,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        let behavior = TransactionBehavior::Deferred;
        self.in_database(who, behavior, work).await
    }

    /// The same on a connection of its own, for what looks at many rows.
    pub async fn reading_long<T: Send + 'static>(
        &self,
        who: &Admin,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        let Some(database) = self.database.clone() else {
            return self.reading(who, work).await;
        };
        let who = who.clone();
        let done = tokio::task::spawn_blocking(move || -> Result<T, Refused> {
            let mut c = crate::db::open(&database)?;
            let tx = c.transaction()?;
            must_be_admin(&tx, &who)?;
            work(&tx)
        });
        done.await
            .unwrap_or_else(|_| Err(Refused::broken("the work broke off")))
    }

    async fn in_database<T: Send + 'static>(
        &self,
        who: &Admin,
        behavior: TransactionBehavior,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        let (db, who) = (self.db.clone(), who.clone());
        let done = tokio::task::spawn_blocking(move || -> Result<T, Refused> {
            let mut c = db.lock().unwrap_or_else(PoisonError::into_inner);
            let tx = c.transaction_with_behavior(behavior)?;
            must_be_admin(&tx, &who)?;
            let made = work(&tx)?;
            tx.commit()?;
            Ok(made)
        });
        done.await
            .unwrap_or_else(|_| Err(Refused::broken("the work broke off")))
    }
}

/// hapi's own answer to a request it does not pass on.
fn turned_away(status: u16, error: &str, message: &str) -> Said {
    let json = object(&[
        ("statusCode", Some(status.into())),
        ("error", Some(error.into())),
        ("message", Some(message.into())),
    ]);
    Said {
        status,
        json,
        after: Vec::new(),
    }
}

/// There is no such route.
pub fn not_found() -> Said {
    turned_away(404, "Not Found", "Not Found")
}

/// The body as JSON; nothing is null.
pub fn body_of(asked: &Asked) -> Result<Json, Said> {
    if asked.body.len() > MAX_BODY {
        let message = format!("Payload content length greater than maximum allowed: {MAX_BODY}");
        return Err(turned_away(413, "Request Entity Too Large", &message));
    }
    json_in(&asked.body)
}

/// A body whose length is known to be fine.
pub fn json_in(body: &Bytes) -> Result<Json, Said> {
    if body.is_empty() {
        return Ok(Json::Null);
    }
    let read = serde_json::from_slice(body);
    read.map_err(|_| turned_away(400, "Bad Request", "Invalid request payload JSON format"))
}

/// Everything of the area `settings` (admin.rs ROUTES). It must run to its end: a change it made is followed
/// by what `Said::after` says, also when whoever asked has hung up.
pub async fn answer(asked: Asked, who: &Admin, x: &Ctx<'_>) -> Said {
    let path = asked.path.as_str();
    if path.starts_with("/api/admin/security/") {
        return crate::admin_security::answer(&asked, who, x).await;
    }
    let body = if matches!(asked.method, Method::PUT | Method::POST) {
        match body_of(&asked) {
            Ok(body) => body,
            Err(said) => return said,
        }
    } else {
        Json::Null
    };
    let made = match (asked.method.as_str(), path) {
        ("GET", "/api/admin/settings") => shown(who, x).await,
        ("POST", "/api/admin/settings/test-email") => test_mail(&body, who, x).await,
        ("PUT", _) if path.starts_with("/api/admin/settings/") => {
            change(path, Some(body), who, x).await
        }
        ("DELETE", _) if path.starts_with("/api/admin/settings/") => {
            change(path, None, who, x).await
        }
        ("GET", "/api/admin/jobs") => jobs(who, x).await,
        ("POST", _) if path.starts_with("/api/admin/jobs/") => run_job(path, who, x).await,
        ("GET", "/api/admin/setup-guide") => guide(who, x).await,
        ("PUT", "/api/admin/setup-guide") => dismiss(&body, path, who, x).await,
        _ => Ok(not_found()),
    };
    made.unwrap_or_else(Said::from)
}

async fn shown(who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    let key = x.key;
    let settings = x
        .reading(who, move |c| {
            read(c, &key, &environment).map_err(Refused::from)
        })
        .await?;
    Ok(Said::ok(describe(&settings, &x.facts)))
}

/// Saves the value of the setting the path names (`alter`); None: forgets the saved one.
async fn change(path: &str, body: Option<Json>, who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    let name = part(path, 3).unwrap_or_default();
    let (key, clock, setting) = (x.key, x.clock.clone(), name.clone());
    let what = if body.is_some() { "saved" } else { "reset" };
    let (notice, settings) = x
        .writing(who, move |tx| {
            let notice = alter(tx, &key, &environment, &setting, body.as_ref(), clock())?;
            Ok((notice, read(tx, &key, &environment)?))
        })
        .await?;
    // It is a setting's name, or this were refused by now.
    crate::log(json!({ "event": "setting_saved", "setting": name, "change": what }));
    let mut detail = format!("{name} {what}");
    let mut json = describe(&settings, &x.facts);
    if let Some(notice) = notice {
        detail.push_str(", its secret emptied");
        json.truncate(json.len() - 1);
        json = format!(r#"{json},"notice":{}}}"#, json_str(notice));
    }
    let event = changed(who, path, "setting_changed", detail);
    // Of the emptied secret Node hears with its address.
    Ok(Said::ok(json).then(After::Setting(name)).then(event))
}

/// settings.ts `/^[^\s@]+@[^\s@]+\.[^\s@]+$/`.
fn is_mail_address(text: &str) -> bool {
    let is_space = |c: char| js_trim(c.encode_utf8(&mut [0; 4])).is_empty();
    let Some((name, host)) = text.split_once('@') else {
        return false;
    };
    let mut inner = host.chars();
    inner.next();
    inner.next_back();
    !name.is_empty()
        && inner.as_str().contains('.')
        && !host.contains('@')
        && !text.contains(is_space)
}

/// Sends a short letter with the settings saved now, and says what the mail server said.
async fn test_mail(body: &Json, who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    let key = x.key;
    let settings = x
        .reading(who, move |c| {
            Settings::load(c, Some(&key)).map_err(Refused::from)
        })
        .await?;
    let to = body.get("to").filter(|to| truthy(to)).map(as_text);
    let to = to.unwrap_or_else(|| settings.text("adminEmail").to_string());
    let to = js_trim(&to);
    if !is_mail_address(to) {
        return Err(Refused::bad("Give an email address to send the test to"));
    }
    let letter = json!({ "kind": "test", "to": to });
    let sent = crate::mail::control(&letter, &settings).await;
    let sent = sent.unwrap_or(Json::Null);
    if sent["ok"] == true {
        return Ok(Said::ok(object(&[
            ("ok", Some(true.into())),
            ("to", Some(to.into())),
        ])));
    }
    let why = sent["error"].as_str().unwrap_or("no such letter");
    Err(Refused::new(502, format!("The mail was not sent: {why}")))
}

// ── jobs ────────────────────────────────────────────────────────────────────────

/// The order Admin shows the jobs in (jobsRust.ts ORDER).
const ORDER: [&str; 14] = [
    "backup",
    "integrity",
    "library-scan",
    "image-cache",
    "poster-prefill",
    "people",
    "people-gender",
    "sports",
    "provider-dates",
    "new-episodes",
    "imdb-titles",
    "imdb-unmatched",
    "imdb-verify",
    "page-cache",
];

/// The jobs that run here, as `POST /jobs/list` gives them.
pub fn jobs_here(x: &Ctx<'_>) -> Vec<Json> {
    let said = x
        .jobs
        .and_then(|jobs| jobs.answer_now("GET", "/jobs/list", &Json::Null));
    match said.map(|(_, mut said)| said["items"].take()) {
        Some(Json::Array(items)) => items,
        _ => Vec::new(),
    }
}

/// Node's jobs. Without its answer there is no list: half of one would not say what is missing.
async fn jobs_in_node(x: &Ctx<'_>) -> Result<Vec<Json>, Refused> {
    let Some(node) = x.node else {
        return Ok(Vec::new());
    };
    node.list().await.ok_or_else(no_answer)
}

fn no_answer() -> Refused {
    Refused::new(
        503,
        "The jobs could not be asked for. Try again in a moment.",
    )
}

fn has(jobs: &[Json], name: &str) -> bool {
    jobs.iter().any(|job| job["name"] == name)
}

fn in_order(node: Vec<Json>, here: Vec<Json>) -> Vec<Json> {
    let mut all: Vec<Json> = node.into_iter().chain(here).collect();
    // An error may repeat an address it asked.
    for job in &mut all {
        for text in ["lastError", "lastResult"] {
            if let Some(said) = job.get(text).and_then(Json::as_str) {
                let said = crate::log::clean(said).into_owned();
                job[text] = said.into();
            }
        }
    }
    all.sort_by_key(|job| {
        let place = ORDER.iter().position(|name| job["name"] == *name);
        place.unwrap_or(ORDER.len())
    });
    all
}

/// The jobs of both programs, in the page's order.
pub async fn every_job(x: &Ctx<'_>) -> Result<Vec<Json>, Refused> {
    Ok(in_order(jobs_in_node(x).await?, jobs_here(x)))
}

async fn jobs(who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    x.reading(who, |_| Ok(())).await?;
    let items = every_job(x).await?;
    Ok(Said::ok(json!({ "items": items }).to_string()))
}

async fn run_job(path: &str, who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    x.reading(who, |_| Ok(())).await?;
    let name = part(path, 3).unwrap_or_default();
    let started = if has(&jobs_here(x), &name) {
        let asked = json!({ "name": name });
        let said = x
            .jobs
            .and_then(|jobs| jobs.answer_now("POST", "/jobs/run", &asked));
        said.is_some_and(|(_, said)| said["started"] == true)
    } else {
        let is_known = has(&jobs_in_node(x).await?, &name);
        match x.node.filter(|_| is_known) {
            Some(node) => node.run(&name).await.ok_or_else(no_answer)?,
            None => return Err(Refused::new(404, "Unknown job")),
        }
    };
    // It is started, whatever Node says now.
    let node = jobs_in_node(x).await.unwrap_or_default();
    let items = in_order(node, jobs_here(x));
    let json = json!({ "started": started, "items": items });
    Ok(Said::ok(json.to_string()))
}

// ── the set-up guide ────────────────────────────────────────────────────────────

/// What of a server is set up.
fn steps(c: &Connection, settings: &Settings, has_built_in_key: bool) -> rusqlite::Result<String> {
    let (has_profile, has_library, has_user): (bool, bool, bool) = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM config_profiles), EXISTS (SELECT 1 FROM libraries WHERE enabled = 1), \
         EXISTS (SELECT 1 FROM users WHERE role = 'user')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let row: Option<Option<String>> = c
        .query_row(
            "SELECT value FROM system_config WHERE key = ?1",
            [DISMISSED],
            |r| r.get(0),
        )
        .optional()?;
    let row: Option<Json> = row
        .flatten()
        .and_then(|row| serde_json::from_str(&row).ok());
    let is_dismissed = row.is_some_and(|row| row.get("v").is_some_and(truthy));
    let (url, key) = (
        settings.text("jellyfinUrl"),
        settings.text("jellyfinApiKey"),
    );
    let has_subtitles = has_built_in_key || !settings.text("openSubtitlesKey").is_empty();
    let steps = [
        ("admin", true),
        ("provider", has_profile),
        ("jellyfin", crate::jellyfin::base_url(url, key).is_some()),
        ("jellyfinSignIn", settings.flag("jellyfinSignIn")),
        ("libraries", has_library),
        ("tmdb", !settings.text("tmdbToken").is_empty()),
        ("subtitles", has_subtitles),
        ("users", has_user),
    ];
    let steps = object(&steps.map(|(name, is_done)| (name, Some(Json::Bool(is_done)))));
    Ok(format!(r#"{{"dismissed":{is_dismissed},"steps":{steps}}}"#))
}

async fn guide(who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    let (key, has_key) = (x.key, x.has_built_in_key);
    let json = x
        .reading(who, move |c| {
            let settings = Settings::load(c, Some(&key))?;
            steps(c, &settings, has_key).map_err(Refused::from)
        })
        .await?;
    Ok(Said::ok(json))
}

async fn dismiss(body: &Json, path: &str, who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    let is_dismissed = body.get("dismissed").is_some_and(truthy);
    let clock = x.clock.clone();
    x.writing(who, move |tx| {
        let row = format!(r#"{{"v":{is_dismissed}}}"#);
        store(tx, DISMISSED, &row, clock()).map_err(Refused::from)
    })
    .await?;
    let what = if is_dismissed {
        "dismissed"
    } else {
        "opened again"
    };
    let event = changed(who, path, "setting_changed", format!("set-up guide {what}"));
    let json = format!(r#"{{"dismissed":{is_dismissed}}}"#);
    Ok(Said::ok(json).then(event))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::local_time::Zone;

    pub(crate) fn cases() -> Json {
        serde_json::from_str(include_str!("../../../tests/cases/admin-settings.json")).unwrap()
    }

    pub(crate) fn database() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        c
    }

    /// Node's jobs, or a Node that does not answer.
    struct Fake(Option<Vec<Json>>);

    impl NodeJobs for Fake {
        fn list(&self) -> Later<'_, Option<Vec<Json>>> {
            Box::pin(async { self.0.clone() })
        }
        fn run<'a>(&'a self, name: &'a str) -> Later<'a, Option<bool>> {
            Box::pin(async move { Some(name == "sports") })
        }
    }

    pub(crate) struct World {
        pub db: Arc<Mutex<Connection>>,
        pub security: Security,
        jobs: Option<Arc<Jobs>>,
        node: Option<Fake>,
        pub now: u64,
    }

    pub(crate) const KEY: [u8; 32] = [7; 32];

    impl World {
        pub(crate) fn new(now: u64) -> World {
            World {
                db: Arc::new(Mutex::new(database())),
                security: Security::new(Settings::defaults()),
                jobs: None,
                node: None,
                now,
            }
        }

        pub(crate) fn run(&self, sql: &str) {
            self.db.lock().unwrap().execute_batch(sql).unwrap();
        }

        pub(crate) fn save(&self, name: &str, value: &Json) {
            let c = self.db.lock().unwrap();
            save(&c, &KEY, name, value, self.now).unwrap();
        }

        pub(crate) fn ask(&self, who: &Admin, method: &str, url: &str, body: &str) -> Said {
            let now = self.now;
            self.ask_at(Arc::new(move || now), who, method, url, body)
        }

        pub(crate) fn ask_at(
            &self,
            clock: Clock,
            who: &Admin,
            method: &str,
            url: &str,
            body: &str,
        ) -> Said {
            fn sendable<T: Send>(future: T) -> T {
                future
            }
            let (path, query) = url
                .split_once('?')
                .map_or((url, None), |(p, q)| (p, Some(q)));
            let asked = Asked {
                method: method.parse().unwrap(),
                path: path.into(),
                query: query.map(String::from),
                body: Bytes::from(body.to_string()),
            };
            let x = Ctx {
                db: self.db.clone(),
                key: KEY,
                facts: Fixed::default(),
                security: &self.security,
                has_built_in_key: false,
                jobs: self.jobs.as_deref(),
                node: self.node.as_ref().map(|node| node as &dyn NodeJobs),
                clock,
                database: None,
            };
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(sendable(answer(asked, who, &x)))
        }
    }

    pub(crate) fn admin(user: Option<i64>) -> Admin {
        Admin {
            user,
            ip: "192.168.1.2".into(),
            agent: Some("an app".into()),
        }
    }

    fn env_of(case: &Json) -> impl Fn(&str) -> Option<String> {
        let set = case["env"].as_object().cloned().unwrap_or_default();
        move |name| {
            let value = set.get(name)?.as_str()?;
            (!value.is_empty()).then(|| value.to_string())
        }
    }

    /// The whole page, byte for byte; "nothing set" also compares setting_list.in with Node's DEFS.
    #[test]
    fn the_page_is_nodes() {
        let data = cases();
        let all = data["describes"].as_array().unwrap();
        assert_eq!(all.len(), 3);
        for case in all {
            let c = database();
            for (name, value) in case["saved"].as_object().unwrap() {
                save(&c, &KEY, name, value, 0).unwrap();
            }
            let env = env_of(case);
            let facts = Fixed::of(Path::new("<data>/database.db"), true, &env);
            let text = describe(&read(&c, &KEY, &env).unwrap(), &facts);
            assert_eq!(text, case["text"].as_str().unwrap(), "{}", case["name"]);
        }
    }

    #[test]
    fn every_value_is_saved_or_refused_as_node_does() {
        let data = cases();
        let (mut saved, mut refused, mut stricter) = (0, 0, 0);
        for case in data["saves"].as_array().unwrap() {
            let name = case["key"].as_str().unwrap();
            let what = format!("{name} {}", case["value"]);
            let c = database();
            let done = save(&c, &KEY, name, &case["value"], 0);
            let def = def_of(name).unwrap();
            let is_empty = matches!(&case["value"], Json::String(_) | Json::Array(_))
                && js_trim(&as_text(&case["value"])).is_empty();
            if def.kind == Kind::Number && is_empty {
                // Node saves 0.
                let refused = done.unwrap_err();
                assert!(refused.message.ends_with("enter a number"), "{what}");
                stricter += 1;
                continue;
            }
            if let Some(error) = case["error"].as_str() {
                assert_eq!(done, Err(Refused::bad(error)), "{what}");
                refused += 1;
                continue;
            }
            assert_eq!(done, Ok(()), "{what}");
            let row: String = c
                .query_row("SELECT value FROM system_config", [], |r| r.get(0))
                .unwrap();
            let mut is_short = false;
            match case["sealed"].as_str() {
                Some(plain) => {
                    let row: Json = serde_json::from_str(&row).unwrap();
                    let sealed = row["enc"].as_str().unwrap();
                    let opened = crate::crypto::decrypt(&KEY, sealed);
                    assert_eq!(opened.as_deref(), Some(plain), "{what}");
                    let plain: Json = serde_json::from_str(plain).unwrap();
                    is_short = (1..8).contains(&as_text(&plain).encode_utf16().count());
                }
                None => assert_eq!(row, case["stored"].as_str().unwrap(), "{what}"),
            }
            let mut page = read(&c, &KEY, &|_| None).unwrap();
            page.retain(|s| s.def.key == name);
            let text = describe(&page, &Fixed::default());
            let from = text.find("\"source\":").unwrap();
            let to = text.find("],\"fixed\"").unwrap();
            let shown = if is_short {
                // Node shows its last four signs.
                r#""source":"admin","value":"••••","isSet":true}"#
            } else {
                case["shown"].as_str().unwrap()
            };
            assert_eq!(&text[from..to], shown, "{what}");
            saved += 1;
        }
        assert_eq!(saved + refused + stricter, 412);
        let numbers = LIST.iter().filter(|def| def.kind == Kind::Number).count();
        // Each number empty, and the first also as a space and as an empty list.
        assert_eq!(stricter, numbers + 2);
        assert!(refused > 100, "{refused}");
    }

    /// What is saved here is what the server reads at its next start (settings.rs).
    #[test]
    fn the_next_start_reads_what_was_saved() {
        let c = database();
        for (name, value) in [
            ("adminEmail", json!("boss@example.org")),
            ("jellyfinApiKey", json!("an invented \"value\" ü")),
            ("smtpPort", json!(" 465 ")),
            ("imageCacheGb", json!(0.0000001)),
            ("jellyfinSignIn", json!("true")),
            ("adminEmails", json!("a@example.org, b@example.org")),
        ] {
            save(&c, &KEY, name, &value, 0).unwrap();
        }
        let settings = Settings::load(&c, Some(&KEY)).unwrap();
        assert_eq!(settings.text("adminEmail"), "boss@example.org");
        assert_eq!(settings.text("jellyfinApiKey"), "an invented \"value\" ü");
        assert_eq!(settings.number("smtpPort"), 465.0);
        assert_eq!(settings.number("imageCacheGb"), 0.0000001);
        assert!(settings.flag("jellyfinSignIn"));
        assert_eq!(
            settings.list("adminEmails"),
            ["a@example.org", "b@example.org"]
        );
        assert_eq!(reset(&c, "smtpPort"), Ok(true));
        assert_eq!(reset(&c, "smtpPort"), Ok(false));
        let settings = Settings::load(&c, Some(&KEY)).unwrap();
        assert_eq!(settings.number("smtpPort"), 587.0);
    }

    #[test]
    fn bodies_and_names_are_answered_as_node_does() {
        let data = cases();
        for case in data["others"].as_array().unwrap() {
            let world = World::new(0);
            let large = case["large"].as_u64().map(|n| "x".repeat(n as usize));
            let body = large.unwrap_or_else(|| case["body"].as_str().unwrap().to_string());
            let (method, url) = (
                case["method"].as_str().unwrap(),
                case["url"].as_str().unwrap(),
            );
            // The recorded one was that long without its JSON around it.
            let body = if case["large"].is_u64() {
                json!({ "value": body }).to_string()
            } else {
                body
            };
            let said = world.ask(&admin(None), method, url, &body);
            assert_eq!(said.status, case["status"], "{url} {body:.40}");
            assert_eq!(
                said.json,
                case["text"].as_str().unwrap(),
                "{url} {body:.40}"
            );
            assert!(said.after.is_empty());
        }
    }

    #[test]
    fn a_second_save_keeps_when_it_was_first_made() {
        let data = cases();
        let before = data["twice"]["before"].as_str().unwrap();
        let world = World::new(data["now"].as_u64().unwrap());
        world.run(&format!(
            "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:backupKeep', '{{\"v\":3}}', '{before}', '{before}')"
        ));
        world.save("backupKeep", &json!(9));
        world.save("backupFolder", &json!("/backups"));
        let c = world.db.lock().unwrap();
        for row in data["twice"]["rows"].as_array().unwrap() {
            let sql = "SELECT value, createdAt, updatedAt FROM system_config WHERE key = ?1";
            let stored: [String; 3] = c
                .query_row(sql, [row["key"].as_str().unwrap()], |r| {
                    Ok([r.get(0)?, r.get(1)?, r.get(2)?])
                })
                .unwrap();
            let node = ["value", "createdAt", "updatedAt"].map(|name| row[name].as_str().unwrap());
            assert_eq!(stored, node);
        }
    }

    #[test]
    fn a_change_is_told_by_name_and_its_secret_stays() {
        let world = World::new(0);
        world.run("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.org', 'admin', 1, '', '')");
        let secret = "an-invented-value-typed-in";
        let body = json!({ "value": secret }).to_string();
        let path = "/api/admin/settings/tmdbToken";
        for (method, body, detail) in [
            ("PUT", body.as_str(), "tmdbToken saved"),
            ("DELETE", "", "tmdbToken reset"),
        ] {
            let said = world.ask(&admin(Some(1)), method, path, body);
            assert_eq!(said.status, 200);
            assert!(!said.json.contains(secret));
            assert_eq!(said.json.contains("••••d-in"), method == "PUT");
            let [After::Setting(name), After::Event(event)] = &said.after[..] else {
                panic!("a setting and an event follow");
            };
            assert_eq!(name, "tmdbToken");
            assert_eq!(event.kind, "setting_changed");
            assert_eq!(event.detail.as_deref(), Some(detail));
            assert_eq!(event.path.as_deref(), Some(path));
            assert_eq!((event.user_id, event.ip.as_str()), (Some(1), "192.168.1.2"));
        }
        // No longer an admin: nothing is answered, nothing stored.
        world.run("UPDATE users SET role = 'user'");
        let said = world.ask(&admin(Some(1)), "PUT", path, &body);
        assert_eq!((said.status, said.after.len()), (403, 0));
        for url in [
            "/api/admin/settings",
            "/api/admin/jobs",
            "/api/admin/setup-guide",
        ] {
            assert_eq!(world.ask(&admin(Some(1)), "GET", url, "").status, 403);
        }
        let c = world.db.lock().unwrap();
        let rows: i64 = c
            .query_row("SELECT COUNT(*) FROM system_config", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    /// Every step here is in test/setting-secrets.test.ts too.
    #[test]
    fn a_secret_goes_only_to_the_address_it_was_entered_for() {
        let c = database();
        let nothing = |_: &str| -> Option<String> { None };
        let own = |name: &str| worth(&c, &KEY, &nothing, &[name], true).unwrap().remove(0);
        let put = |name: &str, value: Json| {
            alter(
                &c,
                &KEY,
                &nothing,
                name,
                Some(&json!({ "value": value })),
                0,
            )
            .unwrap()
        };
        let again = Some("Enter the API key again for the new address.");
        assert_eq!(put("jellyfinUrl", json!("http://one.invalid")), None);
        assert_eq!(put("jellyfinApiKey", json!("an invented value")), None);
        for (to, told) in [
            ("http://one.invalid", None),
            ("http://ONE.invalid:80/films/", None),
            ("https://one.invalid", None),
            ("http://one.invalid", again),
            ("http://one.invalid:8096", again),
            ("https://one.invalid:8096", None),
            ("https://one.invalid:8920", again),
            ("https://two.invalid:8920", again),
            ("", again),
        ] {
            assert_eq!(put("jellyfinUrl", json!(to)), told, "{to}");
            assert_eq!(own("jellyfinApiKey").is_empty(), told.is_some(), "{to}");
            save(&c, &KEY, "jellyfinApiKey", &json!("an invented value"), 0).unwrap();
        }
        // The new one comes along.
        let both = json!({ "value": "http://three.invalid", "secret": "another one" });
        let told = alter(&c, &KEY, &nothing, "jellyfinUrl", Some(&both), 0).unwrap();
        assert_eq!(
            (told, own("jellyfinApiKey").as_str()),
            (None, "another one")
        );
        // Refused: nothing is emptied. Reset: the address is another one.
        let odd = json!({ "value": "ftp://four.invalid" });
        assert!(alter(&c, &KEY, &nothing, "jellyfinUrl", Some(&odd), 0).is_err());
        assert_eq!(own("jellyfinApiKey"), "another one");
        assert_eq!(alter(&c, &KEY, &nothing, "jellyfinUrl", None, 0), Ok(again));
        assert_eq!(own("jellyfinApiKey"), "");
        // Nothing to empty, nothing to say.
        assert_eq!(put("jellyfinUrl", json!("http://five.invalid")), None);

        let again = Some("Enter the password again for the new address.");
        put("smtpHost", json!("mail.invalid"));
        for (name, value, told) in [
            ("smtpHost", json!(" Mail.invalid "), None),
            ("smtpPort", json!("587"), None),
            ("smtpUser", json!("anna"), None),
            ("smtpPort", json!(2525), again),
            ("smtpHost", json!("other.invalid"), again),
        ] {
            save(&c, &KEY, "smtpPass", &json!("an invented value"), 0).unwrap();
            assert_eq!(put(name, value), told, "{name}");
            assert_eq!(own("smtpPass").is_empty(), told.is_some(), "{name}");
        }
    }

    #[test]
    fn the_environments_secret_stays_with_its_address() {
        let c = database();
        let env = |name: &str| {
            let set = [
                ("SMTP_HOST", "mail.invalid"),
                ("SMTP_PASS", "an invented value"),
            ];
            let found = set.iter().find(|(own, _)| *own == name);
            found.map(|(_, value)| value.to_string())
        };
        let own = || {
            worth(&c, &KEY, &env, &["smtpPass"], true)
                .unwrap()
                .remove(0)
        };
        let ask = |name: &str, body: Option<Json>| alter(&c, &KEY, &env, name, body.as_ref(), 0);
        let again = Some("Enter the password again for the new address.");
        let other = json!({ "value": "other.invalid" });
        assert_eq!(ask("smtpHost", Some(other)), Ok(again));
        assert_eq!(own(), "");
        // Forgetting the empty one does not bring it back for the other address.
        assert_eq!(ask("smtpPass", None), Ok(again));
        assert_eq!(own(), "");
        assert_eq!(ask("smtpHost", None), Ok(None));
        assert_eq!(ask("smtpPass", None), Ok(None));
        assert_eq!(own(), "an invented value");
    }

    #[test]
    fn the_answer_says_that_a_secret_was_emptied() {
        let world = World::new(0);
        world.save("jellyfinUrl", &json!("http://one.invalid"));
        world.save("jellyfinApiKey", &json!("an invented value"));
        let path = "/api/admin/settings/jellyfinUrl";
        let body = r#"{"value":"http://two.invalid"}"#;
        let said = world.ask(&admin(None), "PUT", path, body);
        let page: Json = serde_json::from_str(&said.json).unwrap();
        assert_eq!(
            page["notice"],
            "Enter the API key again for the new address."
        );
        let all = page["settings"].as_array().unwrap();
        let secret = all.iter().find(|s| s["key"] == "jellyfinApiKey").unwrap();
        assert_eq!(secret["isSet"], false);
        let [After::Setting(name), After::Event(event)] = &said.after[..] else {
            panic!("a setting and an event follow");
        };
        assert_eq!(name, "jellyfinUrl");
        let detail = "jellyfinUrl saved, its secret emptied";
        assert_eq!(event.detail.as_deref(), Some(detail));
        let said = world.ask(&admin(None), "PUT", path, body);
        assert!(!said.json.contains("\"notice\""));
    }

    #[test]
    fn a_range_with_strangers_in_it_is_no_proxy() {
        for wide in [
            "0.0.0.0/0",
            "::/0",
            "128.0.0.0/1",
            "10.0.0.5, 8.0.0.0/7",
            "2000::/3",
        ] {
            assert!(!are_proxies(wide), "{wide}");
        }
        for fine in [
            "10.0.0.0/8",
            "172.16.0.0/12, 192.168.0.0/16",
            "private",
            "203.0.113.4/32",
            "",
        ] {
            assert!(are_proxies(fine), "{fine}");
        }
        assert_eq!(masked("seven77"), DOTS);
        assert_eq!(masked("eight888"), "••••t888");
    }

    #[test]
    fn the_environment_keeps_the_trusted_proxies() {
        let c = database();
        save(&c, &KEY, "trustedProxies", &json!("10.0.0.9"), 0).unwrap();
        let outside = |name: &str| (name == "TRUSTED_PROXIES").then(|| "private".to_string());
        let page = read(&c, &KEY, &outside).unwrap();
        let proxies = page.iter().find(|s| s.def.key == "trustedProxies").unwrap();
        assert_eq!(
            (proxies.source, proxies.value.as_str()),
            ("environment", "\"private\"")
        );
    }

    #[test]
    fn an_address_is_shown_without_its_sign_in() {
        for (address, shown) in [
            ("http://192.168.1.10:8096", "http://192.168.1.10:8096"),
            (
                "https://play.example.org/a@b",
                "https://play.example.org/a@b",
            ),
            (
                "http://name:word@play.example.org/a",
                "http://••••@play.example.org/a",
            ),
            (
                "http://name@play.example.org",
                "http://••••@play.example.org",
            ),
            ("http://name:w@rd@play.example.org", "••••"),
            ("http://name:w/rd@play.example.org", "••••"),
            ("name:word@play.example.org", "••••"),
        ] {
            assert_eq!(without_sign_in(address), shown);
        }
        // A secret that does not open (another key) counts as not saved, and shows nothing.
        let c = database();
        save(&c, &[1; 32], "smtpPass", &json!("an invented value"), 0).unwrap();
        let page = read(&c, &KEY, &|_| None).unwrap();
        let password = page.iter().find(|s| s.def.key == "smtpPass").unwrap();
        assert_eq!(
            (password.source, password.value.as_str()),
            ("default", "\"\"")
        );
    }

    #[test]
    fn the_test_mail_goes_to_an_address() {
        let data = cases();
        for case in data["mails"].as_array().unwrap() {
            let world = World::new(0);
            if !case["adminEmail"].is_null() {
                world.save("adminEmail", &case["adminEmail"]);
            }
            let body = json!({ "to": case["to"] }).to_string();
            let url = "/api/admin/settings/test-email";
            let said = world.ask(&admin(None), "POST", url, &body);
            if case["status"] == 200 {
                // Its address was taken; there is no mail server.
                assert_eq!(said.status, 502, "{body}");
                assert!(said.json.contains("fill in the SMTP host"), "{}", said.json);
            } else {
                assert_eq!(said.json, case["text"].as_str().unwrap(), "{body}");
            }
        }
    }

    #[test]
    fn the_guide_is_nodes() {
        let data = cases();
        for case in data["guides"].as_array().unwrap() {
            let world = World::new(0);
            for sql in case["sql"].as_array().unwrap() {
                world.run(sql.as_str().unwrap());
            }
            for (name, value) in case["saved"].as_object().unwrap() {
                world.save(name, value);
            }
            let url = "/api/admin/setup-guide";
            for step in case["steps"].as_array().unwrap() {
                if let Some(body) = step["body"].as_str() {
                    let said = world.ask(&admin(None), "PUT", url, body);
                    assert_eq!(said.json, step["put"].as_str().unwrap());
                    assert!(matches!(&said.after[..], [After::Event(_)]));
                }
                let said = world.ask(&admin(None), "GET", url, "");
                assert_eq!(
                    said.json,
                    step["text"].as_str().unwrap(),
                    "{}",
                    case["name"]
                );
            }
        }
    }

    fn some_jobs() -> Arc<Jobs> {
        let env = crate::jobs::Env {
            database: "nowhere.db".into(),
            plan: Box::new(crate::jobs::Plan::default),
            fetch: Box::new(|_| crate::poster_prefill::Fetched::Nothing),
            repair: Box::new(|_| Err("none".into())),
            imdb: Box::new(|_| Err("none".into())),
            imdb_here: false,
            titles: None,
        };
        Jobs::with_zone(env, Zone::utc())
    }

    #[test]
    fn jobs_of_both_programs_are_one_list() {
        let mut world = World::new(0);
        world.jobs = Some(some_jobs());
        let node = ["sports", "people", "something-new", "imdb-titles"];
        world.node = Some(Fake(Some(
            node.iter().map(|name| json!({ "name": name })).collect(),
        )));
        let names = |said: &Said| -> Vec<String> {
            let said: Json = serde_json::from_str(&said.json).unwrap();
            let items = said["items"].as_array().unwrap();
            items.iter().map(|job| as_text(&job["name"])).collect()
        };
        let who = admin(None);
        let all = names(&world.ask(&who, "GET", "/api/admin/jobs", ""));
        assert_eq!(
            all,
            [
                "backup",
                "integrity",
                "image-cache",
                "poster-prefill",
                "people",
                "sports",
                "imdb-titles",
                "page-cache",
                "something-new"
            ]
        );
        let failed =
            json!({ "name": "sports", "lastError": "GET http://a.invalid/x?token=invented" });
        let said = in_order(vec![failed], Vec::new());
        assert_eq!(said[0]["lastError"], "GET http://a.invalid/…");
        assert!(said[0].get("lastResult").is_none());
        let run = |world: &World, name: &str| {
            world.ask(&who, "POST", &format!("/api/admin/jobs/{name}/run"), "")
        };
        // Ours: once, then it waits already. Node's: as Node says.
        for (name, is_started) in [
            ("backup", true),
            ("backup", false),
            ("sports", true),
            ("people", false),
        ] {
            let said = run(&world, name);
            let started = format!("\"started\":{is_started}");
            assert!(said.json.contains(&started), "{name}: {}", said.json);
            assert_eq!(names(&said).len(), 9);
        }
        let said = run(&world, "nothing");
        assert_eq!(
            (said.status, said.json.as_str()),
            (404, r#"{"error":"Unknown job"}"#)
        );
        // Node does not answer: no half list, but ours still starts.
        world.node = Some(Fake(None));
        assert_eq!(world.ask(&who, "GET", "/api/admin/jobs", "").status, 503);
        assert_eq!(run(&world, "sports").status, 503);
        assert_eq!(run(&world, "integrity").status, 200);
        // No Node any more.
        world.node = None;
        let all = names(&world.ask(&who, "GET", "/api/admin/jobs", ""));
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn numbers_are_javascripts() {
        for (text, n) in [
            ("", 0.0),
            (" 12.5 ", 12.5),
            ("0X1f", 31.0),
            ("0o17", 15.0),
            (".5", 0.5),
            ("5.", 5.0),
            ("-3e2", -300.0),
        ] {
            assert_eq!(number_of(text), n, "{text}");
        }
        for text in [
            "abc", "inf", "nan", "infinity", "1_0", "0x", "0xg", "0b2", "-0x1", "1 2", ".", "e5",
        ] {
            assert!(number_of(text).is_nan(), "{text}");
        }
        assert_eq!(number_of("-Infinity"), f64::NEG_INFINITY);
        for (n, text) in [
            (-0.0, "0"),
            (1e21, "1e+21"),
            (1.5e300, "1.5e+300"),
            (1e-7, "1e-7"),
            (-2.5e-9, "-2.5e-9"),
            (0.1, "0.1"),
            (1e20, "100000000000000000000"),
        ] {
            assert_eq!(number_text(n), text);
        }
    }
}
