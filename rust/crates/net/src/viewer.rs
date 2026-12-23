//! A viewer's own data, read from the database: watch progress (content/viewers.ts), My List
//! (content/myList.ts), "Not interested" (content/notInterested.ts) and the id selection of
//! GET /api/user/list, /api/user/list/ids, /api/user/hidden/cards and /api/user/watched
//! (routes/discover/index.ts). rust/tests/cases/viewer.json is recorded from Node's functions.
//!
//! Node keeps progress rows in memory (viewers.ts loadAll); they are the table's rows, read
//! back after every write, so the table gives the same rows, ordered as `recentProgress` does:
//! by media id (bytes), then newest `updatedAt` first, equal times staying in media id order.
//!
//! None is left to Node: a stored value of an unexpected type or form (a date not written as
//! Sequelize writes it, a meta JavaScript and serde_json could read differently, a catalog id
//! that is not text).

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::collections::HashSet;

/// viewers.ts MIN_WATCH_PERCENT.
const MIN_WATCH_PERCENT: f64 = 20.0;
/// The routes' cut: how many rows /api/user/watched looks at, and how many titles it and
/// /api/user/hidden/cards give.
const WATCHED_ROWS: usize = 1000;
const CARDS: usize = 300;

/// One row of user_progress, as viewers.ts holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgressRow {
    pub media_id: String,
    /// Seconds; None when the column is NULL.
    pub progress: Option<f64>,
    pub completed: bool,
    /// `updatedAt` in milliseconds since the epoch.
    pub updated_ms: i64,
    /// The meta column as stored (JSON text, itself maybe a JSON string of JSON); None: NULL.
    pub meta: Option<String>,
}

/// What a row's meta.catalogId is to JavaScript.
enum CatalogId {
    /// Missing or falsy.
    Absent,
    Text(String),
    /// Truthy and not text (a number, an object): Node would use it as it is.
    Other,
}

impl ProgressRow {
    /// metaOf: the stored text parsed once (a failure is null). The value; None when the text
    /// is one JavaScript's parser may read differently from serde_json.
    fn meta_value(&self) -> Option<Value> {
        let Some(text) = &self.meta else {
            return Some(Value::Null);
        };
        match serde_json::from_str::<Value>(text) {
            Ok(v) => Some(v),
            Err(e) => {
                let why = e.to_string();
                // JavaScript reads these where serde_json refuses.
                // Half a surrogate has more than one message; any escape in doubt is Node's.
                if text.contains("\\u") || why.contains("recursion") || why.contains("range") {
                    None
                } else {
                    Some(Value::Null)
                }
            }
        }
    }

    /// watchPercent: None when the meta is unusual, Some(None) when unknown.
    fn watch_percent(&self) -> Option<Option<f64>> {
        let meta = self.meta_value()?;
        if let Value::Object(map) = &meta {
            if let Some(n) = map.get("progressPercent").and_then(Value::as_f64) {
                return Some(Some(n));
            }
            if let (Some(duration), Some(progress)) =
                (map.get("duration").and_then(Value::as_f64), self.progress)
                && duration > 0.0
            {
                return Some(Some(progress / duration * 100.0));
            }
        }
        Some(None)
    }

