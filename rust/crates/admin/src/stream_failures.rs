//! Broken streams (src/services/StreamFailures.ts and src/routes/streaming/streamFailures.ts): titles the
//! provider still lists whose stream is dead. Streams that failed or played are counted per item; a movie that
//! the provider answered "gone" (404 or 410) for in three different attempts within 24 hours is hidden, and the
//! admin sees the list, tests an item again, shows a hidden one or sets one aside.
//!
//! - **What it hides is its own**: `autoHidden` is the only mark that lets Unhide act. An override an admin made
//!   (hidden, renamed, moved) is never marked and never undone: Unhide takes away only what this made.
//! - **Hidden for "gone" only**: a title is never hidden because the provider was away, slow or refused (the
//!   caller says so with `Failure::provider_away`), and only a failure that is itself a 404 or 410 can hide one.
//! - **One account hides nothing for the others**: the three attempts must be of at least two accounts, unless
//!   only one is active. And only a file known to be the title's strikes (`hideable`: play_link.rs
//!   is_own_file); any other failure is noted and counted, without a strike.
//! - **No address**: the list and the test answer name a host and a reason, never an address; errors are cut
//!   like sanitizeError does (cleaned as the log's lines are, log.rs `clean`; 300 characters).
//! - **Test** asks the provider for the link again (`ListSource`), then fetches 4 KB of it, and of the first entry
//!   of a playlist up to two levels down, through upstream.rs: each address, redirect and entry is checked as
//!   a stream's is (`Reach::Relay`: an address on the home network only when streams may reach it), 15 s each step. A
//!   question the provider did not answer (away, paused, failed) is told to the admin and changes no row.
//! - **One writer**: every change is one immediate transaction on the caller's connection, which also writes the
//!   `content_overrides` row of an auto hide and drops the `movies_%` pages of the profile. Node writes none of
//!   these rows then (failure_rows.rs).
//! - **Admin**: the role is read again in the transaction that writes (`must_be_admin`), and every change names
//!   itself in the security log (`stream_failure_changed`, the action and the item's key, never a value).
//!
//! The caller of `failed` and `succeeded` keeps the "this attempt played" memory (stream_events.rs), as Node does
//! in `healthy`: a failure of an attempt that played is not passed here.

use crate::admin::{Admin, After, Refused, Said, must_be_admin};
use crate::list_source::{ListSource, Reply};
use crate::security::Event;
use crate::settings::js_trim;
use crate::stream_tokens::ItemType;
use crate::time::{iso, parse_sequelize_date, sequelize_date};
use crate::upstream::{Ask, Facts, Reach, Upstream};
use http_body_util::BodyExt;
use hyper::Method;
use hyper::header::{self, HeaderMap, HeaderValue};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use url::Url;

/// `FAILURE_WINDOW_MS`.
const WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
/// `AUTO_HIDE_THRESHOLD`.
const THRESHOLD: usize = 3;
/// Strikes of how many accounts it takes, where more than one is active.
const ACCOUNTS: usize = 2;
/// `MAX_ATTEMPT_TOKENS`.
const MAX_ATTEMPTS: usize = 10;
/// As much of an error text as is stored (UTF-16 units, as `slice(0, 300)` counts).
const ERROR_MAX: usize = 300;
/// `purgeStaleFailures`.
#[cfg(test)]
const KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// The most items the list gives.
const LIST_MAX: usize = 500;
/// One step of a test: the answer's headers, then the 4 KB (`PROBE_TIMEOUT_MS`).
const STEP: Duration = Duration::from_secs(15);
const HEAD_BYTES: usize = 4096;
/// axios's own limit.
const REDIRECTS: usize = 5;
/// How many playlists deep a test goes: the stream, a playlist, the playlist it names.
const LEVELS: usize = 2;
const PLAYER: &str = "VLC/3.0.16 LibVLC/3.0.16";

/// The status of an answer that this cannot give exactly (an odd stored value, a parameter another
/// way than it reads): the front door leaves the request to Node, which answers it.
pub const NOT_HERE: u16 = 501;

const NOT_HIDDEN: &str =
    "This item was not hidden automatically — use the Content tab to change manual overrides.";
const OTHER_PROFILE: &str =
    "This item belongs to a profile that is not active — switch profiles to test it.";
const NO_CMD: &str = "No channel cmd recorded for this item — play it once to capture it.";
const NO_ID: &str = "No usable id recorded for this item — play it once to capture it.";

// ---- what the caller says ------------------------------------------------------------------

/// How to ask for the item's link again (`resolveParams`). Holds the provider's own command: no Debug.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolveParams {
    pub id: Option<String>,
    pub series: Option<String>,
    pub cmd: Option<String>,
}

/// One stream that failed. Holds the provider's own command: no Debug.
#[derive(Clone)]
pub struct Failure {
    /// The token's own; None: the active profile.
    pub profile_id: Option<i64>,
    pub item_type: ItemType,
    /// The list item the app browses by (not the file); never empty.
    pub item_id: String,
    /// One playback: the token it began with (`attemptId`), a live channel's with its ten minutes
    /// (`attemptKeyFor`). The same attempt counts once.
    pub attempt: String,
    /// Who played it (stream_events.rs `account_of`); None: not said.
    pub account: Option<String>,
    /// What the provider answered; None: no answer.
    pub status: Option<u16>,
    /// Any text; an address in it is cut out here.
    pub error: String,
    /// `host[:port]` of what was asked, nothing more.
    pub host: Option<String>,
    pub label: Option<String>,
    pub category: Option<String>,
    pub resolve: Option<ResolveParams>,
    /// False: the item id is not known to be a listed one; never hidden.
    pub hideable: Option<bool>,
    /// The provider is known to be away, slow or refusing us now (a brake, a pause, an outage): nothing it
    /// answers then says anything about this title, so no failure strikes and nothing is hidden.
    pub provider_away: bool,
}

/// One stream whose bytes flowed.
#[derive(Clone)]
pub struct Success {
    pub profile_id: Option<i64>,
    pub item_type: ItemType,
    pub item_id: String,
}

/// A title this just hid. After it: `After::Overrides` (Node's caches, the apps' lists), and a line in the log.
#[derive(Debug, PartialEq, Eq)]
pub struct Hidden {
    /// `movie_12`.
    pub key: String,
    pub profile_id: i64,
    pub title: Option<String>,
    pub attempts: i64,
}

fn item_type_of(word: &str) -> Option<ItemType> {
    match word {
        "movie" => Some(ItemType::Movie),
        "episode" => Some(ItemType::Episode),
        "live" => Some(ItemType::Live),
        _ => None,
    }
}

/// The item of a token's details (`StreamTokenMeta`, as meta_json writes it), or None: nothing to count.
fn item_of(meta: &Value) -> Option<(ItemType, String)> {
    let item_type = item_type_of(meta.get("itemType")?.as_str()?)?;
    let item_id = match meta.get("itemId")? {
        Value::String(text) if !text.is_empty() => text.clone(),
        Value::Number(n) if n.is_i64() => n.to_string(),
        _ => return None,
    };
    Some((item_type, item_id))
}

fn text_of(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(String::from)
}

