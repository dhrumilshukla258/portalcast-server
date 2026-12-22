//! What a signed-in viewer changes (src/routes/account/user.ts): positions, "watched", "Not
//! interested", preferences and clearing the history. rust/tests/cases/viewer-writes.json is
//! recorded from Node's routes: the answers, the rows and the Home versions after each.
//!
//! A request is one transaction, so a viewer's changes are all there or none are, and two
//! writers of one row (Node still writes, for what is left to it) follow each other. The writes have
//! a connection of their own, used by one request at a time: the shared one serves the sign-in gate,
//! and a write can wait seconds while Node holds the database. Requests wait for their turn without a
//! thread, so writes never use more than one of the few threads for blocking work.
//!
//! Left to Node (None), always before anything is written: a body hapi or JavaScript reads in a
//! way this cannot repeat exactly, a chosen list of leagues (content/sports.ts knows them), and
//! stored rows or preferences of an unexpected form.

use crate::auth::{Outcome, reply};
use crate::home_version::HomeCounters;
use crate::js_json::{JsObject, falsy, restringify};
use crate::left_to_node::{watched, why};
use crate::secret::Secret;
use crate::settings::js_trim;
use crate::viewer::{ProgressRow, is_content_id, progress_row, recent_progress, sequelize_text};
use bytes::Bytes;
use hyper::{Method, StatusCode};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// hapi's limit for a body; a larger one is Node's to refuse.
pub const MAX_BODY: usize = 1024 * 1024;
/// More members than any app sends: a check for repeated names takes the square of them.
const MAX_COLONS: usize = 10_000;
/// How long a request waits for its turn before it is left to Node.
const TURN: Duration = Duration::from_secs(5);
/// How long an answer waits for Node to hear of the write, so that a request Node answers next
/// already knows it. Node hears of it later all the same.
const NODE_KNOWS: Duration = Duration::from_millis(300);
/// viewers.ts MONTH_MS: the window "Popular on this server" counts.
const MONTH_MS: i64 = 30 * 86_400_000;
/// viewers.ts MAX_ALSO_WATCHED.
const MAX_ALSO_WATCHED: usize = 2000;
/// notInterested.ts MAX_HIDDEN.
const MAX_HIDDEN: usize = 1000;
/// user.ts ALLOWED_PREF_KEYS, in its order: new keys are stored in it.
const PREFERENCE_KEYS: [&str; 14] = [
    "preferredContentType",
    "favorites",
    "recentChannels",
    "videoFitMode",
    "lastSelectedCategory",
    "lastSelectedCategoryTitle",
    "lastSelectedTvGroup",
    "lastSelectedTvChannel",
    "recentCategories",
    "pinnedCategories",
    "categoryOrder",
    "recentSearches",
    "sportsLeagues",
    "theme",
];
/// user.ts USER_THEMES, as JSON.
const THEMES: [&str; 3] = ["\"classic\"", "\"minimal\"", "\"console\""];

#[derive(Clone, Debug, PartialEq)]
pub enum Asked {
    Save,
    Remove(String),
    Clear,
    MarkWatched(String),
    MarkNotWatched(String),
    /// GET /api/user/hidden.
    Hidden,
    Hide(String),
    Show(String),
    Preferences,
    /// One of the title routes with something that is not a title's id.
    NotATitle,
}

/// A path segment as hapi gives it to the route. None: one the address parser changes or refuses.
fn segment(raw: &str) -> Option<String> {
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'/' | b'\\' => return None,
            b'%' => {
                let digits = [bytes.next()?, bytes.next()?];
                if !digits.iter().all(u8::is_ascii_hexdigit) {
                    return None;
                }
                u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
            }
            b if b.is_ascii_graphic() => b,
            _ => return None,
        });
    }
    let text = String::from_utf8(out).ok()?;
    (!matches!(text.as_str(), "" | "." | "..") && !text.contains('\0')).then_some(text)
}

impl Asked {
    /// The request, when it is one of these. The routes take no query.
    pub fn read(method: &Method, path: &str, query: Option<&str>) -> Option<Asked> {
        if query.is_some() {
            return None;
        }
        let rest = path.strip_prefix("/api/user/")?;
        let title = |raw: &str, make: fn(String) -> Asked| {
            let id = segment(raw)?;
            Some(if is_content_id(&id) {
                make(id)
            } else {
                Asked::NotATitle
            })
        };
        match (method.as_str(), rest.split_once('/')) {
            ("PUT", None) if rest == "progress" => Some(Asked::Save),
            ("PUT", None) if rest == "preferences" => Some(Asked::Preferences),
            ("POST", None) if rest == "clear-history" => Some(Asked::Clear),
            ("GET", None) if rest == "hidden" => Some(Asked::Hidden),
            ("DELETE", Some(("progress", id))) => segment(id).map(Asked::Remove),
            ("PUT", Some(("watched", id))) => title(id, Asked::MarkWatched),
            ("DELETE", Some(("watched", id))) => title(id, Asked::MarkNotWatched),
            ("PUT", Some(("hidden", id))) => title(id, Asked::Hide),
            ("DELETE", Some(("hidden", id))) => title(id, Asked::Show),
            _ => None,
        }
    }

