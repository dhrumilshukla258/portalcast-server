//! The provider's lists as the database keeps them: the cache table's values (services/xtreamCache.ts,
//! stored form and expiry), the channel and category tables (infra/storage.ts), the episode index
//! (content/episodeIndex.ts) and the key of a value kept per profile (config/profileSlots.ts).
//! rust/tests/cases/list-store.json is recorded from Node's own functions (gen-list-store.ts).
//!
//! Differences from Node, on purpose:
//! - A value over 2,047 UTF-16 units is packed with zlib at level 6 as Node does, but Rust's bytes
//!   differ from Node's. A write of the text already stored changes only the expiry: bytes that
//!   differ would count as a change for the catalog log, every app would fetch the list again.
//! - Channels and categories are replaced in one IMMEDIATE transaction, not delete then insert; an
//!   empty list is refused (`Empty::Nothing`), where Node would delete everything.
//! - A row with a value Node's SQL escaping would handle in a way not recorded here (an array or an
//!   object in a column, a number past 2^53, text holding a NUL) is refused (`Odd`): Node's to judge.
//! - Bulk writes (`replace_*`, `add_genres`) leave `updatedAt` as it was on a known row, as Node's
//!   do; `upsert_genre` sets it and keeps `createdAt`.

#![allow(dead_code)] // wired by the lead

use crate::time::{now_ms, parse_sequelize_date, sequelize_date};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use rusqlite::types::{Type, Value as Sql, ValueRef};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, PoisonError};

/// services/xtreamCache.ts TTL_MS.
pub const TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// services/xtreamCache.ts COMPRESS_MIN, in UTF-16 units (`raw.length`).
const COMPRESS_MIN: usize = 2048;
/// `Number.isSafeInteger` and exact integers: 2^53.
const SAFE: i64 = 1 << 53;

/// A value or row this does not handle (see the module notes).
#[derive(Debug, PartialEq)]
pub struct Odd(pub &'static str);

impl std::fmt::Display for Odd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a value this leaves to Node: {}", self.0)
    }
}

impl std::error::Error for Odd {}

/// Why a replacement did not happen. Nothing was changed.
#[derive(Debug)]
pub enum Empty {
    /// The list is empty.
    Nothing,
    /// A row holds something Node judges.
    Odd(Odd),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for Empty {
    fn from(e: rusqlite::Error) -> Self {
        Empty::Db(e)
    }
}

impl From<Odd> for Empty {
    fn from(o: Odd) -> Self {
        Empty::Odd(o)
    }
}

fn conversion(column: usize, kind: Type, why: &'static str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, kind, Box::new(Odd(why)))
}

// ---- the cache table ----

#[derive(Debug, PartialEq, Eq)]
pub enum Wrote {
    /// The text was stored already: only the expiry moved.
    Same,
    Changed,
}

/// A stored value as it reads: the text (not checked to be JSON) and whether its time has passed.
#[derive(Debug, PartialEq, Eq)]
pub struct Held {
    pub json: String,
    pub stale: bool,
}

pub fn pack(raw: &str) -> Vec<u8> {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::new(6));
    // Writing to a Vec cannot fail.
    let _ = z.write_all(raw.as_bytes());
    z.finish().unwrap_or_default()
}

fn unpack(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    ZlibDecoder::new(bytes).read_to_end(&mut out).ok()?;
    Some(out)
}

/// `raw.length >= COMPRESS_MIN`: JavaScript counts UTF-16 units.
pub fn is_packed(raw: &str) -> bool {
    raw.encode_utf16().nth(COMPRESS_MIN - 1).is_some()
}

/// The value as Node's `decodeCacheValue` reads it: None when there is no text to read (null,
/// bytes that do not unpack); an error for a stored type Node would print differently.
fn decoded(v: ValueRef<'_>) -> Result<Option<String>, rusqlite::Error> {
    Ok(match v {
        ValueRef::Null => None,
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => unpack(b).map(|u| String::from_utf8_lossy(&u).into_owned()),
        ValueRef::Integer(n) => Some(n.to_string()),
        ValueRef::Real(_) => return Err(conversion(0, Type::Real, "a real in a cache value")),
    })
}

