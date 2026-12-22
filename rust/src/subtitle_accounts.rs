//! A viewer's own subtitle accounts (routes/account/user.ts: /api/user/opensubtitles, /subdl): the
//! OpenSubtitles login and API key, and the SubDL key. Each is tried at its site before it is kept, and
//! kept encrypted (crypto.rs) in four columns of `users`, the only ones written here.
//!
//! - **A key or a password is never in an answer, a log line or an error.** An answer says whether one is
//!   set. What is asked of a site (`SiteAsk`) holds them, so it has no Debug.
//! - The server's own keys stay in Node, which says only whether there are any: a login that needs the
//!   server's key is Node's to try.
//! - A site that gives no answer at all leaves the request to Node, before anything is written. A site
//!   that answered is not asked again.

use crate::api::{error, object};
use crate::auth::{Outcome, reply};
use crate::js_json::{JsObject, falsy};
use crate::secret::Secret;
use crate::settings::{js_string, js_trim};
use crate::time::sequelize_date;
use hyper::{Method, StatusCode};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::future::Future;
use std::time::Duration;

const OPEN_SUBTITLES: &str = "https://api.opensubtitles.com/api/v1";
const SUBDL: &str = "https://api.subdl.com/api/v1/subtitles";
/// As Node waits for either site.
const LIMIT: Duration = Duration::from_secs(8);
const MAX_ANSWER: usize = 1024 * 1024;
/// What this server calls itself: OpenSubtitles wants the app's name, not a browser's.
const AGENT: &str = "PortalCast v1";
const NO_KEY: &str = "No OpenSubtitles API key: add your own key (free at opensubtitles.com/consumers) or ask the admin to set one";

/// Whether the server has keys of its own (content/subtitleKeys.ts serverSubtitleKeys).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ServerKeys {
    pub open_subtitles: bool,
    pub subdl: bool,
}

/// One request to a subtitle site.
pub struct SiteAsk {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<String>,
}

/// The subtitle sites; other ones in tests.
pub trait Sites: Send + Sync {
    /// The status and the body; None: no answer (or a redirect, which Node follows).
    fn ask(&self, ask: SiteAsk) -> impl Future<Output = Option<(u16, Vec<u8>)>> + Send;
}

pub struct Internet;

impl Sites for Internet {
    async fn ask(&self, ask: SiteAsk) -> Option<(u16, Vec<u8>)> {
        // Behind an outbound proxy, or with certificates of its own, Node knows the way.
        if !crate::upstream::environment_is_direct() {
            return None;
        }
        let headers: Vec<(&str, &str)> = ask.headers.iter().map(|(k, v)| (*k, &**v)).collect();
        let (url, body) = (&ask.url, ask.body);
        crate::http_out::request(url, ask.method, &headers, body, LIMIT, MAX_ANSWER)
            .await
            .ok()
            .map(|answer| (answer.status, answer.body.to_vec()))
    }
}

/// A row of `users`, as far as it is used here.
struct Row {
    username: Option<String>,
    has_password: bool,
    open_subtitles_key: Option<String>,
    has_subdl_key: bool,
    has_empty: bool,
}

/// Some(None): no such user. None: a value Node does not write.
fn row_of(conn: &Connection, user: i64) -> Option<Option<Row>> {
    let row = conn
        .query_row(
            "SELECT openSubtitlesUsername, openSubtitlesPasswordEnc, openSubtitlesApiKeyEnc, subdlApiKeyEnc \
             FROM users WHERE id = ?1",
            [user],
            |r| Ok([r.get::<_, Sql>(0)?, r.get(1)?, r.get(2)?, r.get(3)?]),
        )
        .optional()
        .ok()?;
    let Some(row) = row else {
        return Some(None);
    };
    let mut has_empty = false;
    let mut text = |value: Sql| match value {
        Sql::Null => Some(None),
        // JavaScript takes an empty text for none.
        Sql::Text(t) if t.is_empty() => {
            has_empty = true;
            Some(None)
        }
        Sql::Text(t) => Some(Some(t)),
        _ => None,
    };
    let [username, password, key, subdl] = row;
    let (username, password) = (text(username)?, text(password)?);
    let (open_subtitles_key, subdl) = (text(key)?, text(subdl)?);
    Some(Some(Row {
        username,
        has_password: password.is_some(),
        open_subtitles_key,
        has_subdl_key: subdl.is_some(),
        has_empty,
    }))
}