impl Failure {
    /// From what Node sends over the control socket when a stream it serves itself failed:
    /// `{attempt, account, meta, status, error, host, away}`, `meta` a StreamTokenMeta. None: nothing to count.
    pub fn from_json(said: &Value) -> Option<Failure> {
        let meta = said.get("meta")?;
        let (item_type, item_id) = item_of(meta)?;
        let resolve = meta
            .get("resolve")
            .filter(|r| r.is_object())
            .map(|r| ResolveParams {
                id: text_of(r.get("id")),
                series: text_of(r.get("series")),
                cmd: text_of(r.get("cmd")),
            });
        Some(Failure {
            profile_id: meta.get("profileId").and_then(Value::as_i64),
            item_type,
            item_id,
            attempt: said.get("attempt")?.as_str()?.to_string(),
            account: text_of(said.get("account")),
            status: said
                .get("status")
                .and_then(Value::as_u64)
                .and_then(|s| u16::try_from(s).ok()),
            error: text_of(said.get("error")).unwrap_or_default(),
            host: text_of(said.get("host")),
            label: text_of(meta.get("label")),
            category: text_of(meta.get("category")),
            resolve,
            hideable: meta.get("hideable").and_then(Value::as_bool),
            provider_away: said.get("away").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

impl Success {
    /// `{meta}`, as for `Failure::from_json`.
    pub fn from_json(said: &Value) -> Option<Success> {
        let meta = said.get("meta")?;
        let (item_type, item_id) = item_of(meta)?;
        Some(Success {
            profile_id: meta.get("profileId").and_then(Value::as_i64),
            item_type,
            item_id,
        })
    }
}

// ---- JavaScript's way with text and numbers -------------------------------------------------------

fn is_js_space(c: char) -> bool {
    js_trim(c.encode_utf8(&mut [0; 4])).is_empty()
}

/// Where `/https?:\/\/<what>+/` first matches: the start and the end. `stops`: the characters the address
/// does not run into.
fn find_address(text: &str, ignore_case: bool, stops: fn(char) -> bool) -> Option<(usize, usize)> {
    let lower;
    let seen = if ignore_case {
        lower = text.to_ascii_lowercase();
        lower.as_str()
    } else {
        text
    };
    let mut from = 0;
    while let Some(found) = seen[from..].find("http") {
        let start = from + found;
        let after = &seen[start + 4..];
        let body = if after.starts_with("://") {
            Some(start + 7)
        } else if after.starts_with("s://") {
            Some(start + 8)
        } else {
            None
        };
        if let Some(body) = body {
            let run: usize = text[body..]
                .chars()
                .take_while(|c| !stops(*c))
                .map(char::len_utf8)
                .sum();
            if run > 0 {
                return Some((start, body + run));
            }
        }
        from = start + 1;
    }
    None
}

fn is_space_or_quote(c: char) -> bool {
    is_js_space(c) || c == '"' || c == '\''
}

/// extractHttpUrl: the first http address in a text.
fn extract_http_url(text: &str) -> Option<&str> {
    let (start, end) = find_address(text, false, is_space_or_quote)?;
    Some(&text[start..end])
}

/// logSafe.ts hostOf: `host[:port]` of the first http address in a text.
fn host_of(text: &str) -> Option<String> {
    let (start, end) = find_address(text, true, is_space_or_quote)?;
    let url = Url::parse(&text[start..end]).ok()?;
    let host = url.host_str().filter(|h| !h.is_empty())?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// The first `max` UTF-16 units of a text (a pair that would be cut in two is left out).
fn first_units(text: &str, max: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

/// sanitizeError: cleaned as the log's lines are, then 300 characters.
fn sanitize_error(text: &str) -> String {
    first_units(&crate::log::clean(text), ERROR_MAX)
}

/// `Number(text)`; None: NaN.
fn js_number(text: &str) -> Option<f64> {
    let t = js_trim(text);
    if t.is_empty() {
        return Some(0.0);
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(digits) = t.strip_prefix(prefix) {
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            return u64::from_str_radix(digits, radix).ok().map(|n| n as f64);
        }
    }
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    if body == "Infinity" {
        return Some(if t.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    let is_shape = body.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && t.bytes()
            .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b));
    if is_shape {
        t.parse::<f64>().ok()
    } else {
        None
    }
}

const SAFE: f64 = 9_007_199_254_740_991.0;

/// A whole number from 1 up that a route's `{id}` is (`Number(id)`, `Number.isInteger`, above 0); else 0, which no
/// row has.
pub fn id_of(text: &str) -> i64 {
    match js_number(text) {
        Some(n) if n.fract() == 0.0 && (1.0..=SAFE).contains(&n) => n as i64,
        _ => 0,
    }
}

/// overrideKeyFor: `movie_` and what `parseInt` makes of the id, or the id itself when that is NaN. None: a number
/// this cannot write the way JavaScript does (past 2^53).
fn override_key(item_id: &str) -> Option<String> {
    let text = item_id.trim_start_matches(is_js_space);
    let (is_negative, unsigned) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let (radix, digits) = match unsigned.get(..2) {
        Some("0x" | "0X") => (16, &unsigned[2..]),
        _ => (10, unsigned),
    };
    let run: &str = &digits[..digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len())];
    if run.is_empty() {
        return Some(format!("movie_{item_id}"));
    }
    let value = u64::from_str_radix(run, radix)
        .ok()
        .filter(|v| (*v as f64) <= SAFE)?;
    let sign = if is_negative && value != 0 { "-" } else { "" };
    Some(format!("movie_{sign}{value}"))
}

// ---- the table ------------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct Stored {
    id: i64,
    profile_id: i64,
    item_type: String,
    item_id: String,
    title: Option<String>,
    category: Option<String>,
    failure_count: Option<i64>,
    attempts: Option<String>,
    last_status: Option<i64>,
    last_error: Option<String>,
    upstream_host: Option<String>,
    resolve_params: Option<String>,
    hideable: Option<i64>,
    first_failed_at: Option<String>,
    last_failed_at: Option<String>,
    auto_hidden: Option<i64>,
    auto_hidden_at: Option<String>,
    dismissed: Option<i64>,
}

const COLUMNS: &str = "id, profileId, itemType, itemId, title, category, failureCount, attemptTokens, \
    lastStatus, lastError, upstreamHost, resolveParams, hideable, firstFailedAt, lastFailedAt, \
    autoHidden, autoHiddenAt, dismissed";

fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Stored> {
    Ok(Stored {
        id: r.get(0)?,
        profile_id: r.get(1)?,
        item_type: r.get(2)?,
        item_id: r.get(3)?,
        title: r.get(4)?,
        category: r.get(5)?,
        failure_count: r.get(6)?,
        attempts: r.get(7)?,
        last_status: r.get(8)?,
        last_error: r.get(9)?,
        upstream_host: r.get(10)?,
        resolve_params: r.get(11)?,
        hideable: r.get(12)?,
        first_failed_at: r.get(13)?,
        last_failed_at: r.get(14)?,
        auto_hidden: r.get(15)?,
        auto_hidden_at: r.get(16)?,
        dismissed: r.get(17)?,
    })
}

fn truthy(flag: Option<i64>) -> bool {
    flag.is_some_and(|n| n != 0)
}

fn find(
    c: &Connection,
    profile: i64,
    item_type: &str,
    item_id: &str,
) -> rusqlite::Result<Option<Stored>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM stream_failures WHERE profileId = ?1 AND itemType = ?2 AND itemId = ?3 LIMIT 1"
    );
    c.query_row(&sql, params![profile, item_type, item_id], read)
        .optional()
}

fn by_id(c: &Connection, id: i64) -> rusqlite::Result<Option<Stored>> {
    let sql = format!("SELECT {COLUMNS} FROM stream_failures WHERE id = ?1");
    c.query_row(&sql, [id], read).optional()
}

/// The active profile's id, 0 when none is.
fn active_profile(c: &Connection) -> rusqlite::Result<i64> {
    let id: Option<i64> = c
        .query_row(
            "SELECT id FROM config_profiles WHERE isActive = 1 LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(id.unwrap_or(0))
}

fn create(
    c: &Connection,
    profile: i64,
    item_type: &str,
    item_id: &str,
    now: u64,
) -> rusqlite::Result<Stored> {
    let at = sequelize_date(now);
    c.execute(
        "INSERT INTO stream_failures (profileId, itemType, itemId, failureCount, attemptTokens, hideable, autoHidden, dismissed, createdAt, updatedAt) \
         VALUES (?1, ?2, ?3, 0, '[]', 1, 0, 0, ?4, ?4)",
        params![profile, item_type, item_id, at],
    )?;
    Ok(Stored {
        id: c.last_insert_rowid(),
        profile_id: profile,
        item_type: item_type.to_string(),
        item_id: item_id.to_string(),
        title: None,
        category: None,
        failure_count: Some(0),
        attempts: Some("[]".into()),
        last_status: None,
        last_error: None,
        upstream_host: None,
        resolve_params: None,
        hideable: Some(1),
        first_failed_at: None,
        last_failed_at: None,
        auto_hidden: Some(0),
        auto_hidden_at: None,
        dismissed: Some(0),
    })
}

fn save(c: &Connection, r: &Stored, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE stream_failures SET failureCount = ?1, attemptTokens = ?2, lastStatus = ?3, lastError = ?4, \
         upstreamHost = ?5, title = ?6, category = ?7, resolveParams = ?8, hideable = ?9, firstFailedAt = ?10, \
         lastFailedAt = ?11, autoHidden = ?12, autoHiddenAt = ?13, dismissed = ?14, updatedAt = ?15 WHERE id = ?16",
        params![
            r.failure_count,
            r.attempts,
            r.last_status,
            r.last_error,
            r.upstream_host,
            r.title,
            r.category,
            r.resolve_params,
            r.hideable,
            r.first_failed_at,
            r.last_failed_at,
            r.auto_hidden,
            r.auto_hidden_at,
            r.dismissed,
            sequelize_date(now),
            r.id
        ],
    )?;
    Ok(())
}

/// The attempts stored as JSON text; what is not a list of texts is none.
fn attempts_of(row: &Stored) -> Vec<String> {
    let Some(text) = &row.attempts else {
        return Vec::new();
    };
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(list)) => list
            .iter()
            .filter_map(|a| a.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

fn strikes_of(attempts: &[String]) -> usize {
    attempts.iter().filter(|a| a.starts_with("d:")).count()
}

/// The attempt an entry is of: `<attempt>`, or a strike, `d:<attempt>|<account>` (`d:<attempt>` from before accounts
/// were kept).
fn attempt_in(kept: &str) -> &str {
    match kept.strip_prefix("d:") {
        Some(strike) => strike.split('|').next().unwrap_or(strike),
        None => kept,
    }
}

/// Whether these strikes hide a title: three, and of two accounts unless there is only one that could play it.
fn is_enough(c: &Connection, attempts: &[String]) -> rusqlite::Result<bool> {
    if strikes_of(attempts) < THRESHOLD {
        return Ok(false);
    }
    let strikes = attempts.iter().filter_map(|a| a.strip_prefix("d:"));
    let accounts: HashSet<&str> = strikes
        .map(|strike| strike.split_once('|').map_or("", |(_, account)| account))
        .collect();
    if accounts.len() >= ACCOUNTS {
        return Ok(true);
    }
    let active: i64 = c.query_row("SELECT COUNT(*) FROM users WHERE isActive = 1", [], |r| {
        r.get(0)
    })?;
    Ok(active <= 1)
}

fn attempts_text(attempts: &[String]) -> String {
    serde_json::to_string(attempts).unwrap_or_else(|_| "[]".into())
}

/// `failureCount: 0, attemptTokens: []`.
fn start_over(row: &mut Stored) {
    row.failure_count = Some(0);
    row.attempts = Some("[]".into());
}

/// Movie list pages are cached with the overrides in them: the profile's go (`movies_%`, `_` as LIKE has it).
fn drop_movie_pages(c: &Connection, profile: i64) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM content_cache WHERE profileId = ?1 AND cacheKey LIKE 'movies_%'",
        [profile],
    )?;
    Ok(())
}

// ---- failed and played streams ----------------------------------------------------------------------

/// recordFailure, after the caller's own "it played" check. Whether anything was hidden is the answer.
pub fn failed(c: &mut Connection, f: &Failure, now: u64) -> rusqlite::Result<Option<Hidden>> {
    if f.item_id.is_empty() {
        return Ok(None);
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let profile = match f.profile_id {
        Some(profile) => profile,
        None => active_profile(&tx)?,
    };
    let kind = f.item_type.as_str();
    let mut row = match find(&tx, profile, kind, &f.item_id)? {
        Some(row) => row,
        None => create(&tx, profile, kind, &f.item_id, now)?,
    };
    let at = sequelize_date(now);

    let mut attempts = attempts_of(&row);
    let mut count = row.failure_count.unwrap_or(0);
    let last = row.last_failed_at.as_deref().and_then(parse_sequelize_date);
    if last.is_some_and(|last| now > last && now - last > WINDOW_MS) {
        attempts.clear();
        count = 0;
    }
    // Only "the file is gone" strikes; a provider that is away says nothing about this title, nor does a file that
    // is not known to be the title's.
    let is_own = f.hideable != Some(false);
    let is_definitive = is_own && !f.provider_away && matches!(f.status, Some(404 | 410));
    let mut strike = format!("d:{}", f.attempt);
    if let Some(account) = &f.account {
        strike = format!("{strike}|{account}");
    }
    let is_new = !attempts.iter().any(|a| attempt_in(a) == f.attempt);
    if is_new {
        count += 1;
        attempts.push(if is_definitive {
            strike
        } else {
            f.attempt.clone()
        });
        if attempts.len() > MAX_ATTEMPTS {
            let extra = attempts.len() - MAX_ATTEMPTS;
            attempts.drain(..extra);
        }
        if truthy(row.dismissed) {
            row.dismissed = Some(0);
        }
    } else if is_definitive && attempts.contains(&f.attempt) {
        for a in &mut attempts {
            if *a == f.attempt {
                *a = strike.clone();
            }
        }
    }

    row.failure_count = Some(count);
    row.attempts = Some(attempts_text(&attempts));
    row.last_status = f.status.map(i64::from);
    row.last_error = Some(sanitize_error(&f.error));
    if let Some(host) = f
        .host
        .as_deref()
        .and_then(|h| host_of(&format!("http://{h}/")))
    {
        row.upstream_host = Some(host);
    }
    if let Some(label) = f.label.as_ref().filter(|l| !l.is_empty()) {
        row.title = Some(label.clone());
    }
    if let Some(category) = f.category.as_ref().filter(|l| !l.is_empty()) {
        row.category = Some(category.clone());
    }
    if let Some(resolve) = &f.resolve {
        row.resolve_params = Some(resolve_text(resolve));
    }
    if let Some(hideable) = f.hideable {
        row.hideable = Some(i64::from(hideable));
    }
    if row.first_failed_at.is_none() {
        row.first_failed_at = Some(at.clone());
    }
    row.last_failed_at = Some(at.clone());

    let mut hidden = None;
    if f.item_type == ItemType::Movie
        && truthy(row.hideable)
        && !truthy(row.auto_hidden)
        && is_definitive
        && is_enough(&tx, &attempts)?
        && let Some(key) = hide_override(&tx, &f.item_id, now)?
    {
        row.auto_hidden = Some(1);
        row.auto_hidden_at = Some(at);
        drop_movie_pages(&tx, profile)?;
        hidden = Some(Hidden {
            key,
            profile_id: profile,
            title: row.title.clone(),
            attempts: count,
        });
    }
    save(&tx, &row, now)?;
    tx.commit()?;
    Ok(hidden)
}

/// `{id, series, cmd}` as JSON.stringify writes it, what is not there left out.
fn resolve_text(resolve: &ResolveParams) -> String {
    let mut out = String::from("{");
    for (name, value) in [
        ("id", &resolve.id),
        ("series", &resolve.series),
        ("cmd", &resolve.cmd),
    ] {
        if let Some(value) = value {
            if out.len() > 1 {
                out.push(',');
            }
            out.push_str(&format!("\"{name}\":{}", Value::from(value.as_str())));
        }
    }
    out.push('}');
    out
}

/// autoHide's override: hidden, as a new row or on the one there is. None: an admin hid it already (not ours, so not
/// marked), or the id has no key this can write.
fn hide_override(c: &Connection, item_id: &str, now: u64) -> rusqlite::Result<Option<String>> {
    let Some(key) = override_key(item_id) else {
        return Ok(None);
    };
    let existing: Option<Option<i64>> = c
        .query_row(
            "SELECT hidden FROM content_overrides WHERE item_key = ?1",
            [&key],
            |r| r.get(0),
        )
        .optional()?;
    let at = sequelize_date(now);
    match existing {
        Some(hidden) if truthy(hidden) => return Ok(None),
        Some(_) => {
            c.execute(
                "UPDATE content_overrides SET hidden = 1, updatedAt = ?1 WHERE item_key = ?2",
                params![at, key],
            )?;
        }
        None => {
            c.execute(
                "INSERT INTO content_overrides (item_key, item_type, display_name, hidden, target_category_id, original_category_id, sort_order, createdAt, updatedAt) \
                 VALUES (?1, 'movie', NULL, 1, NULL, NULL, NULL, ?2, ?2)",
                params![key, at],
            )?;
        }
    }
    Ok(Some(key))
}

/// recordSuccess, after the caller's own "it played already" check: the count starts again, unless the title is
/// hidden by this.
pub fn succeeded(c: &mut Connection, s: &Success, now: u64) -> rusqlite::Result<()> {
    if s.item_id.is_empty() {
        return Ok(());
    }
    let kind = s.item_type.as_str();
    let profile = match s.profile_id {
        Some(profile) => profile,
        None => active_profile(c)?,
    };
    // Nothing to do is found with no write lock taken.
    let is_idle = |row: &Option<Stored>| {
        row.as_ref()
            .is_none_or(|r| truthy(r.auto_hidden) || r.failure_count.unwrap_or(0) == 0)
    };
    if is_idle(&find(c, profile, kind, &s.item_id)?) {
        return Ok(());
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found = find(&tx, profile, kind, &s.item_id)?;
    if is_idle(&found) {
        return Ok(());
    }
    if let Some(mut row) = found {
        start_over(&mut row);
        save(&tx, &row, now)?;
    }
    tx.commit()
}

/// The nightly clean-up (purgeStaleFailures): rows nobody touched for 30 days, but the hidden ones, which say why a
/// title is hidden. cleanup.rs does it, by this rule; it is here for the replay of Node's own run.
#[cfg(test)]
fn purge(c: &Connection, now: u64) -> rusqlite::Result<usize> {
    c.execute(
        "DELETE FROM stream_failures WHERE autoHidden = 0 AND updatedAt < ?1",
        [sequelize_date(now.saturating_sub(KEEP_MS))],
    )
}

// ---- the Admin routes ---------------------------------------------------------------------------------

fn not_here(why: &str) -> Refused {
    Refused::new(NOT_HERE, why)
}

/// A value of a type this does not read (a number in a text column) is not for here.
fn odd(error: rusqlite::Error) -> Refused {
    match error {
        rusqlite::Error::InvalidColumnType(..) | rusqlite::Error::FromSqlConversionFailure(..) => {
            not_here("an odd stored value")
        }
        other => Refused::from(other),
    }
}

fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

fn number<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "null".into(), |v| v.to_string())
}

fn flag(value: Option<i64>) -> &'static str {
    match value {
        None => "null",
        Some(0) => "false",
        Some(_) => "true",
    }
}