/// The cache value of `key` at the time `now` (ms): None when there is none or it cannot be
/// read, as Node's `getWithStaleness` gives `undefined`. A value past its time is returned with
/// `stale`, as Node does; the caller decides.
pub fn read_at(c: &Connection, key: &str, now: u64) -> rusqlite::Result<Option<Held>> {
    let row = c
        .query_row(
            "SELECT value, expiresAt FROM xtream_cache WHERE key = ?1",
            [key],
            |r| {
                let text = decoded(r.get_ref(0)?)?;
                let stale = match r.get_ref(1)? {
                    // `null < new Date()`: null is 0.
                    ValueRef::Null => true,
                    ValueRef::Text(t) => {
                        let text = std::str::from_utf8(t)
                            .map_err(|_| conversion(1, Type::Text, "an expiry"))?;
                        let at = parse_sequelize_date(text).ok_or_else(|| {
                            conversion(1, Type::Text, "an expiry of another form")
                        })?;
                        at < now
                    }
                    _ => return Err(conversion(1, Type::Null, "an expiry that is not text")),
                };
                Ok((text, stale))
            },
        )
        .optional()?;
    Ok(row.and_then(|(text, stale)| text.map(|json| Held { json, stale })))
}

/// `read_at` now.
pub fn read(c: &Connection, key: &str) -> rusqlite::Result<Option<Held>> {
    read_at(c, key, now_ms())
}

/// `xtreamCache.set`: the text stored for 24 hours from `now` (ms). When the stored text is this
/// one in the form it would be written in, only `expiresAt` is updated; the value column is not
/// touched, so the catalog log sees no change.
pub fn write(c: &Connection, key: &str, json: &str, now: u64) -> rusqlite::Result<Wrote> {
    let expires = sequelize_date(now + TTL_MS);
    let packed = is_packed(json);
    let stored: Option<Sql> = c
        .query_row(
            "SELECT value FROM xtream_cache WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()?;
    let same_form = match &stored {
        Some(Sql::Text(t)) if !packed => t.as_str() == json,
        Some(Sql::Blob(b)) if packed => unpack(b).is_some_and(|u| u.as_slice() == json.as_bytes()),
        _ => false,
    };
    if same_form {
        // Only while the value is still the one compared: a writer in between makes it a change.
        let touched = c.execute(
            "UPDATE xtream_cache SET expiresAt = ?1 WHERE key = ?2 AND value = ?3",
            params![expires, key, stored],
        )?;
        if touched == 1 {
            return Ok(Wrote::Same);
        }
    }
    let value = if packed {
        Sql::Blob(pack(json))
    } else {
        Sql::Text(json.to_string())
    };
    c.execute(
        "INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?1, ?2, ?3) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, expiresAt = excluded.expiresAt",
        params![key, value, expires],
    )?;
    Ok(Wrote::Changed)
}

/// `xtreamCache.delete`: whether there was a value.
pub fn remove(c: &Connection, key: &str) -> rusqlite::Result<bool> {
    Ok(c.execute("DELETE FROM xtream_cache WHERE key = ?1", [key])? > 0)
}

/// config/profileSlots.ts `profileKey`: a stored value about the portal itself, per profile.
pub fn profile_key(key: &str, slot: u64) -> String {
    if slot == 0 {
        key.to_string()
    } else {
        format!("{key}@{slot}")
    }
}

/// `isNativeSeriesSource` without its ten-minute memory: whether the portal's series come natively.
/// None when the stored value cannot be read (Node would throw).
pub fn native_series_source(c: &Connection, slot: u64) -> rusqlite::Result<Option<bool>> {
    let key = profile_key("portal_series_source", slot);
    let Some(held) = read_at(c, &key, 0)? else {
        // No row is false; a row with no text is Node's to judge.
        let there: Option<i64> = c
            .query_row("SELECT 1 FROM xtream_cache WHERE key = ?1", [&key], |r| {
                r.get(0)
            })
            .optional()?;
        return Ok(there.is_none().then_some(false));
    };
    Ok(serde_json::from_str::<Value>(&held.json)
        .ok()
        .map(|v| v == "native"))
}

// ---- values for the channel and category tables ----

/// A JSON value as the column gets it from Sequelize's escaping and SQLite's column types.
fn cell(v: Option<&Value>) -> Result<Sql, Odd> {
    Ok(match v {
        None | Some(Value::Null) => Sql::Null,
        Some(Value::Bool(b)) => Sql::Integer(i64::from(*b)),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(i) if i.unsigned_abs() <= SAFE.unsigned_abs() => Sql::Integer(i),
            Some(_) => return Err(Odd("a number past 2^53")),
            None => match n.as_f64() {
                // JavaScript has one kind of number: 2.0 is 2.
                Some(f) if f.fract() == 0.0 && f.abs() <= SAFE as f64 => Sql::Integer(f as i64),
                Some(f) if f.fract() != 0.0 && f.is_finite() => Sql::Real(f),
                _ => return Err(Odd("a number past 2^53")),
            },
        },
        Some(Value::String(s)) if !s.contains('\0') => Sql::Text(s.clone()),
        Some(Value::String(_)) => return Err(Odd("text holding a NUL")),
        Some(Value::Array(_) | Value::Object(_)) => return Err(Odd("a list or an object")),
    })
}