    /// Whether the body matters; the other routes take an empty one, or any JSON.
    pub fn takes_body(&self) -> bool {
        matches!(self, Asked::Save | Asked::Preferences)
    }

    /// The route answers `Cache-Control: private, no-store`.
    pub fn no_store(&self) -> bool {
        matches!(self, Asked::Hidden)
    }
}

/// What a request did: its answer and what it moves in the Home version (home_version.rs),
/// counted as viewers.ts counts it.
#[derive(Debug)]
pub struct Written {
    pub outcome: Outcome,
    pub user: i64,
    pub profile: i64,
    /// Changes to this viewer's rows.
    pub own: i64,
    /// Those that change what others see in "Popular on this server".
    pub watched: i64,
    /// Changes to "Not interested".
    pub hidden: i64,
    /// The preferences were saved: the viewer's other open tabs are told.
    pub preferences: bool,
}

// ── JSON as JavaScript holds it ─────────────────────────────────────────────────

/// `JSON.stringify(JSON.parse(text))`, for text any client may have written: strings and
/// numbers are first put in the form `restringify` knows (Kotlin writes 1.0E7, some escape "/").
/// None: not JSON, or a value JavaScript would write in a way this cannot be sure of.
fn as_javascript(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.iter().filter(|b| **b == b':').count() > MAX_COLONS {
        return None;
    }
    let mut plain = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(first) = bytes.get(at) {
        let mut end = at + 1;
        match first {
            b'"' => {
                while *bytes.get(end)? != b'"' {
                    end += if bytes[end] == b'\\' { 2 } else { 1 };
                }
                end += 1;
                let value: String = serde_json::from_str(text.get(at..end)?).ok()?;
                plain.push_str(&serde_json::to_string(&value).ok()?);
            }
            b'-' | b'0'..=b'9' => {
                while matches!(
                    bytes.get(end),
                    Some(b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E')
                ) {
                    end += 1;
                }
                let number = text.get(at..end)?;
                // Its form is checked by serde_json, its value read by the standard library, which
                // always gives the nearest number, as JavaScript does.
                serde_json::from_str::<f64>(number).ok()?;
                let n: f64 = number.parse().ok()?;
                if n == 0.0 {
                    plain.push('0');
                } else if (1e-6..1e21).contains(&n.abs()) {
                    plain.push_str(&n.to_string());
                } else {
                    return None;
                }
            }
            b if b.is_ascii() => plain.push(char::from(*b)),
            _ => return None,
        }
        at = end;
    }
    restringify(&plain)
}

/// A JSON object in a body. hapi refuses `__proto__` anywhere in it.
fn object_of(body: &[u8]) -> Option<JsObject> {
    let text = as_javascript(std::str::from_utf8(body).ok()?)?;
    if text.contains("__proto__") {
        return None;
    }
    JsObject::from_js(&text)
}

/// `!!value`, of a member as written; undefined is false.
fn truthy(value: Option<&str>) -> bool {
    value.is_some_and(|v| !falsy(v))
}

/// `Number(value || 0)`. None: a list, an object, or text that is not a plain number.
fn seconds(value: Option<&str>) -> Option<f64> {
    let Some(value) = value.filter(|v| !falsy(v)) else {
        return Some(0.0);
    };
    if value == "true" {
        return Some(1.0);
    }
    if !value.starts_with('"') {
        return value.parse().ok();
    }
    let text: String = serde_json::from_str(value).ok()?;
    let text = js_trim(&text);
    if text.is_empty() {
        return Some(0.0);
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let plain = match text.split_once('.') {
        Some((whole, part)) => digits(whole) && digits(part),
        None => digits(text),
    };
    plain.then(|| text.parse().ok()).flatten()
}

// ── stream links ────────────────────────────────────────────────────────────────

/// sealedCmd.ts isUpstreamLink: `^\s*(?:ffmpeg\s+|ffrt\s+)?https?://`, any case.
fn is_upstream_link(value: &str) -> bool {
    fn after<'a>(text: &'a str, word: &str) -> Option<&'a str> {
        let head = text.get(..word.len())?;
        head.eq_ignore_ascii_case(word).then(|| &text[word.len()..])
    }
    let text = js_trim(value);
    let link = ["ffmpeg", "ffrt"]
        .iter()
        .find_map(|player| {
            let rest = after(text, player)?;
            let link = js_trim(rest);
            (link.len() < rest.len()).then_some(link)
        })
        .unwrap_or(text);
    after(link, "http://").is_some() || after(link, "https://").is_some()
}