fn text(value: &Option<String>) -> String {
    value.as_deref().map_or_else(|| "null".into(), quoted)
}

fn date(value: &Option<String>) -> Result<String, Refused> {
    let Some(text) = value else {
        return Ok("null".into());
    };
    let ms = parse_sequelize_date(text).ok_or_else(|| not_here("an odd stored date"))?;
    Ok(quoted(&iso(ms)))
}

/// serializeFailure: the allowed fields, in this order; never `resolveParams` or the attempts themselves.
fn item_json(r: &Stored) -> Result<String, Refused> {
    let strikes = strikes_of(&attempts_of(r));
    let threshold = if r.item_type == "movie" && truthy(r.hideable) {
        Some(THRESHOLD)
    } else {
        None
    };
    Ok(format!(
        "{{\"id\":{},\"profileId\":{},\"itemType\":{},\"itemId\":{},\"title\":{},\"category\":{},\"failureCount\":{},\
         \"strikes\":{strikes},\"threshold\":{},\"lastStatus\":{},\"lastError\":{},\"upstreamHost\":{},\"hideable\":{},\
         \"autoHidden\":{},\"autoHiddenAt\":{},\"dismissed\":{},\"firstFailedAt\":{},\"lastFailedAt\":{}}}",
        r.id,
        r.profile_id,
        quoted(&r.item_type),
        quoted(&r.item_id),
        text(&r.title),
        text(&r.category),
        number(r.failure_count),
        number(threshold),
        number(r.last_status),
        text(&r.last_error),
        text(&r.upstream_host),
        flag(r.hideable),
        flag(r.auto_hidden),
        date(&r.auto_hidden_at)?,
        flag(r.dismissed),
        date(&r.first_failed_at)?,
        date(&r.last_failed_at)?,
    ))
}