/// `${v}` in a template: how an id reaches its key.
fn js_text(v: Option<&Value>) -> Result<String, Odd> {
    Ok(match v {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => match cell(Some(&Value::Number(n.clone())))? {
            Sql::Integer(i) => i.to_string(),
            _ => return Err(Odd("a fractional id")),
        },
        Some(Value::Array(_) | Value::Object(_)) => {
            return Err(Odd("a list or an object as an id"));
        }
    })
}

fn prefix(profile: Option<i64>) -> String {
    profile.map_or(String::new(), |p| format!("{p}_"))
}

// ---- genres ----

/// A row of `genres` as `readGenres` gives it (its `id` without the profile and type).
#[derive(Clone, Debug, PartialEq)]
pub struct Genre {
    pub id: String,
    pub title: Value,
    pub number: Value,
    pub alias: Value,
    pub censored: Value,
    /// The `type` column: channel, movie or series.
    pub kind: String,
    pub profile_id: Option<i64>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

fn json_of(v: ValueRef<'_>, column: usize) -> rusqlite::Result<Value> {
    Ok(match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => n.into(),
        ValueRef::Real(f) if f.fract() == 0.0 && f.abs() <= SAFE as f64 => (f as i64).into(),
        ValueRef::Real(f) => Value::from(f),
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned().into(),
        ValueRef::Blob(_) => return Err(conversion(column, Type::Blob, "bytes in a genre")),
    })
}

fn text_of(v: ValueRef<'_>, column: usize) -> rusqlite::Result<Option<String>> {
    match v {
        ValueRef::Null => Ok(None),
        ValueRef::Text(t) => Ok(Some(String::from_utf8_lossy(t).into_owned())),
        _ => Err(conversion(
            column,
            Type::Null,
            "a genre field that is not text",
        )),
    }
}

/// The id as `readGenres` shows it: `.replace(/^\d+_<kind>_/, "").replace(/^<kind>_/, "")`.
fn strip_id(id: &str, kind: &str) -> String {
    let digits = id.bytes().take_while(u8::is_ascii_digit).count();
    // `\d+` wants a digit at least.
    let after_profile = if digits > 0 { &id[digits..] } else { "" };
    let rest = after_profile
        .strip_prefix('_')
        .and_then(|r| r.strip_prefix(kind))
        .and_then(|r| r.strip_prefix('_'))
        .unwrap_or(id);
    rest.strip_prefix(kind)
        .and_then(|r| r.strip_prefix('_'))
        .unwrap_or(rest)
        .to_string()
}

/// `readGenres`: the rows of a kind, in the order they were stored. Without a profile: those of
/// every profile.
pub fn genres(c: &Connection, kind: &str, profile: Option<i64>) -> rusqlite::Result<Vec<Genre>> {
    let mut statement = c.prepare_cached(
        "SELECT id, title, number, alias, censored, type, profileId, createdAt, updatedAt FROM genres \
         WHERE type = ?1 AND (?2 IS NULL OR profileId = ?2) ORDER BY rowid",
    )?;
    let mut rows = statement.query(params![kind, profile])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let id = text_of(r.get_ref(0)?, 0)?.ok_or_else(|| conversion(0, Type::Null, "no id"))?;
        let profile_id = match r.get_ref(6)? {
            ValueRef::Null => None,
            ValueRef::Integer(n) => Some(n),
            _ => {
                return Err(conversion(
                    6,
                    Type::Null,
                    "a profile that is not a whole number",
                ));
            }
        };
        out.push(Genre {
            id: strip_id(&id, kind),
            title: json_of(r.get_ref(1)?, 1)?,
            number: json_of(r.get_ref(2)?, 2)?,
            alias: json_of(r.get_ref(3)?, 3)?,
            censored: json_of(r.get_ref(4)?, 4)?,
            kind: text_of(r.get_ref(5)?, 5)?.unwrap_or_default(),
            profile_id,
            created_at: text_of(r.get_ref(7)?, 7)?,
            updated_at: text_of(r.get_ref(8)?, 8)?,
        });
    }
    Ok(out)
}

const UPSERT_GENRE: &str = "INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8) \
     ON CONFLICT(id) DO UPDATE SET title = excluded.title, number = excluded.number, alias = excluded.alias, \
     censored = excluded.censored, type = excluded.type, profileId = excluded.profileId";

struct GenreRow {
    id: String,
    fields: [Sql; 4],
}