/// A position's `meta` as stored: what the app sent, its stream link sealed (sealedCmd.ts), so no
/// provider address is ever kept where someone could read it.
fn meta_to_store(meta: Option<&str>, secret: &Secret) -> Option<String> {
    let Some(meta) = meta.filter(|m| *m != "null") else {
        return Some("{}".into());
    };
    if !meta.starts_with('{') {
        return Some(meta.into());
    }
    let mut fields = JsObject::from_js(meta)?;
    let link = match fields.get("cmd").filter(|c| c.starts_with('"')) {
        Some(text) => serde_json::from_str::<String>(text).ok()?,
        None => return Some(meta.into()),
    };
    if !is_upstream_link(&link) {
        return Some(meta.into());
    }
    let sealed = crate::crypto::encrypt(&secret.encryption_key(), &link);
    fields.set("cmd", Some(format!("\"sealed:{sealed}\"")));
    Some(fields.to_json())
}

// ── the tables ──────────────────────────────────────────────────────────────────

/// Whose rows, and when.
struct Who {
    user: i64,
    profile: i64,
    now_ms: i64,
}

/// viewers.ts watchedChanged.
fn watched_changed(before: Option<&ProgressRow>, after: &ProgressRow, now_ms: i64) -> Option<bool> {
    let was = match before {
        Some(row) => row.is_watched()?,
        None => false,
    };
    let is = after.is_watched()?;
    Some(was != is || (is && before.is_some_and(|b| b.updated_ms < now_ms - MONTH_MS)))
}

/// The stored row of one title; Some(None) when there is none.
fn row_of(conn: &Connection, who: &Who, media: &str) -> Option<Option<ProgressRow>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT mediaId, progress, completed, meta, updatedAt FROM user_progress \
             WHERE userId = ?1 AND profileId = ?2 AND mediaId = ?3",
        )
        .ok()?;
    let mut rows = stmt.query(params![who.user, who.profile, media]).ok()?;
    match rows.next().ok()? {
        Some(row) => Some(Some(progress_row(row, 0)?)),
        None => Some(None),
    }
}

/// The texts of a list; none for anything else.
fn texts(list: Option<&Value>) -> Vec<String> {
    let list = list.and_then(Value::as_array).into_iter().flatten();
    list.filter_map(|v| v.as_str().map(String::from)).collect()
}

/// viewers.ts isSeriesMeta.
fn is_series(meta: &Value) -> bool {
    meta.get("type").and_then(Value::as_str) == Some("series")
        || meta.get("is_series").and_then(Value::as_f64) == Some(1.0)
}

/// viewers.ts idText: an id in a meta is text or a whole number.
fn id_text(id: Option<&Value>) -> Option<String> {
    const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
    match id? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => n
            .as_f64()
            .filter(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER)
            .map(|n| (n as i64).to_string()),
        _ => None,
    }
}

/// viewers.ts isHandOver: how older web apps finished an episode. Its own row (`itemId`) says
/// "play the next one" (`playbackFileId`), not started.
fn is_hand_over(row: &ProgressRow, meta: &Value) -> bool {
    let next = id_text(meta.get("playbackFileId"));
    let own = Some(row.media_id.as_str());
    is_series(meta)
        && row.progress.unwrap_or(0.0) <= 2.0
        && id_text(meta.get("itemId")).as_deref() == own
        && next.is_some()
        && next.as_deref() != own
}

/// viewers.ts fileOf: the file a row is about (a hand-over row: the finished one).
fn file_of(meta: &Value) -> Option<String> {
    ["itemId", "playbackFileId", "id"]
        .iter()
        .find_map(|key| id_text(meta.get(*key)))
}

/// viewers.ts keepMarks: a "watched" mark outlives a save from an app that does not know of it. A
/// row that was completed (also the older web apps' way), or said `watched`, says so while it is in progress again, and the
/// episodes a show's row names in `alsoWatched` stay. So does `episodeCardId`, which ties the mark to
/// its episode, when the save is about the same file and does not name one. Only removing the row takes them away.
fn keep_marks(before: &ProgressRow, completed: bool, meta: String) -> Option<String> {
    if !meta.starts_with('{') {
        return Some(meta);
    }
    let in_progress = ProgressRow {
        completed: false,
        ..before.clone()
    };
    // Asked only to leave a stored text to Node that JavaScript may read differently.
    in_progress.is_watched()?;
    let had: Option<Value> = before
        .meta
        .as_deref()
        .and_then(|m| serde_json::from_str(m).ok());
    let had = had.unwrap_or(Value::Null);
    let mark = before.completed
        || had.get("watched") == Some(&Value::Bool(true))
        || is_hand_over(before, &had);
    let watched = mark && !completed;
    let card = id_text(had.get("episodeCardId")).filter(|_| mark);
    let mut also = texts(had.get("alsoWatched"));
    if !watched && card.is_none() && also.is_empty() {
        return Some(meta);
    }
    let mut fields = JsObject::from_js(&meta)?;
    if watched {
        fields.set("watched", Some("true".into()));
    }
    if let Some(card) = card {
        let new: Value = serde_json::from_str(&meta).ok()?;
        let file = file_of(&had);
        if id_text(new.get("episodeCardId")).is_none() && file.is_some() && file_of(&new) == file {
            fields.set("episodeCardId", Some(Value::from(card).to_string()));
        }
    }
    if !also.is_empty() {
        let new: Option<Value> = match fields.get("alsoWatched") {
            Some(list) => Some(serde_json::from_str(list).ok()?),
            None => None,
        };
        also.extend(texts(new.as_ref()));
        let mut seen = HashSet::new();
        also.retain(|id| seen.insert(id.clone()));
        also.truncate(MAX_ALSO_WATCHED);
        fields.set("alsoWatched", Some(serde_json::to_string(&also).ok()?));
    }
    Some(fields.to_json())
}