    fn catalog_id(&self) -> Option<CatalogId> {
        let meta = self.meta_value()?;
        let Value::Object(map) = meta else {
            return Some(CatalogId::Absent);
        };
        Some(match map.get("catalogId") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => CatalogId::Absent,
            Some(Value::String(s)) if s.is_empty() => CatalogId::Absent,
            Some(Value::String(s)) => CatalogId::Text(s.clone()),
            Some(Value::Number(n)) if n.as_f64() == Some(0.0) => CatalogId::Absent,
            Some(_) => CatalogId::Other,
        })
    }

    /// isWatched: completed, or watched at least 20 percent. None: unusual meta.
    pub fn is_watched(&self) -> Option<bool> {
        if self.completed {
            return Some(true);
        }
        Some(self.watch_percent()?.unwrap_or(0.0) >= MIN_WATCH_PERCENT)
    }

    /// progressType: Some(Some("movie" | "series")), Some(None) when unknown; None: unusual.
    pub fn kind(&self) -> Option<Option<&'static str>> {
        let meta = self.meta_value()?;
        if let Value::Object(map) = &meta {
            match map.get("type").and_then(Value::as_str) {
                Some("movie") => return Some(Some("movie")),
                Some("series") => return Some(Some("series")),
                _ => {}
            }
        }
        match self.catalog_id()? {
            CatalogId::Absent => Some(None),
            CatalogId::Text(id) if id.starts_with("movie_") => Some(Some("movie")),
            CatalogId::Text(id) if id.starts_with("series_") => Some(Some("series")),
            CatalogId::Text(_) => Some(None),
            // `catalogId?.startsWith` is not a function: Node fails the request.
            CatalogId::Other => None,
        }
    }

    /// contentIdsOf: the catalog id, else both guesses. None: unusual.
    pub fn content_ids(&self) -> Option<Vec<String>> {
        match self.catalog_id()? {
            CatalogId::Text(id) => Some(vec![id]),
            CatalogId::Absent => Some(vec![
                format!("movie_{}", self.media_id),
                format!("series_{}", self.media_id),
            ]),
            CatalogId::Other => None,
        }
    }
}

/// Sequelize's `2026-12-22 10:00:00.000 +00:00`, in milliseconds since the epoch.
pub fn sequelize_ms(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let digits = |from: usize, to: usize| -> Option<i64> {
        let part = b.get(from..to)?;
        part.iter()
            .all(u8::is_ascii_digit)
            .then(|| part.iter().fold(0, |n, d| n * 10 + i64::from(d - b'0')))
    };
    if b.len() != 30
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b' '
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'.'
        || &b[23..] != b" +00:00"
    {
        return None;
    }
    let (year, month, day) = (digits(0, 4)?, digits(5, 7)?, digits(8, 10)?);
    let (hour, minute, second, milli) = (
        digits(11, 13)?,
        digits(14, 16)?,
        digits(17, 19)?,
        digits(20, 23)?,
    );
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    // A day the month does not have is a different date to JavaScript: leave it.
    let back = {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        (mp, doy - (153 * mp + 2) / 5 + 1)
    };
    if back.1 != day {
        return None;
    }
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + milli)
}

/// One user_progress row read from the columns (mediaId, progress, completed, meta, updatedAt)
/// starting at `first`.
pub fn progress_row(row: &rusqlite::Row<'_>, first: usize) -> Option<ProgressRow> {
    let ValueRef::Text(id) = row.get_ref(first).ok()? else {
        return None;
    };
    let progress = match row.get_ref(first + 1).ok()? {
        ValueRef::Null => None,
        ValueRef::Real(f) => Some(f),
        ValueRef::Integer(n) => Some(n as f64),
        _ => return None,
    };
    let completed = match row.get_ref(first + 2).ok()? {
        ValueRef::Null | ValueRef::Integer(0) => false,
        ValueRef::Integer(1) => true,
        _ => return None,
    };
    let meta = match row.get_ref(first + 3).ok()? {
        ValueRef::Null => None,
        ValueRef::Text(t) => Some(std::str::from_utf8(t).ok()?.to_string()),
        _ => return None,
    };
    let ValueRef::Text(at) = row.get_ref(first + 4).ok()? else {
        return None;
    };
    Some(ProgressRow {
        media_id: std::str::from_utf8(id).ok()?.to_string(),
        progress,
        completed,
        updated_ms: sequelize_ms(std::str::from_utf8(at).ok()?)?,
        meta,
    })
}

/// Sequelize's text for a time in ms since the epoch (`2026-12-22 10:00:00.000 +00:00`).
pub fn sequelize_text(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rest = ms.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:03} +00:00",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000
    )
}