/// The rows as `writeGenres` and `upsertGenres` build them: `{...genre, id: prefix + kind + id}`.
fn genre_rows(kind: &str, profile: Option<i64>, rows: &[Value]) -> Result<Vec<GenreRow>, Odd> {
    let prefix = prefix(profile);
    rows.iter()
        .map(|row| {
            let obj = row.as_object().ok_or(Odd("a row that is not an object"))?;
            if obj.contains_key("createdAt") || obj.contains_key("updatedAt") {
                return Err(Odd("a row with its own times"));
            }
            Ok(GenreRow {
                id: format!("{prefix}{kind}_{}", js_text(obj.get("id"))?),
                fields: [
                    cell(obj.get("title"))?,
                    cell(obj.get("number"))?,
                    cell(obj.get("alias"))?,
                    cell(obj.get("censored"))?,
                ],
            })
        })
        .collect()
}

fn insert_genres(
    c: &Connection,
    kind: &str,
    profile: Option<i64>,
    rows: &[GenreRow],
    now: u64,
) -> rusqlite::Result<()> {
    let at = sequelize_date(now);
    let mut statement = c.prepare_cached(UPSERT_GENRE)?;
    for row in rows {
        statement.execute(params![
            row.id,
            row.fields[0],
            row.fields[1],
            row.fields[2],
            row.fields[3],
            kind,
            profile,
            at
        ])?;
    }
    Ok(())
}

/// `writeGenres`: every genre of the kind (of the profile, when given) is replaced by `rows`, in one
/// transaction. An empty list is refused.
pub fn replace_genres(
    c: &mut Connection,
    kind: &str,
    profile: Option<i64>,
    rows: &[Value],
    now: u64,
) -> Result<(), Empty> {
    if rows.is_empty() {
        return Err(Empty::Nothing);
    }
    let prepared = genre_rows(kind, profile, rows)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match profile {
        Some(p) => tx.execute(
            "DELETE FROM genres WHERE type = ?1 AND profileId = ?2",
            params![kind, p],
        )?,
        None => tx.execute("DELETE FROM genres WHERE type = ?1", [kind])?,
    };
    insert_genres(&tx, kind, profile, &prepared, now)?;
    tx.commit()?;
    Ok(())
}

/// `upsertGenres`: the rows added, or updated where the key is known; nothing is deleted.
pub fn add_genres(
    c: &mut Connection,
    kind: &str,
    profile: Option<i64>,
    rows: &[Value],
    now: u64,
) -> rusqlite::Result<()> {
    let prepared = genre_rows(kind, profile, rows)
        .map_err(|o| rusqlite::Error::ToSqlConversionFailure(Box::new(o)))?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    insert_genres(&tx, kind, profile, &prepared, now)?;
    tx.commit()
}

/// The key of a genre `upsertGenre` and `deleteGenre` are given: the profile it carries, then its kind.
fn genre_key(kind: &str, g: &Genre) -> String {
    format!("{}{kind}_{}", prefix(g.profile_id), g.id)
}

/// `upsertGenre`: one genre, as `readGenres` gave it (`number` and `alias` null, `censored` 0
/// when missing). A known one keeps its `createdAt`.
pub fn upsert_genre(c: &Connection, kind: &str, g: &Genre, now: u64) -> rusqlite::Result<()> {
    let odd = |o: Odd| rusqlite::Error::ToSqlConversionFailure(Box::new(o));
    let or_null = |v: &Value| cell(Some(v)).map_err(odd);
    let censored = if g.censored.is_null() {
        Sql::Integer(0)
    } else {
        or_null(&g.censored)?
    };
    let at = sequelize_date(now);
    c.execute(
        "INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8) \
         ON CONFLICT(id) DO UPDATE SET title = excluded.title, number = excluded.number, alias = excluded.alias, \
         censored = excluded.censored, type = excluded.type, profileId = excluded.profileId, updatedAt = excluded.updatedAt",
        params![
            genre_key(kind, g),
            or_null(&g.title)?,
            or_null(&g.number)?,
            or_null(&g.alias)?,
            censored,
            kind,
            g.profile_id,
            at
        ],
    )?;
    Ok(())
}

/// `deleteGenre`: whether the row was there.
pub fn drop_genre(c: &Connection, kind: &str, g: &Genre) -> rusqlite::Result<bool> {
    Ok(c.execute("DELETE FROM genres WHERE id = ?1", [genre_key(kind, g)])? > 0)
}

// ---- channels ----