/// viewers.ts saveProgress. `createdAt` stays that of the first save.
fn save_row(
    conn: &Connection,
    who: &Who,
    media: &str,
    progress: f64,
    completed: bool,
    meta: Option<String>,
    written: &mut Written,
) -> Option<()> {
    let before = row_of(conn, who, media)?;
    let meta = match (&before, meta) {
        (Some(before), Some(meta)) => Some(keep_marks(before, completed, meta)?),
        (_, meta) => meta,
    };
    let after = ProgressRow {
        media_id: media.to_string(),
        progress: Some(progress),
        completed,
        updated_ms: who.now_ms,
        meta,
    };
    if watched_changed(before.as_ref(), &after, who.now_ms)? {
        written.watched += 1;
    }
    written.own += 1;
    conn.prepare_cached(
        "INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) \
         ON CONFLICT (userId, profileId, mediaId) DO UPDATE SET progress = excluded.progress, \
         completed = excluded.completed, meta = excluded.meta, updatedAt = excluded.updatedAt",
    )
    .ok()?
    .execute(params![
        who.user,
        who.profile,
        media,
        progress,
        i64::from(completed),
        after.meta,
        sequelize_text(who.now_ms)
    ])
    .ok()?;
    Some(())
}

/// viewers.ts deleteProgress for one title; it counts as a change also when nothing was there.
fn delete_row(conn: &Connection, who: &Who, media: &str, written: &mut Written) -> Option<()> {
    let was = row_of(conn, who, media)?;
    delete_known(conn, who, media, was.as_ref(), written)
}

fn delete_known(
    conn: &Connection,
    who: &Who,
    media: &str,
    was: Option<&ProgressRow>,
    written: &mut Written,
) -> Option<()> {
    if let Some(row) = was
        && row.is_watched()?
    {
        written.watched += 1;
    }
    written.own += 1;
    conn.prepare_cached(
        "DELETE FROM user_progress WHERE userId = ?1 AND profileId = ?2 AND mediaId = ?3",
    )
    .ok()?
    .execute(params![who.user, who.profile, media])
    .ok()?;
    Some(())
}

/// The marker row that says "watched" for a title opened nowhere.
fn marker(id: &str) -> String {
    format!("watched:{id}")
}

fn mark_watched(conn: &Connection, who: &Who, id: &str, written: &mut Written) -> Option<()> {
    for row in recent_progress(conn, who.user, who.profile, usize::MAX)? {
        if row.completed || !row.content_ids()?.iter().any(|x| x == id) {
            continue;
        }
        // user.ts metaObject: the stored text parsed, `{}` when it is none or not JSON. A
        // parsed null is stored as no value.
        let meta = match &row.meta {
            None => "{}".to_string(),
            Some(text) => match as_javascript(text) {
                Some(meta) => meta,
                None if serde_json::from_str::<Value>(text).is_err() => "{}".to_string(),
                None => return None,
            },
        };
        let meta = (meta != "null").then_some(meta);
        let progress = row.progress.unwrap_or(0.0);
        save_row(conn, who, &row.media_id, progress, true, meta, written)?;
    }
    let title = conn
        .query_row(
            "SELECT trimmedName, name FROM content_meta WHERE id = ?1",
            [id],
            |r| Ok([r.get::<_, Option<String>>(0)?, r.get(1)?]),
        )
        .optional()
        .ok()?
        .and_then(|names| names.into_iter().flatten().find(|n| !n.is_empty()));
    let kind = if id.starts_with("series_") {
        "series"
    } else {
        "movie"
    };
    let meta = crate::api::object(&[
        ("catalogId", Some(id.into())),
        ("type", Some(kind.into())),
        ("title", title.map(Value::from)),
        ("markedWatched", Some(true.into())),
    ]);
    save_row(conn, who, &marker(id), 0.0, true, Some(meta), written)
}

/// viewers.ts isOfShow: a row of one of the show's episodes, from an app that did not store
/// `catalogId`. Never by title: two shows can have the same one.
fn is_of_show(row: &ProgressRow, id: &str) -> bool {
    let Some(show) = id.strip_prefix("series_") else {
        return false;
    };
    let meta: Option<Value> = row
        .meta
        .as_deref()
        .and_then(|m| serde_json::from_str(m).ok());
    meta.is_some_and(|m| is_series(&m) && id_text(m.get("mediaId")).as_deref() == Some(show))
}

fn mark_not_watched(conn: &Connection, who: &Who, id: &str, written: &mut Written) -> Option<()> {
    delete_row(conn, who, &marker(id), written)?;
    for row in recent_progress(conn, who.user, who.profile, usize::MAX)? {
        if row.content_ids()?.iter().any(|x| x == id) || is_of_show(&row, id) {
            delete_known(conn, who, &row.media_id, Some(&row), written)?;
        }
    }
    Some(())
}