/// The rows of every OTHER viewer (a user and profile pair) updated at or after `since_ms`, for
/// "Popular on this server" (home.ts: allViewerRows, the last 30 days). A viewer with none of
/// these rows is left out, as one with no rows at all is. None: left to Node, also when a stored
/// time is not in Sequelize's form (the SQL compares the text, which orders as time only then).
pub fn others_since(
    conn: &Connection,
    user: i64,
    profile: i64,
    since_ms: i64,
) -> Option<Vec<(i64, i64, ProgressRow)>> {
    let odd: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM user_progress WHERE updatedAt NOT GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9] [0-9][0-9]:[0-9][0-9]:[0-9][0-9].[0-9][0-9][0-9] +00:00'",
            [],
            |r| r.get(0),
        )
        .ok()?;
    if odd > 0 {
        return None;
    }
    let mut stmt = conn
        .prepare(
            "SELECT userId, profileId, mediaId, progress, completed, meta, updatedAt FROM user_progress \
             WHERE updatedAt >= ?1 AND NOT (userId = ?2 AND profileId = ?3)",
        )
        .ok()?;
    let mut rows = stmt
        .query(rusqlite::params![sequelize_text(since_ms), user, profile])
        .ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let (ValueRef::Integer(u), ValueRef::Integer(p)) =
            (row.get_ref(0).ok()?, row.get_ref(1).ok()?)
        else {
            return None;
        };
        out.push((u, p, progress_row(row, 2)?));
    }
    Some(out)
}

/// viewers.ts recentProgress(user, profile, limit): the viewer's rows, newest `updatedAt`
/// first. None: left to Node.
pub fn recent_progress(
    conn: &Connection,
    user: i64,
    profile: i64,
    limit: usize,
) -> Option<Vec<ProgressRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT mediaId, progress, completed, meta, updatedAt FROM user_progress \
             WHERE userId = ?1 AND profileId = ?2",
        )
        .ok()?;
    let mut rows = stmt.query([user, profile]).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        out.push(progress_row(row, 0)?);
    }
    // progressRows' byte order, then the stable newest-first sort.
    out.sort_by(|a, b| a.media_id.as_bytes().cmp(b.media_id.as_bytes()));
    out.sort_by_key(|r| std::cmp::Reverse(r.updated_ms));
    out.truncate(limit);
    Some(out)
}

/// The profiles an account has progress on, and whether some of it counts as watched, for what others see (a row that
/// cannot be read is taken for watched).
pub fn history_of(conn: &Connection, user: i64) -> rusqlite::Result<(Vec<i64>, bool)> {
    let profiles: Vec<i64> = conn
        .prepare(
            "SELECT DISTINCT profileId FROM user_progress WHERE userId = ?1 ORDER BY profileId",
        )?
        .query_map([user], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let is_watched = |profile: &i64| {
        let rows = recent_progress(conn, user, *profile, usize::MAX);
        rows.is_none_or(|rows| rows.iter().any(|row| row.is_watched().unwrap_or(true)))
    };
    let watched = profiles.iter().any(is_watched);
    Ok((profiles, watched))
}

/// myList.ts listOf: the content ids, most recently added first.
pub fn my_list(conn: &Connection, user: i64, profile: i64) -> Option<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT contentId FROM user_list WHERE userId = ?1 AND profileId = ?2 \
             ORDER BY addedAt DESC, contentId",
        )
        .ok()?;
    let mut rows = stmt.query([user, profile]).ok()?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let ValueRef::Text(id) = row.get_ref(0).ok()? else {
            return None;
        };
        ids.push(std::str::from_utf8(id).ok()?.to_string());
    }
    Some(ids)
}

/// The body of GET /api/user/list/ids (no active profile: no ids).
pub fn my_list_ids_body(conn: &Connection, user: i64, profile: Option<i64>) -> Option<String> {
    let ids = match profile {
        Some(p) => my_list(conn, user, p)?,
        None => Vec::new(),
    };
    Some(format!("{{\"ids\":{}}}", serde_json::to_string(&ids).ok()?))
}