fn done() -> Outcome {
    reply(StatusCode::OK, r#"{"success":true}"#.into())
}

fn refused(message: &str) -> Outcome {
    reply(StatusCode::BAD_REQUEST, error(message))
}

fn no_user() -> Outcome {
    reply(StatusCode::NOT_FOUND, error("User not found"))
}

/// GET /api/user/opensubtitles.
pub fn status(conn: &Connection, user: i64, server: ServerKeys) -> Option<Outcome> {
    let Some(row) = row_of(conn, user)? else {
        return Some(no_user());
    };
    let subdl = serde_json::json!({
        "hasOwnApiKey": row.has_subdl_key,
        "serverHasApiKey": server.subdl,
    });
    let json = object(&[
        ("linked", Some(row.username.is_some().into())),
        ("username", Some(row.username.into())),
        (
            "hasOwnApiKey",
            Some(row.open_subtitles_key.is_some().into()),
        ),
        ("serverHasApiKey", Some(server.open_subtitles.into())),
        ("subdl", Some(subdl)),
    ]);
    Some(reply(StatusCode::OK, json))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Account {
    OpenSubtitles,
    Subdl,
}

/// DELETE of either: whether there was such a user comes with the answer. A user who had nothing keeps
/// their `updatedAt`, as Sequelize leaves a row alone when nothing changed.
pub fn remove(
    conn: &Connection,
    user: i64,
    account: Account,
    now_ms: u64,
) -> Option<(Outcome, bool)> {
    let Some(row) = row_of(conn, user)? else {
        return Some((no_user(), false));
    };
    if row.has_empty {
        return None;
    }
    let (had, sql) = match account {
        Account::OpenSubtitles => (
            row.username.is_some() || row.has_password || row.open_subtitles_key.is_some(),
            "UPDATE users SET openSubtitlesUsername = NULL, openSubtitlesPasswordEnc = NULL, \
             openSubtitlesApiKeyEnc = NULL, updatedAt = ?1 WHERE id = ?2",
        ),
        Account::Subdl => (
            row.has_subdl_key,
            "UPDATE users SET subdlApiKeyEnc = NULL, updatedAt = ?1 WHERE id = ?2",
        ),
    };
    if had {
        conn.execute(sql, params![sequelize_date(now_ms), user])
            .ok()?;
    }
    Some((done(), true))
}

/// What a viewer wants kept, once its form is right.
pub enum Wanted {
    OpenSubtitles {
        login: Option<(String, String)>,
        key: Option<String>,
    },
    Subdl(String),
}

/// What comes before a site is asked.
pub enum Step {
    /// Answered already.
    Done(Outcome),
    Ask(SiteAsk),
}

/// Text that goes in a header or a query as it is.
fn is_plain_key(key: &str) -> bool {
    key.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
}

/// A member that is a text; "" for one JavaScript takes for none.
fn text_of(body: &JsObject, name: &str) -> Option<String> {
    match body.get(name) {
        Some(value) if value.starts_with('"') => serde_json::from_str(value).ok(),
        Some(value) if !falsy(value) => None,
        _ => Some(String::new()),
    }
}

fn length(key: &str) -> usize {
    key.encode_utf16().count()
}

/// The body of a PUT: what to keep, or what is wrong with it. None: left to Node.
pub fn read(account: Account, body: &JsObject) -> Option<Result<Wanted, Outcome>> {
    if account == Account::Subdl {
        let key = match body.get("apiKey") {
            None | Some("null") => String::new(),
            Some(value) if value.starts_with('"') => serde_json::from_str(value).ok()?,
            Some(_) => return None,
        };
        let key = js_trim(&key);
        if !(8..=128).contains(&length(key)) {
            return Some(Err(refused("That does not look like a SubDL API key")));
        }
        return is_plain_key(key).then(|| Ok(Wanted::Subdl(key.into())));
    }
    // A key that is not a text counts as none.
    let key = match body.get("apiKey") {
        Some(value) if value.starts_with('"') => serde_json::from_str::<String>(value).ok()?,
        _ => String::new(),
    };
    let key = js_trim(&key);
    if !key.is_empty() && !(16..=128).contains(&length(key)) {
        return Some(Err(refused(
            "That does not look like an OpenSubtitles API key",
        )));
    }
    let (username, password) = (text_of(body, "username")?, text_of(body, "password")?);
    if username.is_empty() != password.is_empty() {
        return Some(Err(refused("Enter both username and password")));
    }
    if username.is_empty() && key.is_empty() {
        return Some(Err(refused("Nothing to save")));
    }
    if !is_plain_key(key) {
        return None;
    }
    Some(Ok(Wanted::OpenSubtitles {
        login: (!username.is_empty()).then_some((username, password)),
        key: (!key.is_empty()).then(|| key.into()),
    }))
}

fn open_subtitles(method: Method, path: &str, key: String, body: Option<String>) -> SiteAsk {
    let headers = vec![
        ("Api-Key", key),
        ("Content-Type", "application/json".into()),
        // Anything else there and OpenSubtitles answers a login with an error page (opensubtitles.ts).
        ("Accept", "application/json".into()),
        ("User-Agent", AGENT.into()),
    ];
    SiteAsk {
        method,
        url: format!("{OPEN_SUBTITLES}{path}"),
        headers,
        body,
    }
}

/// The question for the site. Err: why it is left to Node.
pub fn question(
    conn: &Connection,
    user: i64,
    wanted: &Wanted,
    secret: &Secret,
    server: ServerKeys,
) -> Result<Step, &'static str> {
    let (login, key) = match wanted {
        Wanted::Subdl(key) => {
            // The user is looked up after the answer, as Node does.
            return Ok(Step::Ask(SiteAsk {
                method: Method::GET,
                url: format!(
                    "{SUBDL}?api_key={key}&film_name=Inception&type=movie&languages=EN&subs_per_page=1"
                ),
                headers: vec![
                    ("Accept", "application/json".into()),
                    // As Node's client calls itself there.
                    ("User-Agent", crate::stream_playlist::AXIOS.into()),
                ],
                body: None,
            }));
        }
        Wanted::OpenSubtitles { login, key } => (login, key),
    };
    let Some(row) = row_of(conn, user).ok_or("odd_value")? else {
        return Ok(Step::Done(no_user()));
    };
    let Some((username, password)) = login else {
        let key = key.clone().ok_or("odd_value")?;
        let ask = open_subtitles(Method::GET, "/infos/formats", key, None);
        return Ok(Step::Ask(ask));
    };
    let key = match (key, &row.open_subtitles_key) {
        (Some(key), _) => key.clone(),
        (None, Some(kept)) => crate::crypto::decrypt(&secret.encryption_key(), kept)
            .filter(|key| !key.is_empty() && is_plain_key(key))
            .ok_or("server_key")?,
        (None, None) if server.open_subtitles => return Err("server_key"),
        (None, None) => return Ok(Step::Done(refused(NO_KEY))),
    };
    let body = object(&[
        ("username", Some(username.as_str().into())),
        ("password", Some(password.as_str().into())),
    ]);
    let ask = open_subtitles(Method::POST, "/login", key, Some(body));
    Ok(Step::Ask(ask))
}

/// What the site's answer means: None, it took what it was given; else what the viewer is told.
pub fn refusal(wanted: &Wanted, status: u16, body: &[u8]) -> Option<Outcome> {
    let is_refused = matches!(status, 401 | 403);
    let data: Option<Value> = serde_json::from_slice(body).ok();
    let of = |name: &str| data.as_ref().and_then(|data| data.get(name));
    match wanted {
        Wanted::Subdl(_) => {
            let says_key = || {
                let error = of("error").filter(|e| !e.is_null()).map(js_string);
                error.is_some_and(|e| e.to_ascii_lowercase().contains("key"))
            };
            let is_bad = is_refused || (of("status") == Some(&Value::Bool(false)) && says_key());
            is_bad.then(|| refused("SubDL rejected that API key"))
        }
        Wanted::OpenSubtitles { login: None, .. } => {
            is_refused.then(|| refused("OpenSubtitles rejected that API key"))
        }
        Wanted::OpenSubtitles { login: Some(_), .. } => {
            let is_in =
                (200..300).contains(&status) && of("token").is_some_and(crate::auth::truthy);
            (!is_in).then(|| refused("OpenSubtitles login failed — check username/password"))
        }
    }
}

/// Keeps what the site took; whether there was such a user comes with the answer.
pub fn store(
    conn: &Connection,
    user: i64,
    wanted: &Wanted,
    secret: &Secret,
    now_ms: u64,
) -> Option<(Outcome, bool)> {
    let seal = |text: &String| crate::crypto::encrypt(&secret.encryption_key(), text);
    let now = sequelize_date(now_ms);
    match wanted {
        Wanted::Subdl(key) => {
            let changed = conn
                .execute(
                    "UPDATE users SET subdlApiKeyEnc = ?1, updatedAt = ?2 WHERE id = ?3",
                    params![seal(key), now, user],
                )
                .ok()?;
            if changed == 0 {
                return Some((no_user(), false));
            }
        }
        Wanted::OpenSubtitles { login, key } => {
            let (username, password) = login.as_ref().map(|(u, p)| (u, seal(p))).unzip();
            // What was not given stays as it is.
            conn.execute(
                "UPDATE users SET openSubtitlesUsername = COALESCE(?1, openSubtitlesUsername), \
                 openSubtitlesPasswordEnc = COALESCE(?2, openSubtitlesPasswordEnc), \
                 openSubtitlesApiKeyEnc = COALESCE(?3, openSubtitlesApiKeyEnc), updatedAt = ?4 WHERE id = ?5",
                params![username, password, key.as_ref().map(seal), now, user],
            )
            .ok()?;
        }
    }
    Some((done(), true))
}