struct Account {
    active: bool,
    /// `preferences || {}`; None when it is not an object.
    preferences: Option<JsObject>,
}

/// The user's row; Some(None) when there is none. None: preferences this cannot read.
fn account(conn: &Connection, user: i64) -> Option<Option<Account>> {
    let row = conn
        .query_row(
            "SELECT isActive, preferences FROM users WHERE id = ?1",
            [user],
            |r| Ok((r.get::<_, Sql>(0)?, r.get::<_, Sql>(1)?)),
        )
        .optional()
        .ok()?;
    let Some((active, preferences)) = row else {
        return Some(None);
    };
    let text = match preferences {
        Sql::Null => "null".to_string(),
        Sql::Text(text) => as_javascript(&text)?,
        _ => return None,
    };
    Some(Some(Account {
        active: match active {
            Sql::Null => false,
            Sql::Integer(n) => n != 0,
            _ => return None,
        },
        preferences: JsObject::from_js(if falsy(&text) { "{}" } else { &text }),
    }))
}

fn save_preferences(conn: &Connection, who: &Who, preferences: &str) -> Option<()> {
    conn.execute(
        "UPDATE users SET preferences = ?1, updatedAt = ?2 WHERE id = ?3",
        params![preferences, sequelize_text(who.now_ms), who.user],
    )
    .ok()?;
    Some(())
}

/// notInterested.ts listOf.
fn hidden_titles(preferences: &JsObject) -> Option<Vec<String>> {
    let list = match preferences.get("hiddenTitles") {
        Some(text) => serde_json::from_str(text).ok()?,
        None => Value::Null,
    };
    let Value::Array(list) = list else {
        return Some(Vec::new());
    };
    Some(
        list.into_iter()
            .filter_map(|id| match id {
                Value::String(id) => Some(id),
                _ => None,
            })
            .collect(),
    )
}

/// notInterested.ts setNotInterested; gives the list, newest first.
fn set_hidden(
    conn: &Connection,
    who: &Who,
    id: &str,
    hide: bool,
    written: &mut Written,
) -> Option<Vec<String>> {
    let Some(account) = account(conn, who.user)? else {
        return Some(Vec::new());
    };
    let mut preferences = account.preferences?;
    let mut list = hidden_titles(&preferences)?;
    list.retain(|x| x != id);
    if hide {
        list.insert(0, id.to_string());
    }
    list.truncate(MAX_HIDDEN);
    preferences.set("hiddenTitles", Some(serde_json::to_string(&list).ok()?));
    save_preferences(conn, who, &preferences.to_json())?;
    written.hidden += 1;
    Some(list)
}

/// The members of the body this server keeps, in its order.
fn chosen_preferences(body: &JsObject) -> Option<Vec<(&'static str, String)>> {
    let mut chosen = Vec::new();
    for key in PREFERENCE_KEYS {
        let Some(value) = body.get(key) else { continue };
        match key {
            // content/sports.ts cleanLeagueChoice: anything but a list is dropped.
            "sportsLeagues" if value.starts_with('[') => return why("leagues"),
            "sportsLeagues" => continue,
            "theme" if !THEMES.contains(&value) => continue,
            _ => chosen.push((key, value.to_string())),
        }
    }
    Some(chosen)
}