/// What goes in the security log: the action and the item's key, nothing it holds.
fn event(who: &Admin, action: &str, row: &Stored) -> After {
    After::Event(Event {
        kind: "stream_failure_changed".into(),
        ip: who.ip.clone(),
        user_id: who.user,
        path: Some(format!("/api/admin/stream-failures/{}", row.id)),
        detail: Some(format!("{action} {}_{}", row.item_type, row.item_id)),
        user_agent: who.agent.clone(),
    })
}

fn not_found() -> Refused {
    Refused::new(404, "Not found")
}

/// GET `/api/admin/stream-failures?status=`: `status` is the query's value, None when it is not there. Newest
/// failure first, 500 at most.
pub fn list(c: &Connection, who: &Admin, status: Option<&str>) -> Result<Said, Refused> {
    must_be_admin(c, who)?;
    let (name, filter) = match status {
        Some("hidden") => ("hidden", " WHERE autoHidden = 1"),
        Some("all") => ("all", ""),
        _ => (
            "active",
            " WHERE dismissed = 0 AND autoHidden = 0 AND failureCount > 0",
        ),
    };
    let sql = format!(
        "SELECT {COLUMNS} FROM stream_failures{filter} ORDER BY lastFailedAt DESC LIMIT {LIST_MAX}"
    );
    let mut statement = c.prepare(&sql).map_err(odd)?;
    let rows = statement
        .query_map([], read)
        .map_err(odd)?
        .collect::<rusqlite::Result<Vec<Stored>>>()
        .map_err(odd)?;
    let items = rows.iter().map(item_json).collect::<Result<Vec<_>, _>>()?;
    Ok(Said::ok(format!(
        "{{\"status\":{},\"items\":[{}]}}",
        quoted(name),
        items.join(",")
    )))
}

/// POST `/api/admin/stream-failures/{id}/unhide`: only what this hid; the override this made goes (or just its
/// `hidden`, when an admin also renamed, moved or ordered it).
pub fn unhide(c: &mut Connection, who: &Admin, id: i64, now: u64) -> Result<Said, Refused> {
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(odd)?;
    must_be_admin(&tx, who)?;
    let mut row = by_id(&tx, id).map_err(odd)?.ok_or_else(not_found)?;
    if !truthy(row.auto_hidden) {
        return Err(Refused::new(409, NOT_HIDDEN));
    }
    let key = override_key(&row.item_id).ok_or_else(|| not_here("an id past 2^53"))?;
    let other: Option<bool> = tx
        .query_row(
            "SELECT display_name IS NOT NULL OR target_category_id IS NOT NULL OR sort_order IS NOT NULL \
             FROM content_overrides WHERE item_key = ?1",
            [&key],
            |r| r.get(0),
        )
        .optional()
        .map_err(odd)?;
    match other {
        Some(true) => {
            tx.execute(
                "UPDATE content_overrides SET hidden = 0, updatedAt = ?1 WHERE item_key = ?2",
                params![sequelize_date(now), key],
            )?;
        }
        Some(false) => {
            tx.execute("DELETE FROM content_overrides WHERE item_key = ?1", [&key])?;
        }
        None => {}
    }
    row.auto_hidden = Some(0);
    row.auto_hidden_at = None;
    start_over(&mut row);
    save(&tx, &row, now)?;
    drop_movie_pages(&tx, row.profile_id)?;
    let json = format!("{{\"success\":true,\"item\":{}}}", item_json(&row)?);
    let after = event(who, "unhide", &row);
    tx.commit()?;
    Ok(Said::ok(json).then(after).then(After::Overrides))
}

/// DELETE `/api/admin/stream-failures/{id}`: set aside; a new failed attempt opens it again.
pub fn dismiss(c: &mut Connection, who: &Admin, id: i64, now: u64) -> Result<Said, Refused> {
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(odd)?;
    must_be_admin(&tx, who)?;
    let before = by_id(&tx, id).map_err(odd)?.ok_or_else(not_found)?;
    let mut row = before.clone();
    row.dismissed = Some(1);
    start_over(&mut row);
    // Sequelize writes nothing when nothing differs.
    if row != before {
        save(&tx, &row, now)?;
    }
    let json = format!("{{\"success\":true,\"item\":{}}}", item_json(&row)?);
    let after = event(who, "dismiss", &row);
    tx.commit()?;
    Ok(Said::ok(json).then(after))
}

// ---- Test ----------------------------------------------------------------------------------------------

/// What a test needs from outside.
pub struct TestCtx<'a, S: ListSource> {
    pub db: &'a Mutex<Connection>,
    /// The provider, asked for the link again, for a person who waits.
    pub lists: &'a S,
    pub upstream: &'a Arc<Upstream>,
    /// What Node says about the provider (the answer stamp's `upstream`).
    pub facts: &'a Facts,
    /// Setting `homeNetworkStreams`: an address on the home network is reached only when it is on.
    pub home_network: bool,
    pub who: &'a Admin,
    /// Milliseconds since 1970 (`time::now_ms`).
    pub clock: fn() -> u64,
}

struct Probe {
    is_ok: bool,
    status: Option<u16>,
    error: Option<String>,
}

impl Probe {
    fn ok(status: u16) -> Probe {
        Probe {
            is_ok: true,
            status: Some(status),
            error: None,
        }
    }

    fn lost(status: Option<u16>, error: impl Into<String>) -> Probe {
        Probe {
            is_ok: false,
            status,
            error: Some(error.into()),
        }
    }
}

fn locked(db: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    db.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the test answers: `{ok, status, error?, item}`.
fn test_json(probe: &Probe, row: &Stored) -> Result<String, Refused> {
    let error = probe
        .error
        .as_deref()
        .map_or_else(String::new, |e| format!(",\"error\":{}", quoted(e)));
    Ok(format!(
        "{{\"ok\":{},\"status\":{}{error},\"item\":{}}}",
        probe.is_ok,
        number(probe.status),
        item_json(row)?
    ))
}

/// A parameter of `resolveParams` that is text, or not there; anything else is not for here.
fn param_text(params: &Value, name: &str) -> Result<Option<String>, Refused> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(not_here("an odd link parameter")),
    }
}