/// `writeChannels`: with a profile, that profile's channels are replaced by `rows`; without, the rows
/// are added or updated and nothing is deleted. One transaction; an empty list is refused.
pub fn replace_channels(
    c: &mut Connection,
    profile: Option<i64>,
    rows: &[Value],
    now: u64,
) -> Result<(), Empty> {
    if rows.is_empty() {
        return Err(Empty::Nothing);
    }
    let prefix = prefix(profile);
    let mut prepared = Vec::with_capacity(rows.len());
    for row in rows {
        let obj = row.as_object().ok_or(Odd("a row that is not an object"))?;
        if obj.contains_key("createdAt") || obj.contains_key("updatedAt") {
            return Err(Odd("a row with its own times").into());
        }
        let id = format!("{prefix}{}", js_text(obj.get("id"))?);
        let mut fields = Vec::with_capacity(6);
        for name in ["name", "cmd", "logo", "tv_genre_id", "censored", "number"] {
            fields.push(cell(obj.get(name))?);
        }
        prepared.push((id, fields));
    }
    let at = sequelize_date(now);
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(p) = profile {
        tx.execute("DELETE FROM channels WHERE profileId = ?1", [p])?;
    }
    {
        let mut statement = tx.prepare_cached(
            "INSERT INTO channels (id, name, cmd, logo, tv_genre_id, censored, number, profileId, createdAt, updatedAt) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9) \
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, cmd = excluded.cmd, logo = excluded.logo, \
             tv_genre_id = excluded.tv_genre_id, censored = excluded.censored, number = excluded.number, \
             profileId = excluded.profileId",
        )?;
        for (id, f) in &prepared {
            statement.execute(params![id, f[0], f[1], f[2], f[3], f[4], f[5], profile, at])?;
        }
    }
    tx.commit()?;
    Ok(())
}

// ---- episodes ----

/// `rememberEpisode` for a batch: (episode id, series id, episode number). An id past 2^53 - 1 is
/// skipped, as Node skips what is not a safe integer. A known episode id is replaced.
pub fn remember_episodes(c: &mut Connection, rows: &[(i64, i64, i64)]) -> rusqlite::Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        let mut statement = tx.prepare_cached(
            "INSERT OR REPLACE INTO episode_index (episodeId, seriesId, episode) VALUES (?1, ?2, ?3)",
        )?;
        for &(episode, series, number) in rows {
            let safe = SAFE.unsigned_abs();
            if episode.unsigned_abs() >= safe || series.unsigned_abs() >= safe {
                continue;
            }
            statement.execute(params![episode, series, number])?;
        }
    }
    tx.commit()
}

// ---- one writer per category ----

type Slots = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

/// One writer per category list: whoever holds a category's guard is the only one refreshing it.
#[derive(Default)]
pub struct CategoryLocks {
    slots: Slots,
}