/// notInterested.ts hiddenFor, in order (a Set keeps the first of a repeat), at most 300.
pub fn not_interested(conn: &Connection, user: i64) -> Option<Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT preferences FROM users WHERE id = ?1")
        .ok()?;
    let mut rows = stmt.query([user]).ok()?;
    let Some(row) = rows.next().ok()? else {
        return Some(Vec::new());
    };
    let text = match row.get_ref(0).ok()? {
        ValueRef::Null => return Some(Vec::new()),
        ValueRef::Text(t) => std::str::from_utf8(t).ok()?.to_string(),
        _ => return None,
    };
    let prefs: Value = serde_json::from_str(&text).ok()?;
    // A double-encoded string, an array, a number: no `hiddenTitles` on it.
    let Some(Value::Array(list)) = prefs.as_object().and_then(|m| m.get("hiddenTitles")) else {
        return Some(Vec::new());
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in list.iter().filter_map(Value::as_str) {
        if seen.insert(id) {
            out.push(id.to_string());
        }
    }
    out.truncate(CARDS);
    Some(out)
}

/// The ids of GET /api/user/watched: titles of completed rows among the 1000 newest, at most 300.
pub fn watched_ids(conn: &Connection, user: i64, profile: Option<i64>) -> Option<Vec<String>> {
    // No active profile is an error in Node.
    let rows = recent_progress(conn, user, profile?, WATCHED_ROWS)?;
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for row in rows.iter().filter(|r| r.completed) {
        let first = match row.catalog_id()? {
            CatalogId::Text(id) => Some(id),
            CatalogId::Absent => Some(format!("movie_{}", row.media_id)),
            // Not text: never matches /^(movie|series)_/.
            CatalogId::Other => None,
        };
        if let Some(id) = first
            && (id.starts_with("movie_") || id.starts_with("series_"))
            && seen.insert(id.clone())
        {
            ids.push(id);
        }
        if ids.len() >= CARDS {
            break;
        }
    }
    Some(ids)
}

/// What GET /api/v2/discover/recommendations does before the ranking.
#[derive(Clone, Debug, PartialEq)]
pub enum Recommend {
    /// An early return: this exact body.
    Nothing(String),
    /// The ranking goes ahead on these.
    Rank(RankInputs),
}

/// What the ranking (content/discoverIndex.ts `recommend`) is given, and the row's label.
#[derive(Clone, Debug, PartialEq)]
pub struct RankInputs {
    /// The five most counted genres, as Node orders them.
    pub genres: Vec<String>,
    /// The watched titles' original languages, in the order first met.
    pub languages: Vec<String>,
    /// Watched ids (and their guesses), the hidden ones and every title of a watched group.
    pub exclude: HashSet<String>,
    /// JSON of `basedOnTitle`: a string, or null.
    pub based_on: String,
}

/// One content_meta row of a watched title with its genres.
struct Watched {
    id: String,
    name: Option<String>,
    trimmed: Option<String>,
    group: Option<String>,
    language: Option<String>,
    genres: Vec<Option<String>>,
}

fn text_or_null(v: ValueRef) -> Option<Option<String>> {
    match v {
        ValueRef::Null => Some(None),
        ValueRef::Text(t) => Some(Some(std::str::from_utf8(t).ok()?.to_string())),
        _ => None,
    }
}