/// Answers the request, changing the tables in one transaction; when it is None nothing changed.
pub fn write(
    conn: &mut Connection,
    asked: &Asked,
    body: &[u8],
    user: i64,
    now_ms: u64,
    secret: &Secret,
) -> Option<Written> {
    let given = if asked.takes_body() {
        Some(object_of(body)?)
    } else {
        // hapi refuses a body that is not JSON, whether or not the route reads it.
        if !body.is_empty() {
            object_of(body)?;
        }
        None
    };
    // Immediate: what is read here is still so when it is written, whoever else writes.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .ok()?;
    let who = Who {
        user,
        // This file's active profile falls back to 1, unlike Home's.
        profile: crate::catalog_groups::active_profile(&tx)?
            .filter(|id| *id != 0)
            .unwrap_or(1),
        now_ms: i64::try_from(now_ms).ok()?,
    };
    let done = |json: &str| reply(StatusCode::OK, json.into());
    let refused = |status, message| reply(status, crate::api::error(message));
    let mut written = Written {
        outcome: done(r#"{"success":true}"#),
        user,
        profile: who.profile,
        own: 0,
        watched: 0,
        hidden: 0,
        preferences: false,
    };
    match asked {
        Asked::NotATitle => {
            written.outcome = refused(StatusCode::BAD_REQUEST, "Not a title id");
        }
        Asked::Save => {
            let given = given?;
            let media = match given.get("mediaId") {
                id if !truthy(id) => None,
                Some(id) if id.starts_with('"') => Some(serde_json::from_str::<String>(id).ok()?),
                Some(id) if id.starts_with(['[', '{']) => return None,
                // A number or true: as JavaScript writes it.
                id => id.map(String::from),
            };
            match media {
                None => {
                    written.outcome = refused(StatusCode::BAD_REQUEST, "Missing mediaId");
                }
                Some(media) if media.contains('\0') => return None,
                Some(media) => save_row(
                    &tx,
                    &who,
                    &media,
                    seconds(given.get("progress"))?,
                    truthy(given.get("completed")),
                    Some(meta_to_store(given.get("meta"), secret)?),
                    &mut written,
                )?,
            }
        }
        Asked::Remove(media) => delete_row(&tx, &who, media, &mut written)?,
        Asked::MarkWatched(id) => mark_watched(&tx, &who, id, &mut written)?,
        Asked::MarkNotWatched(id) => mark_not_watched(&tx, &who, id, &mut written)?,
        Asked::Clear => {
            for row in recent_progress(&tx, user, who.profile, usize::MAX)? {
                if row.is_watched()? {
                    written.watched = 1;
                }
            }
            written.own = 1;
            tx.execute(
                "DELETE FROM user_progress WHERE userId = ?1 AND profileId = ?2",
                [user, who.profile],
            )
            .ok()?;
            if let Some(account) = account(&tx, user)? {
                let mut preferences = account.preferences?;
                preferences.set("recentChannels", Some("[]".into()));
                save_preferences(&tx, &who, &preferences.to_json())?;
                written.preferences = true;
            }
        }
        Asked::Hidden => {
            let list = match account(&tx, user)? {
                Some(account) => hidden_titles(&account.preferences?)?,
                None => Vec::new(),
            };
            let mut seen = HashSet::new();
            let once: Vec<&String> = list.iter().filter(|id| seen.insert(*id)).collect();
            let ids = serde_json::to_string(&once).ok()?;
            written.outcome = done(&format!("{{\"ids\":{ids}}}"));
        }
        Asked::Hide(id) | Asked::Show(id) => {
            let hide = matches!(asked, Asked::Hide(_));
            let list = set_hidden(&tx, &who, id, hide, &mut written)?;
            let ids = serde_json::to_string(&list).ok()?;
            written.outcome = done(&format!("{{\"success\":true,\"ids\":{ids}}}"));
        }
        Asked::Preferences => match account(&tx, user)? {
            Some(account) if account.active => {
                let mut preferences = account.preferences?;
                for (key, value) in chosen_preferences(&given?)? {
                    preferences.set(key, Some(value));
                }
                let json = preferences.to_json();
                save_preferences(&tx, &who, &json)?;
                written.preferences = true;
                written.outcome = done(&format!("{{\"success\":true,\"preferences\":{json}}}"));
            }
            _ => {
                written.outcome = refused(StatusCode::UNAUTHORIZED, "User inactive or not found");
            }
        },
    }
    tx.commit().ok()?;
    Some(written)
}

/// The writes' own connection, and the counters they move.
pub struct Writer {
    path: PathBuf,
    /// One request at a time. Waiting for it takes no thread.
    conn: Arc<tokio::sync::Mutex<Option<Connection>>>,
    counters: Arc<HomeCounters>,
}

impl Writer {
    pub fn new(path: PathBuf, counters: Arc<HomeCounters>) -> Writer {
        Writer {
            path,
            conn: Arc::default(),
            counters,
        }
    }

    /// Answers a viewer's request. Err: left to Node, for this reason, with nothing written. Only
    /// for a stamp that carries `homeParts` (home_version.rs).
    pub async fn answer(
        &self,
        asked: Asked,
        body: Bytes,
        user: i64,
        secret: Secret,
    ) -> Result<Outcome, &'static str> {
        let turn = tokio::time::timeout(TURN, self.conn.clone().lock_owned()).await;
        let Ok(mut held) = turn else {
            return Err("busy");
        };
        let (path, counters) = (self.path.clone(), self.counters.clone());
        // The app may hang up while this runs: what is written is counted in here, not after it.
        let work = tokio::task::spawn_blocking(move || -> Result<(Outcome, u64), &'static str> {
            let (written, reason) = watched(|| {
                if held.is_none() {
                    *held = crate::db::open(&path).ok();
                }
                let conn = (*held).as_mut()?;
                write(conn, &asked, &body, user, crate::time::now_ms(), &secret)
            });
            let written = written.ok_or(reason)?;
            let ticket = counters.apply(&written);
            Ok((written.outcome, ticket))
        });
        let (outcome, ticket) = work.await.map_err(|_| "failed")??;
        self.counters.node_knows(ticket, NODE_KNOWS).await;
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use crate::home_version::HomeParts;
    use rusqlite::types::ValueRef;
    use std::collections::HashMap;

    fn recorded() -> Value {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let text = std::fs::read_to_string(dir.join("viewer-writes.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Rows as the recording holds them: whole numbers without a fraction.
    fn rows(conn: &Connection, sql: &str, user: i64) -> Vec<Value> {
        let mut stmt = conn.prepare(sql).unwrap();
        let names: Vec<String> = stmt.column_names().map(|n| n.to_string()).collect();
        let mut rows = stmt.query([user]).unwrap();
        let mut out = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let mut fields = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                let value = match row.get_ref(i).unwrap() {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => n.into(),
                    ValueRef::Real(f) if f.fract() == 0.0 => (f as i64).into(),
                    ValueRef::Real(f) => f.into(),
                    ValueRef::Text(t) => std::str::from_utf8(t).unwrap().into(),
                    ValueRef::Blob(_) => panic!("a blob"),
                };
                fields.insert(name.clone(), value);
            }
            out.push(Value::Object(fields));
        }
        out
    }

    /// The text with every sealed link opened (each seal is different).
    fn opened(text: &str, secret: &Secret) -> String {
        let mut parts = text.split("sealed:");
        let mut out = parts.next().unwrap().to_string();
        for part in parts {
            let end = part.find('"').unwrap_or(part.len());
            match crate::crypto::decrypt(&secret.encryption_key(), &part[..end]) {
                Some(link) => out.push_str(&format!("<{link}>")),
                None => out.push_str(&format!("sealed:{}", &part[..end])),
            }
            out.push_str(&part[end..]);
        }
        out
    }

    fn with_open_links(rows: &[Value], secret: &Secret) -> Vec<Value> {
        let mut rows = rows.to_vec();
        for row in &mut rows {
            if let Some(meta) = row["meta"].as_str() {
                row["meta"] = opened(meta, secret).into();
            }
        }
        rows
    }

    #[test]
    fn writes_match_node() {
        let data = recorded();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        fill(&conn, &data["tables"]);
        let catalog = data["catalogVersion"].as_str().unwrap();
        // Node's half: what it counted for the requests left to it. This half: the others.
        let counters = HomeCounters::default();
        let mut node = HomeParts::from_json(&data["first"]).unwrap();
        let mut last = data["first"].clone();
        let mut last_own: HashMap<String, i64> = HashMap::new();
        let mut kept: HashMap<(i64, &str), Value> = HashMap::new();
        let (mut answered, mut left) = (0, 0);
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let user = case["user"].as_i64().unwrap();
            for what in ["rows", "account"] {
                if let Some(value) = case.get(what) {
                    kept.insert((user, what), value.clone());
                }
            }
            if let Some(active) = case.get("active") {
                conn.execute(
                    "UPDATE config_profiles SET isActive = (id = ?1)",
                    [active.as_i64().unwrap_or(-1)],
                )
                .unwrap();
            }
            let method: Method = case["method"].as_str().unwrap().parse().unwrap();
            let asked = Asked::read(&method, case["path"].as_str().unwrap(), None);
            let body = case["body"].as_str().unwrap_or("").as_bytes();
            let now = case["now"].as_u64().unwrap();
            let got = asked
                .as_ref()
                .and_then(|a| write(&mut conn, a, body, user, now, &secret));
            let parts = &case["parts"];
            let own: HashMap<String, i64> = parts["own"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, n)| (k.clone(), n.as_i64().unwrap()))
                .collect();
            node.profile = parts["profile"].as_i64();
            // Node's rest of the version starts with the day; the recording's clock moves.
            if let Some((_, others)) = node.rest.split_once('.') {
                node.rest = format!("{}.{others}", now / 86_400_000);
            }
            // Marked as Node's to answer: when it is answered here all the same (an earlier case left
            // an ordinary row), it must be the same answer.
            if case["left"] == true && got.is_none() {
                // On from what Node made of it.
                conn.execute("DELETE FROM user_progress WHERE userId = ?1", [user])
                    .unwrap();
                fill(
                    &conn,
                    &serde_json::json!({ "user_progress": kept[&(user, "rows")] }),
                );
                let account = &kept[&(user, "account")];
                conn.execute(
                    "UPDATE users SET preferences = ?1, updatedAt = ?2 WHERE id = ?3",
                    params![
                        account["preferences"].as_str(),
                        account["updatedAt"].as_str(),
                        user
                    ],
                )
                .unwrap();
                let more = |key: &str| parts[key].as_i64().unwrap() - last[key].as_i64().unwrap();
                node.generation += more("generation");
                node.watched += more("watched");
                node.hidden += more("hidden");
                for (id, n) in &own {
                    *node.own.entry(id.clone()).or_default() +=
                        n - last_own.get(id).copied().unwrap_or(0);
                }
                left += 1;
            } else {
                let got = got.unwrap_or_else(|| panic!("{name}: left to Node"));
                let outcome = &got.outcome;
                assert_eq!(u64::from(outcome.status.as_u16()), case["status"], "{name}");
                assert_eq!(outcome.json, case["answer"].as_str().unwrap(), "{name}");
                assert_eq!(case["noStore"], asked.unwrap().no_store(), "{name}");
                let pushed = case["pushed"].as_array().unwrap();
                assert_eq!(got.preferences, !pushed.is_empty(), "{name}: other tabs");
                assert_eq!(got.own > 0, case["heard"] == true, "{name}: listeners");
                counters.apply(&got);
                answered += 1;
            }
            last = parts.clone();
            if !own.is_empty() {
                last_own = own;
            }

            let have = rows(
                &conn,
                "SELECT * FROM user_progress WHERE userId = ?1 ORDER BY profileId, mediaId",
                user,
            );
            let want = kept[&(user, "rows")].as_array().unwrap();
            assert_eq!(
                with_open_links(&have, &secret),
                with_open_links(want, &secret),
                "{name}: rows"
            );
            let account = rows(
                &conn,
                "SELECT preferences, updatedAt FROM users WHERE id = ?1",
                user,
            );
            assert_eq!(
                account.first().unwrap_or(&Value::Null),
                &kept[&(user, "account")],
                "{name}: account"
            );
            let total: i64 = conn
                .query_row("SELECT COUNT(*) FROM user_progress", [], |r| r.get(0))
                .unwrap();
            assert_eq!(case["total"], total, "{name}: rows of everyone");

            let (everyone, viewers) = counters.versions(catalog, &node);
            let mut versions: Vec<String> = data["versionsOf"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| match &viewers {
                    Some(v) => {
                        let own = v.own.get(&id.to_string()).copied().unwrap_or(0);
                        format!("{}{own}{}", v.head, v.tail)
                    }
                    None => everyone.clone(),
                })
                .collect();
            versions.push(everyone.clone());
            assert_eq!(case["versions"], serde_json::json!(versions), "{name}");
        }
        assert!(answered >= 110, "{answered} answered");
        assert!(left >= 20, "{left} left to Node");
    }

    #[test]
    fn requests_are_read_as_the_routes_read_them() {
        let read = |m: &str, p: &str| Asked::read(&m.parse().unwrap(), p, None);
        assert_eq!(
            read("DELETE", "/api/user/progress/a%2Fb+c%3A1"),
            Some(Asked::Remove("a/b+c:1".into()))
        );
        for (method, path) in [
            ("GET", "/api/user/progress"),
            ("DELETE", "/api/user/progress"),
            ("DELETE", "/api/user/progress/"),
            ("DELETE", "/api/user/progress/a/b"),
            ("DELETE", "/api/user/progress/%2e%2E"),
            ("DELETE", "/api/user/progress/%zz"),
            ("GET", "/api/user/watched"),
            ("PUT", "/api/user/watched"),
            ("GET", "/api/user/hidden/cards"),
            ("PUT", "/api/user/avatar"),
        ] {
            assert_eq!(read(method, path), None, "{method} {path}");
        }
        assert_eq!(
            read("PUT", "/api/user/hidden/cards"),
            Some(Asked::NotATitle)
        );
        assert_eq!(
            Asked::read(&Method::PUT, "/api/user/progress", Some("a=1")),
            None
        );
    }

    #[test]
    fn provider_links_are_told_from_others() {
        for link in [
            "http://cdn.example.invalid/x",
            " \u{a0}HTTPS://cdn.example.invalid",
            "ffmpeg http://cdn.example.invalid",
            "FFrt \t http://cdn.example.invalid ",
        ] {
            assert!(is_upstream_link(link), "{link}");
        }
        for other in [
            "",
            "/media/file_1.mpg",
            "sealed:AAAA",
            "ffmpeghttp://cdn.example.invalid ",
            "see http://cdn.example.invalid",
            "http:/x",
            "é",
            "ffmpeg",
        ] {
            assert!(!is_upstream_link(other), "{other}");
        }
    }

    #[test]
    fn json_of_any_client_is_read_as_javascript_does() {
        for (text, want) in [
            (r#"{"a":1.0E7,"b":-0.0}"#, Some(r#"{"a":10000000,"b":0}"#)),
            (r#"["\/A\u001F"]"#, Some(r#"["/A\u001f"]"#)),
            ("[1 2]", None),
            ("[01]", None),
            ("[1e999]", None),
            ("[1e-9]", None),
            (r#"["a"#, None),
            (r#"["a\"#, None),
            ("é", None),
        ] {
            assert_eq!(as_javascript(text).as_deref(), want, "{text}");
        }
        assert_eq!(as_javascript(&":".repeat(MAX_COLONS + 1)), None);
    }

    /// A Node that is slow to hear of a write delays its answer by a moment, no more, and the
    /// versions have moved by then.
    #[tokio::test]
    async fn a_write_is_answered_while_node_is_silent() {
        let dir = crate::db::test_folder().join(format!("pc-viewer-writes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("database.db");
        let _ = std::fs::remove_file(&path);
        crate::db::for_tests(&path)
            .execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        let counters = Arc::new(HomeCounters::default());
        let writer = Writer::new(path, counters.clone());
        let secret = Secret::from_value("a secret for this test only");
        let node = HomeParts::from_json(&recorded()["first"]).unwrap();
        let before = counters.versions("cv", &node);
        let body = Bytes::from_static(br#"{"mediaId":"1","progress":5}"#);
        let outcome = writer.answer(Asked::Save, body, 1, secret.clone()).await;
        assert_eq!(outcome.unwrap().json, r#"{"success":true}"#);
        assert_ne!(counters.versions("cv", &node), before);
        assert!(counters.node_is_behind());
        let broken = Bytes::from_static(b"{");
        let left = writer.answer(Asked::Save, broken, 1, secret).await;
        assert!(left.is_err());
        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