/// The question of `testFailure` for the provider: its operation and arguments, or the answer that needs none.
enum Question {
    Ask(&'static str, Value),
    Answer(Probe),
}

fn question_for(row: &Stored) -> Result<Question, Refused> {
    let params: Value = match &row.resolve_params {
        None => Value::Null,
        Some(text) => serde_json::from_str(text).map_err(|_| not_here("odd link parameters"))?,
    };
    let params = if params.is_null() {
        serde_json::json!({})
    } else {
        params
    };
    if !params.is_object() {
        return Err(not_here("odd link parameters"));
    }
    if row.item_type == "live" {
        return Ok(
            match param_text(&params, "cmd")?.filter(|c| !c.is_empty()) {
                None => Question::Answer(Probe::lost(None, NO_CMD)),
                Some(cmd) => Question::Ask("channel_link", serde_json::json!({ "cmd": cmd })),
            },
        );
    }
    let id = match params.get("id").filter(|v| !v.is_null()) {
        None => js_number(&row.item_id),
        Some(Value::String(text)) => js_number(text),
        Some(Value::Number(n)) => n.as_f64(),
        Some(_) => return Err(not_here("an odd link parameter")),
    };
    let cmd = param_text(&params, "cmd")?;
    let id = match id.filter(|n| n.fract() == 0.0 && n.abs() <= SAFE) {
        Some(n) => n as i64,
        // A portal is asked by the command alone.
        None if cmd.as_deref().is_some_and(|c| !c.is_empty()) => 0,
        None => return Ok(Question::Answer(Probe::lost(None, NO_ID))),
    };
    let series = param_text(&params, "series")?.unwrap_or_default();
    let is_series = !series.is_empty() && series != "0" && series != "false";
    let mut args = serde_json::json!({ "series": series, "id": id, "download": 0 });
    if let Some(cmd) = cmd {
        args["cmd"] = cmd.into();
    }
    Ok(Question::Ask(
        if is_series {
            "series_link"
        } else {
            "movie_link"
        },
        args,
    ))
}

/// `link?.js?.cmd ?? link?.cmd`, and the first http address in it.
fn link_address(link: &Value) -> Result<Option<String>, Refused> {
    let raw = link
        .get("js")
        .filter(|js| js.is_object())
        .and_then(|js| js.get("cmd"))
        .filter(|v| !v.is_null())
        .or_else(|| link.get("cmd").filter(|v| !v.is_null()));
    match raw {
        Some(Value::String(text)) => Ok(extract_http_url(text).map(String::from)),
        Some(Value::Array(_)) => Err(not_here("an odd link")),
        _ => Ok(None),
    }
}

/// POST `/api/admin/stream-failures/{id}/test`.
pub async fn test<S: ListSource>(x: &TestCtx<'_, S>, id: i64) -> Result<Said, Refused> {
    let row = {
        let c = locked(x.db);
        must_be_admin(&c, x.who)?;
        let row = by_id(&c, id).map_err(odd)?.ok_or_else(not_found)?;
        if active_profile(&c).map_err(odd)? != row.profile_id {
            let probe = Probe::lost(None, OTHER_PROFILE);
            return Ok(Said::ok(test_json(&probe, &row)?).then(event(x.who, "test", &row)));
        }
        row
    };
    let (op, args) = match question_for(&row)? {
        Question::Answer(probe) => {
            return Ok(Said::ok(test_json(&probe, &row)?).then(event(x.who, "test", &row)));
        }
        Question::Ask(op, args) => (op, args),
    };
    let address;
    let probe = match x.lists.ask(op, args).await {
        Reply::Ok(given) => {
            let link: Value = serde_json::from_str(&given.json).unwrap_or(Value::Null);
            address = link_address(&link)?;
            match &address {
                None => Probe::lost(None, "Portal did not return a stream URL"),
                Some(url) => probe_url(x, url).await,
            }
        }
        // The provider did not answer: nothing is known about the stream, so nothing is stored.
        Reply::Down => return away(x, &row, "The provider could not be reached"),
        Reply::Paused => {
            return away(
                x,
                &row,
                "The provider is not asked now: signing in was refused",
            );
        }
        Reply::Failed(status) => {
            let error = match status {
                Some(status) => format!("Request failed with status code {status}"),
                None => "The provider did not answer".into(),
            };
            let probe = Probe::lost(status, error);
            return Ok(Said::ok(test_json(&probe, &row)?).then(event(x.who, "test", &row)));
        }
    };
    let host = address.as_deref().and_then(host_of);
    let now = (x.clock)();
    let mut c = locked(x.db);
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(odd)?;
    must_be_admin(&tx, x.who)?;
    let Some(before) = by_id(&tx, id).map_err(odd)? else {
        return Err(Refused::new(500, "Test failed"));
    };
    let mut row = before.clone();
    if probe.is_ok {
        if !truthy(row.auto_hidden) {
            start_over(&mut row);
        }
    } else {
        row.last_status = probe.status.map(i64::from);
        row.last_error = probe.error.as_deref().map(sanitize_error);
        if host.is_some() {
            row.upstream_host = host;
        }
    }
    if row != before {
        save(&tx, &row, now)?;
    }
    let json = test_json(&probe, &row)?;
    let after = event(x.who, "test", &row);
    tx.commit().map_err(odd)?;
    Ok(Said::ok(json).then(after))
}

/// The answer of a test when the provider could not be asked.
fn away<S: ListSource>(x: &TestCtx<'_, S>, row: &Stored, why: &str) -> Result<Said, Refused> {
    let probe = Probe::lost(None, why);
    Ok(Said::ok(test_json(&probe, row)?).then(event(x.who, "test", row)))
}

/// probeUrl, the first call: the stream's first 4 KB, and for a playlist the first entry of it.
async fn probe_url<S: ListSource>(x: &TestCtx<'_, S>, address: &str) -> Probe {
    let Ok(mut url) = Url::parse(address) else {
        return Probe::lost(None, "Invalid URL");
    };
    for level in 0..=LEVELS {
        let (status, last, head) = match fetch(x, url).await {
            Ok(got) => got,
            Err(lost) => return lost,
        };
        if is_playlist(&head) && level < LEVELS {
            let Some(entry) = first_entry(&head) else {
                return Probe::lost(Some(status), "Playlist has no entries");
            };
            match last.join(entry) {
                Ok(next) => url = next,
                Err(_) => return Probe::lost(None, "Invalid URL"),
            }
            continue;
        }
        return Probe::ok(status);
    }
    Probe::lost(None, "Playlist has no entries")
}

fn is_playlist(head: &str) -> bool {
    head.trim_start_matches(is_js_space).starts_with("#EXTM3U")
}

/// The first line that is not empty and not a comment.
fn first_entry(head: &str) -> Option<&str> {
    head.split('\n')
        .map(js_trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// One GET with its redirects: the status, the address the answer came from and what was read of it (4 KB, as
/// the chunks came). A failed one is the whole answer of the test.
async fn fetch<S: ListSource>(x: &TestCtx<'_, S>, start: Url) -> Result<(u16, Url, String), Probe> {
    let mut headers = HeaderMap::new();
    headers.insert(header::USER_AGENT, HeaderValue::from_static(PLAYER));
    headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-4095"));
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    let mut url = start;
    for hop in 0..=REDIRECTS {
        let ask = Ask {
            method: Method::GET,
            url: &url,
            headers: headers.clone(),
            body: None,
            reach: Reach::Relay {
                home_network: x.home_network,
            },
            first_byte: Some(STEP),
        };
        let opened = tokio::time::timeout(STEP, x.upstream.open(ask, x.facts)).await;
        let got = match opened {
            Err(_) => return Err(Probe::lost(None, "timed out")),
            Ok(Err(failed)) => return Err(Probe::lost(None, sanitize_error(&failed.to_string()))),
            Ok(Ok(got)) => got,
        };
        let status = got.status.as_u16();
        let next = is_redirect(status)
            .then(|| got.headers.get(header::LOCATION))
            .flatten()
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        if let Some(next) = next {
            drop(got);
            if hop == REDIRECTS {
                return Err(Probe::lost(None, "Maximum number of redirects exceeded"));
            }
            url = url
                .join(&next)
                .map_err(|_| Probe::lost(None, "Invalid URL"))?;
            continue;
        }
        if !(200..400).contains(&status) {
            return Err(Probe::lost(
                Some(status),
                format!("Upstream returned HTTP {status}"),
            ));
        }
        let mut body = got.body;
        let mut bytes: Vec<u8> = Vec::new();
        let read = tokio::time::timeout(STEP, async {
            while bytes.len() < HEAD_BYTES {
                match body.frame().await {
                    None => return Ok(()),
                    Some(Err(error)) => return Err(error.to_string()),
                    Some(Ok(frame)) => {
                        if let Ok(data) = frame.into_data() {
                            bytes.extend_from_slice(&data);
                        }
                    }
                }
            }
            Ok(())
        })
        .await;
        drop(body);
        match read {
            Err(_) => return Err(Probe::lost(None, "timed out")),
            Ok(Err(error)) => return Err(Probe::lost(None, sanitize_error(&error))),
            Ok(Ok(())) => {}
        }
        return Ok((status, url, String::from_utf8_lossy(&bytes).into_owned()));
    }
    Err(Probe::lost(None, "Maximum number of redirects exceeded"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list_source::NO_SLOT;
    use crate::provider_door::Given;
    use crate::stream_events::account_of;
    use crate::upstream::{Limits, Resolver};
    use portalcast_base::testing::fill;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    const CASES: &str = include_str!("../../../tests/cases/stream-failures.json");
    const TABLES: [&str; 3] = ["stream_failures", "content_overrides", "content_cache"];
    const LIVE_BUCKET_MS: u64 = 10 * 60 * 1000;

    static CLOCK: AtomicU64 = AtomicU64::new(0);

    fn clock() -> u64 {
        CLOCK.load(Ordering::SeqCst)
    }

    fn database() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        c
    }

    fn admin() -> Admin {
        Admin {
            user: None,
            ip: "203.0.113.5".into(),
            agent: Some("a test".into()),
        }
    }

    fn dump(c: &Connection, table: &str) -> Value {
        let mut statement = c
            .prepare(&format!("SELECT * FROM `{table}` ORDER BY rowid"))
            .unwrap();
        let names: Vec<String> = statement.column_names().map(String::from).collect();
        let rows = statement
            .query_map([], |r| {
                let mut row = serde_json::Map::new();
                for (i, name) in names.iter().enumerate() {
                    let value = match r.get_ref(i)? {
                        rusqlite::types::ValueRef::Null => Value::Null,
                        rusqlite::types::ValueRef::Integer(n) => n.into(),
                        rusqlite::types::ValueRef::Real(f) => f.into(),
                        rusqlite::types::ValueRef::Text(t) => {
                            String::from_utf8_lossy(t).into_owned().into()
                        }
                        rusqlite::types::ValueRef::Blob(_) => Value::Null,
                    };
                    row.insert(name.clone(), value);
                }
                Ok(Value::Object(row))
            })
            .unwrap();
        Value::Array(rows.map(Result::unwrap).collect())
    }

    /// StreamFailures.ts `healthy`, as the caller of `failed` and `succeeded` keeps it (stream_events.rs).
    #[derive(Default)]
    struct Healthy(HashMap<String, u64>);

    fn attempt_of(meta: &Value, token: Option<&str>, now: u64) -> String {
        let base = meta
            .get("attemptId")
            .and_then(Value::as_str)
            .or(token)
            .unwrap_or("unknown");
        if meta["itemType"] == "live" {
            format!("{base}@{}", now / LIVE_BUCKET_MS)
        } else {
            base.to_string()
        }
    }

    #[tokio::test]
    async fn every_step_of_nodes_own_run_is_repeated() {
        let data: Value = serde_json::from_str(CASES).unwrap();
        let db = Mutex::new(database());
        fill(&locked(&db), &data["start"]);
        // The profiles of the recorded run (the first one active), which its tables do not carry.
        locked(&db)
            .execute_batch(
                "INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) \
                 VALUES (1, 'First', '{}', 1, 1, '', ''), (2, 'Second', '{}', 0, 1, '', '')",
            )
            .unwrap();
        let mut want: HashMap<&str, Value> = TABLES
            .iter()
            .map(|t| (*t, data["start"][*t].clone()))
            .collect();
        let mut healthy = Healthy::default();
        let upstream = Upstream::new(Arc::new(Resolver::default()), Limits::IMAGES);
        let facts = Facts::default();
        let mut hidden = 0;
        let steps = data["steps"].as_array().unwrap();
        for step in steps {
            let name = step["name"].as_str().unwrap();
            let now = step["at"].as_u64().unwrap();
            CLOCK.store(now, Ordering::SeqCst);
            match step["op"].as_str().unwrap() {
                "failed" | "succeeded" => {
                    let meta = &step["meta"];
                    let token = step["token"].as_str();
                    let is_counted = Success::from_json(&json!({ "meta": meta })).is_some();
                    let attempt = attempt_of(meta, token, now);
                    let until = healthy.0.get(&attempt).copied().filter(|t| *t > now);
                    if is_counted && step["op"] == "failed" {
                        if meta["itemType"] == "live" || until.is_none() {
                            healthy.0.remove(&attempt);
                            let said = json!({
                                "attempt": attempt, "meta": meta, "status": step["status"],
                                "error": step["error"], "host": step["host"], "account": step["account"],
                            });
                            let f = Failure::from_json(&said).unwrap();
                            let made = failed(&mut locked(&db), &f, now).unwrap();
                            hidden += usize::from(made.is_some());
                        }
                    } else if is_counted && until.is_none() {
                        let ttl = if meta["itemType"] == "live" {
                            LIVE_BUCKET_MS
                        } else {
                            6 * 3_600_000
                        };
                        healthy.0.insert(attempt, now + ttl);
                        let s = Success::from_json(&json!({ "meta": meta })).unwrap();
                        succeeded(&mut locked(&db), &s, now).unwrap();
                    }
                }
                "route" => {
                    let url = step["url"].as_str().unwrap();
                    let (path, query) = url.split_once('?').unwrap_or((url, ""));
                    let who = if step["admin"] == true {
                        admin()
                    } else {
                        Admin {
                            user: Some(7),
                            ..admin()
                        }
                    };
                    let id = crate::admin::part(path, 3).map_or(0, |p| id_of(&p));
                    let status = query.strip_prefix("status=");
                    let method = step["method"].as_str().unwrap();
                    let answer = match (method, path.ends_with("/unhide"), path.ends_with("/test"))
                    {
                        ("GET", ..) => list(&locked(&db), &who, status),
                        ("POST", true, _) => unhide(&mut locked(&db), &who, id, now),
                        ("POST", _, true) => {
                            let ctx = TestCtx {
                                db: &db,
                                lists: &Nobody,
                                upstream: &upstream,
                                facts: &facts,
                                home_network: false,
                                who: &who,
                                clock,
                            };
                            test(&ctx, id).await
                        }
                        _ => dismiss(&mut locked(&db), &who, id, now),
                    };
                    let said = answer.unwrap_or_else(Said::from);
                    assert_eq!(said.status, step["status"], "{name}");
                    assert_eq!(said.json, step["text"].as_str().unwrap(), "{name}");
                    // Every change names itself, a refusal and a list change nothing.
                    let is_change = said.status == 200 && method != "GET";
                    let events = said
                        .after
                        .iter()
                        .filter(|a| matches!(a, After::Event(_)))
                        .count();
                    assert_eq!(events, usize::from(is_change), "{name}");
                }
                "sql" => {
                    let sql = step["sql"].as_str().unwrap();
                    locked(&db).execute_batch(sql).unwrap();
                }
                "purge" => {
                    let removed = purge(&locked(&db), now).unwrap();
                    assert_eq!(
                        removed,
                        step["removed"].as_u64().unwrap() as usize,
                        "{name}"
                    );
                }
                other => panic!("{other}"),
            }
            for (table, rows) in step["tables"].as_object().unwrap() {
                want.insert(
                    TABLES.iter().find(|t| **t == table.as_str()).unwrap(),
                    rows.clone(),
                );
            }
            for table in TABLES {
                assert_eq!(dump(&locked(&db), table), want[table], "{name}: {table}");
            }
        }
        // The list of auto hides: film 10, the renamed 13, the moved 17, and 40 once two accounts met it.
        assert_eq!(hidden, 4);
    }

    fn find_override(c: &Connection, key: &str) -> Option<i64> {
        c.query_row(
            "SELECT hidden FROM content_overrides WHERE item_key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
    }

    /// A provider that must not be asked.
    struct Nobody;

    impl ListSource for Nobody {
        async fn ask(&self, op: &'static str, _args: Value) -> Reply {
            panic!("asked {op}");
        }

        fn slot(&self) -> u64 {
            NO_SLOT
        }
    }

    enum Script {
        Down,
        Paused,
        Failed(Option<u16>),
        Ok(&'static str),
    }

    /// A provider that answers as told and notes what it was asked.
    struct Scripted {
        script: Script,
        asked: Mutex<Vec<(String, Value)>>,
    }

    impl ListSource for Scripted {
        async fn ask(&self, op: &'static str, args: Value) -> Reply {
            self.asked.lock().unwrap().push((op.into(), args));
            match &self.script {
                Script::Down => Reply::Down,
                Script::Paused => Reply::Paused,
                Script::Failed(status) => Reply::Failed(*status),
                Script::Ok(json) => Reply::Ok(Given {
                    json: (*json).into(),
                    slot: Some(0),
                }),
            }
        }

        fn slot(&self) -> u64 {
            0
        }
    }

    fn failure(item_id: &str, attempt: &str, status: Option<u16>, away: bool) -> Failure {
        Failure {
            profile_id: Some(1),
            item_type: ItemType::Movie,
            item_id: item_id.into(),
            attempt: attempt.into(),
            account: None,
            status,
            error: "gone".into(),
            host: Some("cdn.invalid".into()),
            label: Some("A Quiet Harbour".into()),
            category: None,
            resolve: Some(ResolveParams {
                id: Some(item_id.into()),
                series: Some("0".into()),
                cmd: Some("a-command".into()),
            }),
            hideable: Some(true),
            provider_away: away,
        }
    }

    #[test]
    fn a_title_is_not_hidden_while_the_provider_is_away() {
        let mut c = database();
        let now = 1_800_000_000_000;
        for (n, status) in [Some(404), Some(404), Some(404), Some(404)]
            .into_iter()
            .enumerate()
        {
            let made = failed(
                &mut c,
                &failure("10", &format!("a{n}"), status, true),
                now + n as u64,
            )
            .unwrap();
            assert_eq!(made, None);
        }
        let row = find(&c, 1, "movie", "10").unwrap().unwrap();
        assert_eq!(
            (row.failure_count, strikes_of(&attempts_of(&row))),
            (Some(4), 0)
        );
        assert_eq!(find_override(&c, "movie_10"), None);
        // The provider is back: three gone answers hide it, the third of them.
        for n in 0..2 {
            assert_eq!(
                failed(
                    &mut c,
                    &failure("10", &format!("b{n}"), Some(410), false),
                    now + 100 + n
                )
                .unwrap(),
                None
            );
        }
        let made = failed(&mut c, &failure("10", "b2", Some(404), false), now + 200).unwrap();
        assert_eq!(made.map(|h| h.key), Some("movie_10".into()));
        assert_eq!(find_override(&c, "movie_10"), Some(1));
    }

    #[test]
    fn one_account_hides_nothing_for_the_others() {
        let mut c = database();
        c.execute_batch(
            "INSERT INTO users (id, email, isActive, createdAt, updatedAt) VALUES (1, 'a@x.invalid', 1, '', ''), (2, 'b@x.invalid', 1, '', '')",
        )
        .unwrap();
        let now = 1_800_000_000_000;
        let of = |n: usize, label: &str| Failure {
            account: Some(account_of(label)),
            ..failure("10", &format!("a{n}"), Some(404), false)
        };
        for n in 0..5 {
            assert_eq!(failed(&mut c, &of(n, "a@x.invalid"), now).unwrap(), None);
        }
        // A file that is not known to be the film's, of somebody else: noted, no strike.
        let other = Failure {
            hideable: Some(false),
            ..of(6, "b@x.invalid")
        };
        assert_eq!(failed(&mut c, &other, now).unwrap(), None);
        let row = find(&c, 1, "movie", "10").unwrap().unwrap();
        let attempts = attempts_of(&row);
        assert_eq!((row.failure_count, strikes_of(&attempts)), (Some(6), 5));
        assert!(
            !row.attempts.unwrap().contains("x.invalid"),
            "no address is kept"
        );
        assert!(
            failed(&mut c, &of(7, "b@x.invalid"), now)
                .unwrap()
                .is_some()
        );
        // The only one who could play it: three strikes, as ever.
        let mut c = database();
        for n in 0..3 {
            let made = failed(&mut c, &of(n, "a@x.invalid"), now).unwrap();
            assert_eq!(made.is_some(), n == 2);
        }
    }

    #[test]
    fn what_cannot_be_counted_is_left_alone() {
        let mut c = database();
        let mut f = failure("", "a", Some(404), false);
        assert_eq!(failed(&mut c, &f, 1).unwrap(), None);
        f.item_id = "1".into();
        failed(&mut c, &f, 1_800_000_000_000).unwrap();
        // No profile in the call and none active: profile 0.
        f.profile_id = None;
        f.item_id = "2".into();
        failed(&mut c, &f, 1_800_000_000_000).unwrap();
        assert!(find(&c, 0, "movie", "2").unwrap().is_some());
        assert!(
            Failure::from_json(&json!({ "attempt": "a", "meta": { "itemType": "movie" } }))
                .is_none()
        );
        assert!(
            Failure::from_json(
                &json!({ "attempt": "a", "meta": { "itemType": "show", "itemId": "1" } })
            )
            .is_none()
        );
        assert!(
            Failure::from_json(&json!({ "meta": { "itemType": "movie", "itemId": "1" } }))
                .is_none()
        );
    }

    #[test]
    fn text_is_cut_as_javascript_cuts_it() {
        assert_eq!(
            sanitize_error("connect to http://cdn.invalid:80/a?b=c failed, https://x.invalid/ too"),
            "connect to http://cdn.invalid:80/… failed, https://x.invalid too"
        );
        assert_eq!(
            sanitize_error("rtsp://u:pw@cdn.invalid/a?token=t failed, password: pw"),
            "rtsp://cdn.invalid/… failed, password: …"
        );
        assert_eq!(sanitize_error(&"é".repeat(400)).chars().count(), 300);
        assert_eq!(sanitize_error(&"😀".repeat(200)).chars().count(), 150);
        assert_eq!(
            host_of("run ffmpeg HTTP://Cdn.INVALID:8080/a b"),
            Some("cdn.invalid:8080".into())
        );
        assert_eq!(
            host_of("https://cdn.invalid:443/a"),
            Some("cdn.invalid".into())
        );
        assert_eq!(host_of("no address"), None);
        assert_eq!(
            extract_http_url("ffmpeg 'http://a.invalid/x y'"),
            Some("http://a.invalid/x")
        );
        assert_eq!(extract_http_url("ffmpeg HTTP://a.invalid/x"), None);
    }

    #[test]
    fn ids_are_read_as_javascript_reads_them() {
        for (text, want) in [
            ("12", 12),
            (" 12 ", 12),
            ("1e1", 10),
            ("0x10", 16),
            ("abc", 0),
            ("0", 0),
            ("-3", 0),
            ("1.5", 0),
            ("", 0),
            ("Infinity", 0),
            ("1e400", 0),
        ] {
            assert_eq!(id_of(text), want, "{text:?}");
        }
        for (id, want) in [
            ("090", Some("movie_90")),
            ("7abc", Some("movie_7")),
            ("abc", Some("movie_abc")),
            ("-0", Some("movie_0")),
            ("+5", Some("movie_5")),
            ("-5", Some("movie_-5")),
            ("0x1F", Some("movie_31")),
            (" 12", Some("movie_12")),
            ("1e3", Some("movie_1")),
            ("0x", Some("movie_0x")),
            ("99999999999999999999", None),
        ] {
            assert_eq!(override_key(id).as_deref(), want, "{id:?}");
        }
    }

    #[test]
    fn a_playlist_is_followed_by_its_first_entry() {
        assert!(is_playlist("\u{feff}\n #EXTM3U\n"));
        assert!(!is_playlist("<html>"));
        assert_eq!(
            first_entry("#EXTM3U\r\n#EXT-X-VERSION:3\r\n\r\n  low/index.m3u8  \r\nhigh.m3u8"),
            Some("low/index.m3u8")
        );
        assert_eq!(first_entry("#EXTM3U\n#EXTINF:1\n"), None);
        let base = Url::parse("http://cdn.invalid/a/b.m3u8").unwrap();
        assert_eq!(
            base.join("low/c.m3u8").unwrap().as_str(),
            "http://cdn.invalid/a/low/c.m3u8"
        );
    }

    fn with_row(resolve: &str, item_type: &str) -> Mutex<Connection> {
        let c = database();
        c.execute_batch(
            "INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) VALUES (1, 'First', '{}', 1, 1, '', '')",
        )
        .unwrap();
        c.execute(
            "INSERT INTO stream_failures (id, profileId, itemType, itemId, title, failureCount, attemptTokens, lastStatus, lastError, resolveParams, hideable, autoHidden, dismissed, createdAt, updatedAt) \
             VALUES (1, 1, ?1, '10', 'A Quiet Harbour', 2, '[\"d:a\",\"b\"]', 404, 'before', ?2, 1, 0, 0, '2026-12-22 10:00:00.000 +00:00', '2026-12-22 10:00:00.000 +00:00')",
            params![item_type, resolve],
        )
        .unwrap();
        Mutex::new(c)
    }

    async fn tested(db: &Mutex<Connection>, lists: &Scripted, home_network: bool) -> Said {
        let upstream = Upstream::new(Arc::new(Resolver::default()), Limits::IMAGES);
        let facts = Facts::default();
        let who = admin();
        CLOCK.store(1_800_000_000_000, Ordering::SeqCst);
        let ctx = TestCtx {
            db,
            lists,
            upstream: &upstream,
            facts: &facts,
            home_network,
            who: &who,
            clock,
        };
        test(&ctx, 1).await.unwrap_or_else(Said::from)
    }

    fn scripted(script: Script) -> Scripted {
        Scripted {
            script,
            asked: Mutex::default(),
        }
    }

    fn updated(db: &Mutex<Connection>) -> (Option<String>, Option<String>, String) {
        locked(db)
            .query_row(
                "SELECT lastError, upstreamHost, updatedAt FROM stream_failures WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn a_provider_that_did_not_answer_changes_no_row() {
        let db = with_row(r#"{"id":"10","series":"0","cmd":"a-command"}"#, "movie");
        for (script, why) in [
            (Script::Down, "The provider could not be reached"),
            (
                Script::Paused,
                "The provider is not asked now: signing in was refused",
            ),
            (Script::Failed(None), "The provider did not answer"),
            (
                Script::Failed(Some(404)),
                "Request failed with status code 404",
            ),
        ] {
            let lists = scripted(script);
            let said = tested(&db, &lists, false).await;
            assert_eq!(said.status, 200);
            assert!(said.json.starts_with("{\"ok\":false,"), "{}", said.json);
            assert!(
                said.json.contains(&format!("\"error\":\"{why}\"")),
                "{}",
                said.json
            );
            assert_eq!(
                updated(&db),
                (
                    Some("before".into()),
                    None,
                    "2026-12-22 10:00:00.000 +00:00".into()
                )
            );
            let asked = lists.asked.lock().unwrap();
            assert_eq!(asked[0].0, "movie_link");
            assert_eq!(
                asked[0].1,
                json!({ "series": "0", "id": 10, "download": 0, "cmd": "a-command" })
            );
        }
    }

    #[tokio::test]
    async fn the_provider_is_asked_as_node_asks() {
        let series = r#"{"id":"501","series":"9"}"#;
        let db = with_row(series, "episode");
        let lists = scripted(Script::Down);
        tested(&db, &lists, false).await;
        assert_eq!(
            lists.asked.lock().unwrap()[0],
            (
                "series_link".to_string(),
                json!({ "series": "9", "id": 501, "download": 0 })
            )
        );
        let db = with_row(r#"{"cmd":"live-cmd"}"#, "live");
        let lists = scripted(Script::Down);
        tested(&db, &lists, false).await;
        assert_eq!(
            lists.asked.lock().unwrap()[0],
            ("channel_link".to_string(), json!({ "cmd": "live-cmd" }))
        );
        // No command: nobody is asked, nothing is stored.
        let db = with_row("{}", "live");
        let lists = scripted(Script::Down);
        let said = tested(&db, &lists, false).await;
        assert!(
            said.json.contains("No channel cmd recorded"),
            "{}",
            said.json
        );
        assert!(lists.asked.lock().unwrap().is_empty());
        // An id of the row's own when the parameters have none.
        let db = with_row("null", "movie");
        let lists = scripted(Script::Down);
        tested(&db, &lists, false).await;
        assert_eq!(
            lists.asked.lock().unwrap()[0].1,
            json!({ "series": "", "id": 10, "download": 0 })
        );
        // An id that is no number: the command says it, and without one there is nothing to ask.
        let db = with_row(r#"{"id":"12:3","cmd":"/media/12.mpg"}"#, "movie");
        let lists = scripted(Script::Down);
        tested(&db, &lists, false).await;
        assert_eq!(
            lists.asked.lock().unwrap()[0].1,
            json!({ "series": "", "id": 0, "download": 0, "cmd": "/media/12.mpg" })
        );
        let db = with_row(r#"{"id":"12:3"}"#, "movie");
        let lists = scripted(Script::Down);
        let said = tested(&db, &lists, false).await;
        assert_eq!(said.status, 200);
        assert!(said.json.contains("No usable id"), "{}", said.json);
        assert!(lists.asked.lock().unwrap().is_empty());
        // Parameters this does not read are Node's.
        let db = with_row(r#"{"id":[1]}"#, "movie");
        let said = tested(&db, &scripted(Script::Down), false).await;
        assert_eq!(said.status, NOT_HERE);
    }

    #[tokio::test]
    async fn no_link_is_an_answer_and_is_stored() {
        let db = with_row(r#"{"id":"10","series":"0"}"#, "movie");
        let said = tested(
            &db,
            &scripted(Script::Ok(r#"{"js":{"cmd":"ffmpeg "}}"#)),
            false,
        )
        .await;
        assert_eq!(said.status, 200);
        assert!(said.json.starts_with(r#"{"ok":false,"status":null,"error":"Portal did not return a stream URL","item":{"id":1,"#), "{}", said.json);
        assert_eq!(
            updated(&db).0.as_deref(),
            Some("Portal did not return a stream URL")
        );
        assert_eq!(
            said.after
                .iter()
                .filter(|a| matches!(a, After::Event(_)))
                .count(),
            1
        );
    }

    /// The home network is not reached unless streams may reach it, and the answer says where, never which.
    #[tokio::test]
    async fn the_test_does_not_reach_the_home_network() {
        let db = with_row(r#"{"id":"10","series":"0"}"#, "movie");
        let link =
            Script::Ok(r#"{"js":{"cmd":"ffmpeg http://192.168.1.50:8080/user/secret/10.mp4"}}"#);
        let said = tested(&db, &scripted(link), false).await;
        assert_eq!(said.status, 200);
        assert!(
            said.json
                .contains(r#""ok":false,"status":null,"error":"leads to the home network""#),
            "{}",
            said.json
        );
        assert!(
            said.json.contains(r#""upstreamHost":"192.168.1.50:8080""#),
            "{}",
            said.json
        );
        for leak in ["secret", "10.mp4", "http://"] {
            assert!(!said.json.contains(leak), "{leak}");
        }
        assert_eq!(updated(&db).0.as_deref(), Some("leads to the home network"));
    }

    #[tokio::test]
    async fn only_an_admin_who_is_one_now_may_change_anything() {
        let db = with_row(r#"{"id":"10","series":"0"}"#, "movie");
        locked(&db).execute_batch("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (7, 'a@example.org', 'user', 1, '', '')").unwrap();
        let user = Admin {
            user: Some(7),
            ..admin()
        };
        let upstream = Upstream::new(Arc::new(Resolver::default()), Limits::IMAGES);
        let facts = Facts::default();
        let ctx = TestCtx {
            db: &db,
            lists: &Nobody,
            upstream: &upstream,
            facts: &facts,
            home_network: false,
            who: &user,
            clock,
        };
        assert_eq!(
            test(&ctx, 1).await.err(),
            Some(Refused::new(403, "Forbidden"))
        );
        let mut c = locked(&db);
        for result in [
            dismiss(&mut c, &user, 1, 1).err(),
            unhide(&mut c, &user, 1, 1).err(),
        ] {
            assert_eq!(result, Some(Refused::new(403, "Forbidden")));
        }
        assert_eq!(
            list(&c, &user, None).err(),
            Some(Refused::new(403, "Forbidden"))
        );
        assert_eq!(dump(&c, "stream_failures")[0]["dismissed"], 0);
    }

    #[test]
    fn what_is_set_aside_comes_back_and_the_purge_keeps_hidden_ones() {
        let mut c = database();
        let now = 1_800_000_000_000;
        failed(&mut c, &failure("10", "a", Some(500), false), now).unwrap();
        let said = dismiss(&mut c, &admin(), 1, now + 1).unwrap();
        assert!(said.json.contains("\"dismissed\":true"));
        assert_eq!(
            list(&c, &admin(), None).unwrap().json,
            r#"{"status":"active","items":[]}"#
        );
        failed(&mut c, &failure("10", "b", Some(500), false), now + 2).unwrap();
        assert!(
            list(&c, &admin(), None)
                .unwrap()
                .json
                .contains("\"itemId\":\"10\"")
        );
        c.execute(
            "UPDATE stream_failures SET updatedAt = '2000-01-01 00:00:00.000 +00:00'",
            [],
        )
        .unwrap();
        assert_eq!(purge(&c, now).unwrap(), 1);
    }
}