fn marks(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// `ContentMeta.findAll({ where: { id: { [Op.in]: ids } }, include: ContentGenres })`: the SQL
/// Sequelize sends, with the columns used here. The parents come in the order that query
/// returns them (no ORDER BY: the id index, then each title's genres by the contentId index),
/// each once, genres in row order.
fn watched_meta(conn: &Connection, ids: &[String]) -> Option<Vec<Watched>> {
    let sql = format!(
        "SELECT `ContentMeta`.`id`, `ContentMeta`.`name`, `ContentMeta`.`trimmedName`, \
         `ContentMeta`.`groupKey`, `ContentMeta`.`originalLanguage`, `ContentGenres`.`value`, \
         `ContentGenres`.`id` \
         FROM `content_meta` AS `ContentMeta` LEFT OUTER JOIN `content_genres` AS `ContentGenres` \
         ON `ContentMeta`.`id` = `ContentGenres`.`contentId` WHERE `ContentMeta`.`id` IN ({})",
        marks(ids.len())
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let mut rows = stmt.query(rusqlite::params_from_iter(ids)).ok()?;
    let mut out: Vec<Watched> = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let ValueRef::Text(id) = row.get_ref(0).ok()? else {
            return None;
        };
        let id = std::str::from_utf8(id).ok()?.to_string();
        let genre = match row.get_ref(6).ok()? {
            // No genre row joined.
            ValueRef::Null => None,
            _ => Some(text_or_null(row.get_ref(5).ok()?)?),
        };
        // Rows of one parent follow each other.
        if out.last().is_none_or(|w| w.id != id) {
            if out.iter().any(|w| w.id == id) {
                return None;
            }
            out.push(Watched {
                id,
                name: text_or_null(row.get_ref(1).ok()?)?,
                trimmed: text_or_null(row.get_ref(2).ok()?)?,
                group: text_or_null(row.get_ref(3).ok()?)?,
                language: text_or_null(row.get_ref(4).ok()?)?,
                genres: Vec::new(),
            });
        }
        if let (Some(g), Some(w)) = (genre, out.last_mut()) {
            w.genres.push(g);
        }
    }
    Some(out)
}

/// The part of GET /api/v2/discover/recommendations before the ranking (routes/discover/
/// index.ts): `kind` is the `type` query value, `hidden` the admin's hidden titles
/// (getHiddenContentKeySet). None: left to Node (including no active profile, where Node fails).
pub fn recommend_inputs(
    conn: &Connection,
    user: i64,
    profile: Option<i64>,
    kind: Option<&str>,
    hidden: &HashSet<String>,
) -> Option<Recommend> {
    let nothing = |body: &str| Some(Recommend::Nothing(body.to_string()));
    let kind = kind.filter(|k| matches!(*k, "movie" | "series"));
    let recent = recent_progress(conn, user, profile?, 40)?;
    let mut progress = Vec::new();
    for row in recent {
        if !row.is_watched()? {
            continue;
        }
        if let Some(want) = kind
            && row.kind()? != Some(want)
        {
            continue;
        }
        progress.push(row);
    }
    progress.truncate(20);
    if progress.is_empty() {
        return nothing("{\"data\":[],\"basedOnTitle\":null}");
    }
    let mut watched_ids = Vec::new();
    for row in &progress {
        watched_ids.extend(row.content_ids()?);
    }
    let mut unique: Vec<String> = Vec::new();
    for id in &watched_ids {
        if !unique.contains(id) {
            unique.push(id.clone());
        }
    }
    let found = watched_meta(conn, &unique)?;
    if found.is_empty() {
        return nothing("{\"data\":[]}");
    }
    let mut group_keys: Vec<&str> = Vec::new();
    for key in found.iter().filter_map(|w| w.group.as_deref()) {
        if !key.is_empty() && !group_keys.contains(&key) {
            group_keys.push(key);
        }
    }
    let latest = progress[0].content_ids()?;
    let based_on = match found.iter().find(|w| latest.contains(&w.id)) {
        Some(w) => match w.trimmed.as_deref().filter(|t| !t.is_empty()) {
            Some(t) => serde_json::to_string(t).ok()?,
            None => match &w.name {
                Some(n) => serde_json::to_string(n).ok()?,
                None => "null".to_string(),
            },
        },
        None => playback_title(&progress[0])?,
    };
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut languages: Vec<String> = Vec::new();
    for w in &found {
        if let Some(l) = w.language.as_deref().filter(|l| !l.is_empty())
            && !languages.iter().any(|x| x == l)
        {
            languages.push(l.to_string());
        }
        for g in &w.genres {
            // A NULL genre is a key of its own to JavaScript: left to Node.
            let g = g.as_ref()?;
            match counts.iter_mut().find(|(k, _)| k == g) {
                Some((_, n)) => *n += 1,
                None => counts.push((g.clone(), 1)),
            }
        }
    }
    counts.sort_by_key(|c| std::cmp::Reverse(c.1));
    let genres: Vec<String> = counts.into_iter().take(5).map(|c| c.0).collect();
    if genres.is_empty() {
        return nothing("{\"data\":[]}");
    }
    let mut exclude: HashSet<String> = watched_ids.into_iter().collect();
    exclude.extend(hidden.iter().cloned());
    if !group_keys.is_empty() {
        let sql = format!(
            "SELECT `id` FROM `content_meta` AS `ContentMeta` WHERE `ContentMeta`.`groupKey` IN ({})",
            marks(group_keys.len())
        );
        let mut stmt = conn.prepare(&sql).ok()?;
        let mut rows = stmt.query(rusqlite::params_from_iter(&group_keys)).ok()?;
        while let Some(row) = rows.next().ok()? {
            let ValueRef::Text(id) = row.get_ref(0).ok()? else {
                return None;
            };
            exclude.insert(std::str::from_utf8(id).ok()?.to_string());
        }
    }
    Some(Recommend::Rank(RankInputs {
        genres,
        languages,
        exclude,
        based_on,
    }))
}

/// `(meta.title || meta.name) || null` of the most recent row's stored meta, as JSON.
fn playback_title(row: &ProgressRow) -> Option<String> {
    let Value::Object(map) = row.meta_value()? else {
        return Some("null".to_string());
    };
    for key in ["title", "name"] {
        match map.get(key) {
            None | Some(Value::Null) | Some(Value::Bool(false)) => {}
            Some(Value::String(s)) if s.is_empty() => {}
            Some(Value::String(s)) => return serde_json::to_string(s).ok(),
            Some(Value::Number(n)) if n.as_f64() == Some(0.0) => {}
            // A number or an object as a title: left to Node.
            Some(_) => return None,
        }
    }
    Some("null".to_string())
}

/// myList.ts MAX_LIST.
const MAX_LIST: i64 = 1000;

/// The result of adding to My List.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Added {
    New,
    Already,
    Full,
    Invalid,
}