impl CategoryLocks {
    /// Waits for the category `id`'s turn. The guard frees it when dropped; a category nobody holds
    /// or waits for is forgotten, so the map stays as small as what is running.
    pub async fn hold(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let slot = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            slots.retain(|_, s| Arc::strong_count(s) > 1);
            Arc::clone(slots.entry(id.to_string()).or_default())
        };
        slot.lock_owned().await
    }

    /// Categories held or waited for now.
    pub fn busy(&self) -> usize {
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.values().filter(|s| Arc::strong_count(s) > 1).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn recorded() -> Value {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("list-store.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn database(recording: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        conn.execute_batch(recording["changesTable"].as_str().unwrap())
            .unwrap();
        for trigger in recording["triggers"].as_array().unwrap() {
            conn.execute_batch(trigger.as_str().unwrap()).unwrap();
        }
        conn
    }

    #[test]
    fn the_lowest_number_is_past_2_53_too() {
        assert!(cell(Some(&json!(i64::MIN))).is_err());
        let mut conn = database(&recorded());
        remember_episodes(&mut conn, &[(i64::MIN, 1, 1), (1, i64::MIN, 1)]).unwrap();
        assert!(rows(&conn, "SELECT episodeId FROM episode_index").is_empty());
    }

    /// Rows as the recording holds them: whole numbers without a fraction.
    fn rows(conn: &Connection, sql: &str) -> Vec<Value> {
        let mut stmt = conn.prepare(sql).unwrap();
        let names: Vec<String> = stmt.column_names().map(|n| n.to_string()).collect();
        let mut rows = stmt.query([]).unwrap();
        let mut out = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let mut fields = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                fields.insert(name.clone(), json_of(row.get_ref(i).unwrap(), i).unwrap());
            }
            out.push(Value::Object(fields));
        }
        out
    }

    /// FNV-1a over the bytes, as the generator hashes a list's text.
    fn fnv(bytes: &[u8]) -> u32 {
        bytes.iter().fold(0x811c_9dc5_u32, |h, b| {
            (h ^ u32::from(*b)).wrapping_mul(0x0100_0193)
        })
    }

    fn cache_rows(conn: &Connection) -> Vec<Value> {
        let mut stmt = conn
            .prepare("SELECT key, value, expiresAt FROM xtream_cache ORDER BY rowid")
            .unwrap();
        stmt.query_map([], |r| {
            let (bytes, packed) = match r.get_ref(1)? {
                ValueRef::Text(t) => (t.to_vec(), false),
                ValueRef::Blob(b) => (unpack(b).unwrap(), true),
                other => panic!("{other:?}"),
            };
            Ok(json!({
                "key": r.get::<_, String>(0)?,
                "bytes": bytes.len(),
                "hash": fnv(&bytes),
                "packed": packed,
                "expiresAt": r.get::<_, String>(2)?,
            }))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn tables(conn: &Connection) -> Value {
        json!({
            "channels": rows(conn, "SELECT * FROM channels ORDER BY rowid"),
            "genres": rows(conn, "SELECT * FROM genres ORDER BY rowid"),
            "episode_index": rows(conn, "SELECT * FROM episode_index ORDER BY rowid"),
            "xtream_cache": cache_rows(conn),
            "catalog_changes": rows(conn, "SELECT seq, tbl, key FROM catalog_changes ORDER BY seq"),
        })
    }

    fn genre_of(g: &Value, kind: &str) -> Genre {
        Genre {
            id: g["id"].as_str().unwrap().to_string(),
            title: g["title"].clone(),
            number: g["number"].clone(),
            alias: g["alias"].clone(),
            censored: g["censored"].clone(),
            kind: kind.to_string(),
            profile_id: g["profileId"].as_i64(),
            created_at: None,
            updated_at: None,
        }
    }

    #[test]
    fn rows_match_nodes() {
        let recording = recorded();
        let mut conn = database(&recording);
        let mut checked = 0;
        let mut same_seen = 0;
        for case in recording["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let now = case["now"].as_u64().unwrap();
            let op = &case["op"];
            let kind = op["type"].as_str().unwrap_or("");
            let profile = op["profile"].as_i64();
            let list = op["rows"].as_array().cloned().unwrap_or_default();
            if case["left"] == true {
                let before = tables(&conn);
                let refused = match op["kind"].as_str().unwrap() {
                    "write_genres" => replace_genres(&mut conn, kind, profile, &list, now),
                    _ => replace_channels(&mut conn, profile, &list, now),
                };
                assert!(matches!(refused, Err(Empty::Nothing)), "{name}");
                assert_eq!(tables(&conn), before, "{name}");
                checked += 1;
                continue;
            }
            match op["kind"].as_str().unwrap() {
                "set" => {
                    let wrote = write(
                        &conn,
                        op["key"].as_str().unwrap(),
                        op["json"].as_str().unwrap(),
                        now,
                    )
                    .unwrap();
                    assert_eq!(wrote == Wrote::Same, case["same"] == true, "{name}");
                    same_seen += usize::from(wrote == Wrote::Same);
                }
                "remove" => {
                    let existed = remove(&conn, op["key"].as_str().unwrap()).unwrap();
                    assert_eq!(existed, case["existed"] == true, "{name}");
                }
                "seed" => {
                    let text = op["text"].as_str().unwrap();
                    let value = if op["packed"] == true {
                        Sql::Blob(pack(text))
                    } else {
                        Sql::Text(text.to_string())
                    };
                    conn.execute(
                        "INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?1, ?2, ?3)",
                        params![
                            op["key"].as_str().unwrap(),
                            value,
                            op["expiresAt"].as_str().unwrap()
                        ],
                    )
                    .unwrap();
                }
                "read" => {
                    let held = read_at(&conn, op["key"].as_str().unwrap(), now).unwrap();
                    match case["value"].as_str() {
                        None => assert_eq!(held, None, "{name}"),
                        Some(expected) => {
                            let held = held.expect(name);
                            let a: Value = serde_json::from_str(&held.json).unwrap();
                            let b: Value = serde_json::from_str(expected).unwrap();
                            assert_eq!(a, b, "{name}");
                            assert_eq!(held.stale, case["stale"] == true, "{name}");
                        }
                    }
                }
                "write_genres" => replace_genres(&mut conn, kind, profile, &list, now).unwrap(),
                "add_genres" => add_genres(&mut conn, kind, profile, &list, now).unwrap(),
                "upsert_genre" => {
                    upsert_genre(&conn, kind, &genre_of(&op["genre"], kind), now).unwrap()
                }
                "drop_genre" => {
                    drop_genre(&conn, kind, &genre_of(&op["genre"], kind)).unwrap();
                }
                "genres" => {
                    let got: Vec<Value> = genres(&conn, kind, profile)
                        .unwrap()
                        .into_iter()
                        .map(|g| {
                            json!({"id": g.id, "title": g.title, "number": g.number, "alias": g.alias,
                                   "censored": g.censored, "type": g.kind, "profileId": g.profile_id,
                                   "createdAt": g.created_at, "updatedAt": g.updated_at})
                        })
                        .collect();
                    assert_eq!(Value::Array(got), case["rows"], "{name}");
                }
                "write_channels" => replace_channels(&mut conn, profile, &list, now).unwrap(),
                "remember" => {
                    let batch: Vec<(i64, i64, i64)> = list
                        .iter()
                        .map(|r| {
                            (
                                r[0].as_i64().unwrap(),
                                r[1].as_i64().unwrap(),
                                r[2].as_i64().unwrap(),
                            )
                        })
                        .collect();
                    remember_episodes(&mut conn, &batch).unwrap();
                }
                other => panic!("{other}"),
            }
            assert_eq!(tables(&conn), case["after"], "{name}");
            checked += 1;
        }
        assert_eq!(checked, recording["cases"].as_array().unwrap().len());
        assert!(checked >= 55, "{checked} checked");
        assert!(same_seen >= 5, "{same_seen} same writes");
    }

    #[test]
    fn a_same_write_does_not_move_the_log_and_a_change_does() {
        let recording = recorded();
        let conn = database(&recording);
        let big =
            serde_json::to_string(&(0..300).map(|i| format!("movie {i}")).collect::<Vec<_>>())
                .unwrap();
        assert_eq!(
            write(&conn, "vod_streams_1", &big, 1_000).unwrap(),
            Wrote::Changed
        );
        let log = |c: &Connection| rows(c, "SELECT seq, tbl, key FROM catalog_changes");
        let first = log(&conn);
        assert_eq!(first.len(), 1);
        assert_eq!(
            write(&conn, "vod_streams_1", &big, 5_000_000).unwrap(),
            Wrote::Same
        );
        assert_eq!(log(&conn), first);
        let held = read_at(&conn, "vod_streams_1", 5_000_000).unwrap().unwrap();
        assert_eq!((held.json.as_str(), held.stale), (big.as_str(), false));
        assert_eq!(
            write(
                &conn,
                "vod_streams_1",
                &big.replace("movie 7\"", "movie seven\""),
                6_000_000
            )
            .unwrap(),
            Wrote::Changed
        );
        assert_ne!(log(&conn), first);
    }

    #[test]
    fn a_cut_between_delete_and_insert_leaves_the_old_rows() {
        let recording = recorded();
        let mut conn = database(&recording);
        let rows_of = |t: &str| json!([{"id": "1", "title": t}, {"id": "2", "title": "boom"}]);
        replace_genres(
            &mut conn,
            "movie",
            Some(3),
            &[json!({"id": "1", "title": "old"})],
            1_000,
        )
        .unwrap();
        let before = tables(&conn);
        conn.execute_batch(
            "CREATE TRIGGER cut BEFORE INSERT ON genres WHEN NEW.title = 'boom' BEGIN SELECT RAISE(ABORT, 'cut'); END;
             CREATE TRIGGER cut_channels BEFORE INSERT ON channels WHEN NEW.name = 'boom' BEGIN SELECT RAISE(ABORT, 'cut'); END;",
        )
        .unwrap();
        let list = rows_of("new");
        let err = replace_genres(&mut conn, "movie", Some(3), list.as_array().unwrap(), 2_000);
        assert!(matches!(err, Err(Empty::Db(_))));
        assert_eq!(tables(&conn), before);
        replace_channels(
            &mut conn,
            Some(2),
            &[json!({"id": "1", "name": "old"})],
            1_000,
        )
        .unwrap();
        let before = tables(&conn);
        let channels = [
            json!({"id": "1", "name": "new"}),
            json!({"id": "2", "name": "boom"}),
        ];
        assert!(matches!(
            replace_channels(&mut conn, Some(2), &channels, 2_000),
            Err(Empty::Db(_))
        ));
        assert_eq!(tables(&conn), before);
    }

    #[test]
    fn odd_rows_are_refused_before_anything_changes() {
        let recording = recorded();
        let mut conn = database(&recording);
        replace_genres(
            &mut conn,
            "movie",
            None,
            &[json!({"id": "1", "title": "kept"})],
            1_000,
        )
        .unwrap();
        let before = tables(&conn);
        for odd in [
            json!({"id": "2", "title": ["a"]}),
            json!({"id": {"a": 1}, "title": "x"}),
            json!({"id": 1.5, "title": "x"}),
            json!({"id": "3", "number": 9_007_199_254_740_993_u64}),
            json!({"id": "4", "title": "a\u{0}b"}),
            json!({"id": "5", "createdAt": "x"}),
            json!("not an object"),
        ] {
            let rows = [json!({"id": "9", "title": "fine"}), odd];
            assert!(matches!(
                replace_genres(&mut conn, "movie", None, &rows, 2_000),
                Err(Empty::Odd(_))
            ));
            assert!(add_genres(&mut conn, "movie", None, &rows, 2_000).is_err());
            assert_eq!(tables(&conn), before);
        }
        let channels = [
            json!({"id": "1", "name": "fine"}),
            json!({"id": "2", "cmd": {"a": 1}}),
        ];
        assert!(matches!(
            replace_channels(&mut conn, None, &channels, 2_000),
            Err(Empty::Odd(_))
        ));
        assert_eq!(tables(&conn), before);
        // A whole number written with a fraction is the same number.
        let rows = [serde_json::from_str::<Value>(r#"{"id": "6", "number": 2.0}"#).unwrap()];
        add_genres(&mut conn, "movie", None, &rows, 3_000).unwrap();
        assert_eq!(genres(&conn, "movie", None).unwrap()[1].number, json!(2));
    }

    #[test]
    fn ids_lose_their_profile_and_kind() {
        assert_eq!(strip_id("12_movie_5", "movie"), "5");
        assert_eq!(strip_id("movie_5", "movie"), "5");
        // Each replace works once: the second sees what the first left.
        assert_eq!(strip_id("movie_movie_5", "movie"), "movie_5");
        assert_eq!(strip_id("3_movie_movie_x", "movie"), "x");
        assert_eq!(strip_id("_movie_5", "movie"), "_movie_5");
        assert_eq!(strip_id("5", "movie"), "5");
        assert_eq!(strip_id("12_series_5", "movie"), "12_series_5");
    }

    #[test]
    fn keys_per_profile_and_the_series_source() {
        assert_eq!(
            profile_key("portal_series_source", 0),
            "portal_series_source"
        );
        assert_eq!(
            profile_key("portal_series_source", 2),
            "portal_series_source@2"
        );
        let recording = recorded();
        let conn = database(&recording);
        assert_eq!(native_series_source(&conn, 0).unwrap(), Some(false));
        write(&conn, "portal_series_source", "\"native\"", 1_000).unwrap();
        write(&conn, "portal_series_source@2", "\"mixed\"", 1_000).unwrap();
        write(&conn, "portal_series_source@3", "{bad", 1_000).unwrap();
        assert_eq!(native_series_source(&conn, 0).unwrap(), Some(true));
        assert_eq!(native_series_source(&conn, 2).unwrap(), Some(false));
        assert_eq!(native_series_source(&conn, 3).unwrap(), None);
    }

    #[test]
    fn an_unreadable_value_is_no_value_and_a_wrong_expiry_is_an_error() {
        let recording = recorded();
        let conn = database(&recording);
        conn.execute_batch(
            "INSERT INTO xtream_cache (key, value, expiresAt) VALUES ('a', X'0102', '2026-12-22 08:00:00.000 +00:00');
             INSERT INTO xtream_cache (key, value, expiresAt) VALUES ('b', NULL, NULL);
             INSERT INTO xtream_cache (key, value, expiresAt) VALUES ('c', '[1]', NULL);
             INSERT INTO xtream_cache (key, value, expiresAt) VALUES ('d', '[1]', 'next week');",
        )
        .unwrap();
        assert_eq!(read_at(&conn, "a", 0).unwrap(), None);
        assert_eq!(read_at(&conn, "b", 0).unwrap(), None);
        assert_eq!(read_at(&conn, "c", 0).unwrap().map(|h| h.stale), Some(true));
        assert!(read_at(&conn, "d", 0).is_err());
        assert_eq!(read_at(&conn, "e", 0).unwrap(), None);
        // A value that cannot be unpacked is written over, not kept.
        assert_eq!(write(&conn, "a", "[2]", 1_000).unwrap(), Wrote::Changed);
    }

    #[tokio::test]
    async fn one_writer_per_category() {
        let locks = Arc::new(CategoryLocks::default());
        let first = locks.hold("12").await;
        let other = locks.hold("13").await;
        assert_eq!(locks.busy(), 2);
        let waiting = {
            let locks = Arc::clone(&locks);
            tokio::spawn(async move { drop(locks.hold("12").await) })
        };
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        drop(first);
        waiting.await.unwrap();
        drop(other);
        drop(locks.hold("14").await);
        assert_eq!(locks.busy(), 0);
        assert!(locks.slots.lock().unwrap().len() <= 1);
    }
}