/// myList.ts CONTENT_ID: `^(movie|series)_[\w.-]{1,120}$`.
pub fn is_content_id(id: &str) -> bool {
    let Some(rest) = id
        .strip_prefix("movie_")
        .or_else(|| id.strip_prefix("series_"))
    else {
        return false;
    };
    (1..=120).contains(&rest.len())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// myList.ts addToList: adds a title (kept where it was when already there).
pub fn add_to_list(
    conn: &mut Connection,
    user: i64,
    profile: i64,
    content_id: &str,
    now_ms: u64,
) -> Option<Added> {
    if !is_content_id(content_id) {
        return Some(Added::Invalid);
    }
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .ok()?;
    let n: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM user_list WHERE userId = ?1 AND profileId = ?2",
            [user, profile],
            |r| r.get(0),
        )
        .ok()?;
    let have = tx
        .query_row(
            "SELECT 1 FROM user_list WHERE userId = ?1 AND profileId = ?2 AND contentId = ?3",
            rusqlite::params![user, profile, content_id],
            |_| Ok(()),
        )
        .optional()
        .ok()?;
    if have.is_some() {
        return Some(Added::Already);
    }
    if n >= MAX_LIST {
        return Some(Added::Full);
    }
    tx.execute(
        "INSERT OR IGNORE INTO user_list (userId, profileId, contentId, addedAt) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![user, profile, content_id, i64::try_from(now_ms).ok()?],
    )
    .ok()?;
    tx.commit().ok()?;
    Some(Added::New)
}

/// myList.ts removeFromList: true when it was there.
pub fn remove_from_list(
    conn: &Connection,
    user: i64,
    profile: i64,
    content_id: &str,
) -> Option<bool> {
    let n = conn
        .execute(
            "DELETE FROM user_list WHERE userId = ?1 AND profileId = ?2 AND contentId = ?3",
            rusqlite::params![user, profile, content_id],
        )
        .ok()?;
    Some(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use portalcast_base::testing::fill;

    fn strings(v: &Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn dates_are_read_as_sequelize_writes_them() {
        assert_eq!(sequelize_ms("1970-01-01 00:00:00.000 +00:00"), Some(0));
        assert_eq!(
            sequelize_ms("2026-12-22 10:00:00.250 +00:00"),
            Some(1_797_933_600_250)
        );
        assert_eq!(sequelize_ms("2026-02-30 10:00:00.000 +00:00"), None);
        assert_eq!(sequelize_ms("2026-12-22 10:00:00.000 +01:00"), None);
        assert_eq!(sequelize_ms("2026-12-22T10:00:00.000Z"), None);
    }

    #[test]
    fn answers_match_nodes_functions() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("viewer.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        fill(&conn, &data["tables"]);
        let (mut rows_checked, mut lists, mut hidden, mut watched) = (0, 0, 0, 0);
        for v in data["viewers"].as_array().unwrap() {
            let (user, profile) = (
                v["userId"].as_i64().unwrap(),
                v["profileId"].as_i64().unwrap(),
            );
            let label = format!("viewer {user}:{profile}");
            // recentProgress with a limit that cuts, and without.
            for (limit, expected) in [(1000, &v["recent"]), (7, &v["recent7"])] {
                let got = recent_progress(&conn, user, profile, limit).expect(&label);
                let want = expected.as_array().unwrap();
                assert_eq!(got.len(), want.len(), "{label} limit {limit}");
                for (g, w) in got.iter().zip(want) {
                    let at = format!("{label} {}", w["mediaId"]);
                    assert_eq!(g.media_id, w["mediaId"].as_str().unwrap(), "{at}");
                    if limit == 1000 {
                        assert_eq!(g.is_watched(), w["isWatched"].as_bool(), "{at} watched");
                        let kind = w["kind"].as_str();
                        assert_eq!(g.kind(), Some(kind), "{at} kind");
                        assert_eq!(g.content_ids(), Some(strings(&w["contentIds"])), "{at} ids");
                        rows_checked += 1;
                    }
                }
            }
            assert_eq!(
                my_list(&conn, user, profile),
                Some(strings(&v["list"])),
                "{label} list"
            );
            assert_eq!(
                my_list_ids_body(&conn, user, Some(profile)).as_deref(),
                v["listIdsBody"].as_str(),
                "{label} ids body"
            );
            assert_eq!(
                watched_ids(&conn, user, Some(profile)),
                Some(strings(&v["watched"])),
                "{label} watched"
            );
            lists += 1;
            watched += 1;
        }
        assert_eq!(
            my_list_ids_body(&conn, 1, None).as_deref(),
            Some("{\"ids\":[]}")
        );
        assert_eq!(watched_ids(&conn, 1, None), None);
        for h in data["hidden"].as_array().unwrap() {
            let user = h["userId"].as_i64().unwrap();
            let want = &h["ids"];
            let got = not_interested(&conn, user);
            if want.is_null() {
                assert_eq!(got, None, "hidden {user}");
            } else {
                assert_eq!(got, Some(strings(want)), "hidden {user}");
            }
            hidden += 1;
        }
        assert!(rows_checked >= 120, "{rows_checked} rows");
        assert!(lists >= 3 && watched >= 3, "{lists} viewers");
        assert!(hidden >= 6, "{hidden} hidden sets");
    }

    #[test]
    fn recommendation_inputs_match_node() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("viewer-more.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        fill(&conn, &data["tables"]);
        let (mut answered, mut left, mut ranked) = (0, 0, 0);
        for case in data["recommendations"].as_array().unwrap() {
            let label = format!(
                "user {} profile {} type {} hidden {}",
                case["user"], case["profile"], case["type"], case["hidden"]
            );
            let hidden: HashSet<String> = strings(&case["hidden"]).into_iter().collect();
            let got = recommend_inputs(
                &conn,
                case["user"].as_i64().unwrap(),
                case["profile"].as_i64(),
                case["type"].as_str(),
                &hidden,
            );
            if case["leftToNode"].as_bool().unwrap() {
                assert_eq!(got, None, "{label}");
                left += 1;
                continue;
            }
            let want = &case["expected"];
            let want = match want["kind"].as_str().unwrap() {
                "nothing" => Recommend::Nothing(want["body"].as_str().unwrap().to_string()),
                _ => {
                    ranked += 1;
                    Recommend::Rank(RankInputs {
                        genres: strings(&want["genres"]),
                        languages: strings(&want["languages"]),
                        exclude: strings(&want["exclude"]).into_iter().collect(),
                        based_on: want["basedOn"].as_str().unwrap().to_string(),
                    })
                }
            };
            assert_eq!(got, Some(want), "{label}");
            answered += 1;
        }
        assert!(
            answered >= 90 && ranked >= 40 && left >= 4,
            "{answered} {ranked} {left}"
        );
    }

    /// The table as the cases record it after each write.
    fn list_after(conn: &Connection) -> Value {
        let rows = |sql: &str| -> Vec<Value> {
            let mut stmt = conn.prepare(sql).unwrap();
            stmt.query_map([], |r| {
                Ok(serde_json::json!({
                    "userId": r.get::<_, i64>(0)?, "profileId": r.get::<_, i64>(1)?,
                    "contentId": r.get::<_, String>(2)?, "addedAt": r.get::<_, i64>(3)?,
                }))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
        };
        let full = conn
            .query_row(
                "SELECT COUNT(*), MIN(addedAt), MAX(addedAt) FROM user_list WHERE userId = 50",
                [],
                |r| {
                    Ok(serde_json::json!({
                        "n": r.get::<_, i64>(0)?, "lo": r.get::<_, i64>(1)?, "hi": r.get::<_, i64>(2)?,
                    }))
                },
            )
            .unwrap();
        serde_json::json!({
            "rows": rows("SELECT userId, profileId, contentId, addedAt FROM user_list WHERE userId != 50 ORDER BY userId, profileId, contentId"),
            "fullCount": full,
            "fullExtra": rows("SELECT userId, profileId, contentId, addedAt FROM user_list WHERE userId = 50 AND (addedAt >= 1000 OR contentId IN ('movie_3', 'movie_5')) ORDER BY profileId, contentId"),
        })
    }

    #[test]
    fn my_list_writes_match_node() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("viewer-more.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let (user, profile, count) = (
            data["full"]["user"].as_i64().unwrap(),
            data["full"]["profile"].as_i64().unwrap(),
            data["full"]["count"].as_i64().unwrap(),
        );
        for i in 0..count {
            conn.execute(
                "INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![user, profile, format!("movie_{i}"), i],
            )
            .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO user_list VALUES (1, 2, 'movie_5', 77); INSERT INTO user_list VALUES (2, 1, 'series_5', 78);",
        )
        .unwrap();
        let ops = data["ops"].as_array().unwrap();
        for (n, o) in ops.iter().enumerate() {
            let (user, profile) = (o["user"].as_i64().unwrap(), o["profile"].as_i64().unwrap());
            let id = o["id"].as_str().unwrap();
            let label = format!("op {n}: {} {user}:{profile} {id:?}", o["op"]);
            if o["op"] == "add" {
                let got = add_to_list(&mut conn, user, profile, id, o["now"].as_u64().unwrap());
                let want = match o["result"].as_str().unwrap() {
                    "added" => Added::New,
                    "already" => Added::Already,
                    "full" => Added::Full,
                    _ => Added::Invalid,
                };
                assert_eq!(got, Some(want), "{label}");
            } else {
                assert_eq!(
                    remove_from_list(&conn, user, profile, id),
                    o["result"].as_bool(),
                    "{label}"
                );
            }
            assert_eq!(list_after(&conn), o["after"], "{label}");
        }
        assert!(ops.len() >= 30, "{} writes", ops.len());
    }
}
