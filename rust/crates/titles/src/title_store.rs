#![allow(dead_code)] // wired by the lead
//! A title in the catalog: stored with its tags and people, hidden, merged with another, and which
//! copy of it is shown (src/content/metaEnrichment.ts upsertContent, storeDetails, hideTitle,
//! recomputeRepresentatives, mergeTitles, unmergeTitle; tags.ts; titleMerges.ts; customArt.ts lockOf).
//! rust/tests/cases/title-store.json is recorded from Node's own functions.
//!
//! What a viewer has (`user_progress`, `user_list`) hangs on a title's id and is never written here.
//! Each call is one transaction that takes the write lock at its start: a title is wholly as before or
//! wholly as after. `choose_shown` alone may take several, each with whole groups.
//!
//! A value that is not known leaves the column as it is; NULL clears it. A title whose new match is
//! "none" loses its `tmdbId` and what only that match knew.
//!
//! What the admin chose for a title (own pictures, a pinned TMDB id) outlives the title being hidden, in
//! `system_config` under `kept_title:<id>` (customArt.ts keepTitle), and is on its row when it is made again.
//!
//! When a title was hidden is kept under `hidden_at:<id>`, whoever has progress of it: a pass that read its list
//! before that does not make it again (`store_listed`), only one that finds it in a list read later.
//!
//! What a title was called when it went is kept under `title_was:<id>`, as long as an answer of TMDB's or the admin's match
//! is kept for its id: the provider may give the id to another title (enrich_run.rs `forget_if_another`).
//!
//! Left alone (`is_odd`), nothing written: a name the rules cannot read exactly (match_rules.rs), and a
//! stored lock, merge list or list of hidden titles that is not the JSON it should be.
//!
//! Not as Node, on purpose; the rows end the same:
//! - A title is one write with its final values. Tags and people that are the same are not written
//!   again, and keep their `isRepresentative` (Node leaves it NULL until the next `choose_shown`: the
//!   title is out of Discover's filters meanwhile).
//! - `choose_shown` ranks without the write lock, then ranks each group it found wrong again under it.
//!   Node holds the lock for the whole of it, about 3 s, and a viewer's save waits at most 5 s.
//! - `hide` notes the title for its viewers and removes it in one transaction; `merge` and `unmerge`
//!   write the list of merges, the groups and which copy is shown in one, and rank only those groups.

use crate::js_json::{JsObject, restringify};
use crate::kind::Kind;
use crate::match_rules::{
    KeyInput, display_name_of, group_key, len16, natural_group_key, resolve_merges, truthy,
};
use crate::provider_json::{entries, member, members, quoted};
use crate::settings::js_trim;
use crate::time::{iso, parse_sequelize_date, sequelize_date};
use crate::title_clean::Rules;
use crate::title_people::{store_people, title_key};
use crate::tmdb_meta::{Details, Resolved};
use rusqlite::types::Value as Sql;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

/// Titles whose group is set right in one transaction, and the pause for others to write in between.
const AT_ONCE: usize = 500;
const PAUSE: Duration = Duration::from_millis(20);

/// metaEnrichment.ts LOCAL_CATEGORY: My Library's titles.
const LOCAL: &str = "local";

const MERGES_KEY: &str = "title_merges";
const HIDDEN_KEY: &str = "hidden_titles";
/// customArt.ts KEPT_TEXT_MAX and KEPT_MAX, in JavaScript's units.
const KEPT_TEXT_MAX: usize = 1000;
const KEPT_MAX: usize = 4000;

// ── what is left alone ─────────────────────────────────────────────────────────

/// Something this does not read exactly as Node does; nothing was written.
#[derive(Debug)]
struct Odd(&'static str);

impl std::fmt::Display for Odd {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "not read exactly: {}", self.0)
    }
}

impl std::error::Error for Odd {}

fn odd(what: &'static str) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(Odd(what)))
}

/// Whether the title was left alone for what it is, not for the database's state: skip and count it,
/// trying again gives the same.
pub fn is_odd(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::ToSqlConversionFailure(e) if e.is::<Odd>())
}

fn writing(c: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    c.transaction_with_behavior(TransactionBehavior::Immediate)
}

fn word(kind: Kind) -> &'static str {
    match kind {
        Kind::Movie => "movie",
        Kind::Series => "series",
    }
}

/// `value || undefined` of a stored text.
fn filled(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

// ── system_config ──────────────────────────────────────────────────────────────

fn read_config(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    let value = conn
        .prepare_cached("SELECT CAST(value AS TEXT) FROM system_config WHERE key = ?1")?
        .query_row([key], |r| r.get::<_, Option<String>>(0))
        .optional()?;
    Ok(value.flatten())
}

fn write_config(t: &Transaction, key: &str, value: &str, now: u64) -> rusqlite::Result<()> {
    t.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
        params![key, value, sequelize_date(now)],
    )?;
    Ok(())
}

// ── merges ─────────────────────────────────────────────────────────────────────

/// titleMerges.ts TitleMerge, as stored: every copy of the title `from` belongs to `to`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitleMerge {
    pub kind: String,
    pub from: String,
    pub to: String,
    pub from_name: String,
    pub to_name: String,
    pub at: String,
    /// As written, so that what is in it stays when the list is written again.
    raw: String,
}

/// The admin's merges, in the order they were made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Merges {
    list: Vec<TitleMerge>,
    resolved: HashMap<String, String>,
}

impl Merges {
    /// titleMerges.ts loadTitleMerges.
    pub fn read(conn: &Connection) -> rusqlite::Result<Merges> {
        let Some(text) = read_config(conn, MERGES_KEY)? else {
            return Ok(Merges::default());
        };
        let text = restringify(&text).ok_or_else(|| odd("the list of merges"))?;
        let mut list = Vec::new();
        for place in entries(&text, 0).into_iter().flatten() {
            let raw = &text[place];
            let merge: Value = serde_json::from_str(raw).map_err(|_| odd("a merge"))?;
            let field = |name: &str| merge[name].as_str().unwrap_or_default().to_string();
            list.push(TitleMerge {
                kind: field("type"),
                from: field("from"),
                to: field("to"),
                from_name: field("fromName"),
                to_name: field("toName"),
                at: field("at"),
                raw: raw.to_string(),
            });
        }
        Ok(Merges::of(list))
    }

    fn of(list: Vec<TitleMerge>) -> Merges {
        let pairs: Vec<(String, String)> = list
            .iter()
            .map(|m| (m.from.clone(), m.to.clone()))
            .collect();
        Merges {
            resolved: resolve_merges(&pairs),
            list,
        }
    }

    /// The merges as stored; `target` says where one leads in the end.
    pub fn list(&self) -> &[TitleMerge] {
        &self.list
    }

    /// titleMerges.ts mergedKey: the group of a title whose own group is `key`.
    pub fn target<'a>(&'a self, key: &'a str) -> &'a str {
        self.resolved.get(key).map_or(key, String::as_str)
    }

    /// For match_rules.rs group_key.
    pub fn resolved(&self) -> &HashMap<String, String> {
        &self.resolved
    }

    /// The same list without the merge of `from`, and with `more` at its end.
    fn changed(&self, from: &str, more: Option<TitleMerge>) -> Merges {
        let kept = self.list.iter().filter(|m| m.from != from).cloned();
        Merges::of(kept.chain(more).collect())
    }

    fn write(&self, t: &Transaction, now: u64) -> rusqlite::Result<()> {
        let raw: Vec<&str> = self.list.iter().map(|m| m.raw.as_str()).collect();
        write_config(t, MERGES_KEY, &format!("[{}]", raw.join(",")), now)
    }

    /// titleMerges.ts mergeProblem.
    fn problem(&self, from: &str, to: &str) -> Option<Refused> {
        let kind = |key: &str| key.split(':').next().map(str::to_string);
        if from.is_empty() || to.is_empty() {
            return Some(Refused::NoGroup);
        }
        if kind(from) != kind(to) {
            return Some(Refused::OtherType);
        }
        if self.target(from) == self.target(to) {
            return Some(Refused::AlreadyOne);
        }
        // `to` must not lead back to `from`.
        let next: HashMap<&str, &str> = self
            .list
            .iter()
            .map(|m| (m.from.as_str(), m.to.as_str()))
            .collect();
        let mut seen = HashSet::from([to]);
        let mut key = to;
        while let Some(&onward) = next.get(key)
            && seen.insert(onward)
        {
            key = onward;
        }
        seen.contains(from).then_some(Refused::Loop)
    }
}

/// Why titles were not merged; nothing was written.
#[derive(Debug)]
pub enum Refused {
    Unknown,
    OtherType,
    NoGroup,
    AlreadyOne,
    Loop,
    /// `is_odd`
    Odd,
    /// Busy, most often: the admin may try again.
    Database(rusqlite::Error),
}

impl Refused {
    /// What the admin reads (Node's words, but for the last two).
    pub fn message(&self) -> &'static str {
        match self {
            Refused::Unknown => "Unknown title",
            Refused::OtherType => "A movie can only be merged with a movie, a show with a show",
            Refused::NoGroup => "Both titles need a group",
            Refused::AlreadyOne => "They are already one title",
            Refused::Loop => "That would merge the title into itself",
            Refused::Odd => "One of these titles has a name this server cannot group",
            Refused::Database(_) => "Could not merge the titles",
        }
    }
}

impl From<rusqlite::Error> for Refused {
    fn from(error: rusqlite::Error) -> Refused {
        if is_odd(&error) {
            Refused::Odd
        } else {
            Refused::Database(error)
        }
    }
}

// ── custom artwork ─────────────────────────────────────────────────────────────

/// Which images an admin chose (content_meta.artLocked): no refresh replaces them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lock {
    pub poster: bool,
    pub backdrop: bool,
    pub logo: bool,
}

/// customArt.ts lockOf, of the column as text. An error when it is not JSON: taken for "not locked", the
/// admin's image would be lost.
pub fn lock_of(column: Option<&str>) -> rusqlite::Result<Lock> {
    let Some(text) = column else {
        return Ok(Lock::default());
    };
    let mut lock: Value = serde_json::from_str(text).map_err(|_| odd("artLocked"))?;
    if let Value::String(inner) = &lock {
        lock = serde_json::from_str(inner).unwrap_or(Value::Null);
    }
    let has = |kind: &str| lock.get(kind).is_some_and(truthy);
    Ok(Lock {
        poster: has("poster"),
        backdrop: has("backdrop"),
        logo: has("logo"),
    })
}

// ── the admin's work on a hidden title ─────────────────────────────────────────

fn kept_key(id: &str) -> String {
    format!("kept_title:{id}")
}

/// `text.slice(0, KEPT_TEXT_MAX)`, but never half a character.
fn cut(text: &str) -> &str {
    let mut units = 0;
    let end = text.char_indices().find_map(|(at, c)| {
        units += c.len_utf16();
        (units > KEPT_TEXT_MAX).then_some(at)
    });
    &text[..end.unwrap_or(text.len())]
}

/// `Object.fromEntries(Object.entries(lockOf(row)))` with its texts cut, as JSON.
fn kept_lock(column: Option<&str>) -> rusqlite::Result<String> {
    let unread = || odd("artLocked");
    let mut lock = restringify(column.unwrap_or("null")).ok_or_else(unread)?;
    if lock.starts_with('"') {
        let inner: String = serde_json::from_str(&lock).map_err(|_| unread())?;
        lock = restringify(&inner).unwrap_or_default();
    }
    let named: Vec<(String, &str)> = match (members(&lock, 0), entries(&lock, 0)) {
        (Some(all), _) => all
            .map(|(name, value)| (lock[name].to_string(), &lock[value]))
            .collect(),
        (_, Some(all)) => all
            .enumerate()
            .map(|(i, value)| (format!("\"{i}\""), &lock[value]))
            .collect(),
        _ => Vec::new(),
    };
    let mut out = Vec::with_capacity(named.len());
    for (name, value) in named {
        if value.starts_with('"') {
            let text: String = serde_json::from_str(value).map_err(|_| unread())?;
            out.push(format!("{name}:{}", quoted(cut(&text))));
        } else {
            out.push(format!("{name}:{value}"));
        }
    }
    Ok(format!("{{{}}}", out.join(",")))
}

/// customArt.ts keepTitle: before a title's row goes. Nothing for one the admin did nothing to.
fn keep_work(t: &Transaction, id: &str, now: u64) -> rusqlite::Result<()> {
    let (lock, pin, pictures) = t
        .prepare_cached(
            "SELECT CAST(artLocked AS TEXT), tmdbIdLocked, poster, backdrop, backdropHd, logo FROM content_meta WHERE id = ?1",
        )?
        .query_row([id], |r| {
            let mut pictures: [Option<String>; 4] = Default::default();
            for (i, picture) in pictures.iter_mut().enumerate() {
                *picture = filled(r.get(i + 2)?);
            }
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<i64>>(1)?.filter(|n| *n != 0),
                pictures,
            ))
        })?;
    if lock_of(lock.as_deref())? == Lock::default() && pin.is_none() {
        return Ok(());
    }
    let [poster, backdrop, backdrop_hd, logo] =
        pictures.map(|p| p.map_or("null".to_string(), |p| quoted(cut(&p))));
    let pin = pin.map_or("null".to_string(), |n| n.to_string());
    let work = format!(
        "{{\"artLocked\":{},\"tmdbIdLocked\":{pin},\"poster\":{poster},\"backdrop\":{backdrop},\"backdropHd\":{backdrop_hd},\"logo\":{logo}}}",
        kept_lock(lock.as_deref())?
    );
    if len16(&work) <= KEPT_MAX {
        write_config(t, &kept_key(id), &work, now)?;
    }
    Ok(())
}

/// The admin's work on a title that has no row now.
struct Kept {
    art_locked: Option<String>,
    pin: Option<i64>,
    before: Before,
}

/// customArt.ts readKept.
fn read_work(t: &Transaction, id: &str) -> rusqlite::Result<Option<Kept>> {
    let unread = || odd("what is kept of a title");
    let Some(text) = read_config(t, &kept_key(id))?.filter(|v| v != "null") else {
        return Ok(None);
    };
    let text = restringify(&text)
        .filter(|v| v.starts_with('{'))
        .ok_or_else(unread)?;
    let work: Value = serde_json::from_str(&text).map_err(|_| unread())?;
    let picture = |name: &str| Sql::from(work[name].as_str().map(String::from));
    let art_locked = member(&text, "artLocked")
        .filter(|v| *v != "null")
        .map(String::from);
    Ok(Some(Kept {
        pin: work["tmdbIdLocked"].as_i64(),
        before: Before {
            poster: picture("poster"),
            backdrop: picture("backdrop"),
            backdrop_hd: picture("backdropHd"),
            logo: picture("logo"),
            lock: lock_of(art_locked.as_deref())?,
            tmdb_id: None,
            pin: None,
        },
        art_locked,
    }))
}

fn was_key(id: &str) -> String {
    format!("title_was:{id}")
}

/// A title that went.
pub struct Was {
    pub name: String,
    pub year: Option<String>,
}

/// metaEnrichment.ts noteWas: before the title's row goes. Only where something is kept for its id.
fn note_was(t: &Transaction, id: &str, now: u64) -> rusqlite::Result<()> {
    let (kind, raw) = match id.split_once('_') {
        Some(("series", raw)) => ("tv", raw),
        Some((_, raw)) => ("movie", raw),
        None => return Ok(()),
    };
    let was = t
        .prepare_cached(
            "SELECT name, year FROM content_meta WHERE id = ?1
             AND (IFNULL(tmdbIdLocked, 0) != 0 OR EXISTS (SELECT 1 FROM xtream_cache WHERE key = ?2))",
        )?
        .query_row(params![id, format!("tmdb_{kind}_{raw}")], |r| {
            Ok((r.get::<_, Option<String>>(0)?, filled(r.get(1)?)))
        })
        .optional()?;
    let Some((Some(name), year)) = was else {
        return Ok(());
    };
    let year = year.map_or("null".to_string(), |year| quoted(&year));
    let note = format!("{{\"name\":{},\"year\":{year}}}", quoted(&name));
    write_config(t, &was_key(id), &note, now)
}

/// What the title `id` was called when it went. None: that is not known, or it is back.
pub fn was(c: &Connection, id: &str) -> rusqlite::Result<Option<Was>> {
    let note = read_config(c, &was_key(id))?;
    let note = note.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    Ok(note.and_then(|note| {
        Some(Was {
            name: note["name"].as_str()?.to_string(),
            year: note["year"].as_str().map(String::from),
        })
    }))
}

/// What else of the admin's hangs on the id of a title that went: its name, place or hiding, and own pictures.
pub fn admins_on(c: &Connection, id: &str) -> rusqlite::Result<Vec<&'static str>> {
    let own = c
        .prepare_cached(
            "SELECT IFNULL(display_name, '') != '', IFNULL(target_category_id, '') != '', IFNULL(hidden, 0) != 0
             FROM content_overrides WHERE item_key = ?1",
        )?
        .query_row([id], |r| {
            Ok([("name", r.get::<_, bool>(0)?), ("category", r.get(1)?), ("hidden", r.get(2)?)])
        })
        .optional()?;
    let own = own.into_iter().flatten().filter(|(_, is_there)| *is_there);
    let mut all: Vec<&str> = own.map(|(what, _)| what).collect();
    let kept = read_config(c, &kept_key(id))?;
    let kept = kept.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    if kept.is_some_and(|kept| {
        ["poster", "backdrop", "logo"]
            .iter()
            .any(|kind| truthy(&kept["artLocked"][*kind]))
    }) {
        all.push("pictures");
    }
    Ok(all)
}

// ── tags ───────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tags {
    Genres,
    Countries,
    Themes,
}

impl Tags {
    pub(crate) const ALL: [Tags; 3] = [Tags::Genres, Tags::Countries, Tags::Themes];

    pub(crate) fn table(self) -> &'static str {
        match self {
            Tags::Genres => "content_genres",
            Tags::Countries => "content_countries",
            Tags::Themes => "content_themes",
        }
    }
}

/// tags.ts uniqueTagValues: trimmed, none empty, each once.
fn unique_values(values: &[String]) -> Vec<&str> {
    let mut seen = HashSet::new();
    values
        .iter()
        .map(|v| js_trim(v))
        .filter(|v| !v.is_empty() && seen.insert(*v))
        .collect()
}

/// tags.ts replaceTags: `values` become the title's tags of one kind. `shown`: whether the title is the
/// one shown of its group; None leaves that to `choose_shown`.
pub fn replace_tags(
    t: &Transaction,
    table: Tags,
    id: &str,
    values: &[String],
    shown: Option<bool>,
) -> rusqlite::Result<()> {
    let table = table.table();
    let values = unique_values(values);
    let stored: Vec<Option<String>> = t
        .prepare_cached(&format!(
            "SELECT value FROM {table} WHERE contentId = ?1 ORDER BY id"
        ))?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if stored
        .iter()
        .map(Option::as_deref)
        .eq(values.iter().copied().map(Some))
    {
        if let Some(shown) = shown {
            t.prepare_cached(&format!(
                "UPDATE {table} SET isRepresentative = ?2 WHERE contentId = ?1 AND isRepresentative IS NOT ?2"
            ))?
            .execute(params![id, shown])?;
        }
        return Ok(());
    }
    t.prepare_cached(&format!("DELETE FROM {table} WHERE contentId = ?1"))?
        .execute([id])?;
    let mut insert = t.prepare_cached(&format!(
        "INSERT OR IGNORE INTO {table} (contentId, value, isRepresentative) VALUES (?1, ?2, ?3)"
    ))?;
    for value in values {
        insert.execute(params![id, value, shown])?;
    }
    Ok(())
}

/// tags.ts removeAllTags, of one title.
pub fn remove_tags(t: &Transaction, id: &str) -> rusqlite::Result<()> {
    for table in Tags::ALL {
        let table = table.table();
        t.prepare_cached(&format!("DELETE FROM {table} WHERE contentId = ?1"))?
            .execute([id])?;
    }
    Ok(())
}

/// tags.ts tagCount.
pub fn tag_count(conn: &Connection, table: Tags, id: &str) -> rusqlite::Result<i64> {
    let table = table.table();
    conn.prepare_cached(&format!(
        "SELECT COUNT(*) FROM {table} WHERE contentId = ?1"
    ))?
    .query_row([id], |r| r.get(0))
}

// ── one title ──────────────────────────────────────────────────────────────────

/// Columns of content_meta and what they become; one named again takes the later value.
#[derive(Default)]
struct Patch(Vec<(&'static str, Sql)>);

impl Patch {
    fn set(&mut self, column: &'static str, value: impl Into<Sql>) {
        let value = value.into();
        match self.0.iter_mut().find(|(c, _)| *c == column) {
            Some(known) => known.1 = value,
            None => self.0.push((column, value)),
        }
    }

    fn set_filled(&mut self, column: &'static str, value: &Option<String>) {
        if let Some(text) = value.as_ref().filter(|v| !v.is_empty()) {
            self.set(column, text.clone());
        }
    }

    fn update(self, t: &Transaction, id: &str) -> rusqlite::Result<()> {
        let columns: Vec<String> = self.0.iter().map(|(c, _)| format!("`{c}` = ?")).collect();
        let sql = format!(
            "UPDATE content_meta SET {} WHERE id = ?",
            columns.join(", ")
        );
        let values = self.0.into_iter().map(|(_, v)| v);
        t.prepare_cached(&sql)?
            .execute(params_from_iter(values.chain([Sql::from(id.to_string())])))?;
        Ok(())
    }

    fn insert(self, t: &Transaction) -> rusqlite::Result<()> {
        let columns: Vec<String> = self.0.iter().map(|(c, _)| format!("`{c}`")).collect();
        let sql = format!(
            "INSERT INTO content_meta ({}) VALUES ({})",
            columns.join(", "),
            vec!["?"; columns.len()].join(", ")
        );
        t.prepare_cached(&sql)?
            .execute(params_from_iter(self.0.into_iter().map(|(_, v)| v)))?;
        Ok(())
    }
}

/// What describes the matched title itself (metaEnrichment.ts STALE_ON_REMATCH): cleared when the match
/// changes, so the new one never shows the old one's ratings, trailer or runtime.
const OF_THE_MATCH: [&str; 20] = [
    "rating",
    "ratingCount",
    "imdbId",
    "imdbRating",
    "imdbVotes",
    "rtRating",
    "metascore",
    "omdbCheckedAt",
    "ratingsCheckedAt",
    "tagline",
    "ageRating",
    "runtime",
    "studios",
    "collection",
    "originalTitle",
    "premiered",
    "writers",
    "detailsCheckedAt",
    "trailerKey",
    "logo",
];

/// metaEnrichment.ts storeDetails' patch: only what is known, so that a sparse source blanks nothing.
fn add_details(patch: &mut Patch, d: &Details, lock: Lock, now: u64) {
    patch.set("detailsCheckedAt", sequelize_date(now));
    patch.set_filled("tagline", &d.tagline);
    patch.set_filled("ageRating", &d.age_rating);
    if let Some(minutes) = d.runtime.filter(|m| *m != 0.0) {
        patch.set("runtime", minutes);
    }
    if !d.studios.is_empty() {
        patch.set("studios", d.studios.join(", "));
    }
    patch.set_filled("collection", &d.collection);
    patch.set_filled("originalTitle", &d.original_title);
    patch.set_filled("premiered", &d.premiered);
    if !lock.logo {
        patch.set_filled("logo", &d.logo);
    }
    let mut seen = HashSet::new();
    let writers: Vec<&str> = d
        .people
        .iter()
        .filter(|p| p.kind == "writer" && seen.insert(p.name.as_str()))
        .map(|p| p.name.as_str())
        .take(6)
        .collect();
    if !writers.is_empty() {
        patch.set("writers", writers.join(", "));
    }
}

/// A title to store: what the provider calls it and what was found for it.
pub struct Title<'a> {
    pub id: &'a str,
    pub kind: Kind,
    pub name: &'a str,
    pub category: &'a str,
    pub found: &'a Resolved,
}

/// What a stored title has that a new match may not take, or must.
struct Before {
    poster: Sql,
    backdrop: Sql,
    backdrop_hd: Sql,
    logo: Sql,
    lock: Lock,
    tmdb_id: Option<i64>,
    /// The TMDB id the admin chose ("Fix match").
    pin: Option<i64>,
}

/// Whether a title of My Library has an id to be matched by: the admin's, or its folder's.
fn is_pinned(t: &Transaction, id: &str) -> rusqlite::Result<bool> {
    let item = id.split_once("_L").and_then(|(_, n)| n.parse::<i64>().ok());
    t.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM local_items WHERE id = ?1 AND (IFNULL(tmdbIdLocked, 0) != 0 OR IFNULL(tmdbIdHint, 0) != 0))",
    )?
    .query_row([item], |r| r.get(0))
}

fn before(t: &Transaction, id: &str) -> rusqlite::Result<Option<Before>> {
    let row = t
        .prepare_cached(
            "SELECT poster, backdrop, backdropHd, logo, tmdbId, CAST(artLocked AS TEXT), NULLIF(tmdbIdLocked, 0) FROM content_meta WHERE id = ?1",
        )?
        .query_row([id], |r| {
            let before = Before {
                poster: r.get(0)?,
                backdrop: r.get(1)?,
                backdrop_hd: r.get(2)?,
                logo: r.get(3)?,
                tmdb_id: r.get(4)?,
                pin: r.get(6)?,
                lock: Lock::default(),
            };
            Ok((before, r.get::<_, Option<String>>(5)?))
        })
        .optional()?;
    let Some((mut before, lock)) = row else {
        return Ok(None);
    };
    before.lock = lock_of(lock.as_deref())?;
    Ok(Some(before))
}

/// metaEnrichment.ts upsertContent: the title as TMDB, or without a match the provider, has it now.
/// `choose_shown` has to run after the last title of a pass. False: nothing was written, for the admin has
/// chosen another match by now; what was found is not to be kept either.
pub fn store(
    c: &mut Connection,
    rules: &Rules,
    merges: &Merges,
    t: &Title,
    now: u64,
) -> rusqlite::Result<bool> {
    write_title(c, rules, merges, t, (now, now), How::Found)
}

/// As `store`, for a pass that read the title in a list, or its row, at `read_at`: a title hidden since is not
/// made again (false). `read_at` 0: only a row that is there is refreshed, or one that was never hidden made.
pub fn store_listed(
    c: &mut Connection,
    rules: &Rules,
    merges: &Merges,
    t: &Title,
    (read_at, now): (u64, u64),
) -> rusqlite::Result<bool> {
    write_title(c, rules, merges, t, (read_at, now), How::Found)
}

/// `store_open`, in the same way.
pub fn store_open_listed(
    c: &mut Connection,
    rules: &Rules,
    merges: &Merges,
    t: &Title,
    (read_at, now): (u64, u64),
) -> rusqlite::Result<bool> {
    write_title(c, rules, merges, t, (read_at, now), How::Open)
}

/// The same with what was kept for the title that had its id before (enrich_run.rs `forget_if_another`): only a new
/// row, open, and what that one was called stays noted until there is an answer.
pub fn store_old_listed(
    c: &mut Connection,
    rules: &Rules,
    merges: &Merges,
    t: &Title,
    (read_at, now): (u64, u64),
) -> rusqlite::Result<bool> {
    write_title(c, rules, merges, t, (read_at, now), How::Old)
}

/// The admin's own "Fix match" (metaEnrichment.ts applyMatch): stored whatever was chosen before, with its
/// new pin in the same transaction. None: a title may be matched by itself again.
pub fn store_by_hand(
    c: &mut Connection,
    rules: &Rules,
    merges: &Merges,
    t: &Title,
    pin: Option<i64>,
    now: u64,
) -> rusqlite::Result<()> {
    write_title(c, rules, merges, t, (now, now), How::ByHand(pin)).map(|_| ())
}

/// As `store`, and pinned to its new match in the same transaction: a pass that is certain, so that no other
/// matches the title again. False, nothing written: the admin has chosen another match, or the title is gone.
pub fn store_pinned(
    c: &mut Connection,
    rules: &Rules,
    merges: &Merges,
    t: &Title,
    now: u64,
) -> rusqlite::Result<bool> {
    write_title(c, rules, merges, t, (now, now), How::Certain)
}

/// A title TMDB gave no answer for, as the provider has it: it is in the lists, and without `enrichedAt`
/// it is asked for again. No answer says nothing about a title that is there: that one is left as it is.
/// But one of My Library that has no match and no id to be matched by has nothing to lose, and takes its
/// new name and year. Whether anything was stored.
pub fn store_open(
    c: &mut Connection,
    rules: &Rules,
    merges: &Merges,
    t: &Title,
    now: u64,
) -> rusqlite::Result<bool> {
    write_title(c, rules, merges, t, (now, now), How::Open)
}

/// Where what is stored comes from.
#[derive(Clone, Copy)]
enum How {
    /// A pass asked, and has an answer.
    Found,
    /// The same, and it is pinned to that.
    Certain,
    /// There was no answer.
    Open,
    /// The same: what is stored was found for another year of the name.
    Old,
    /// The admin chose it, with this pin.
    ByHand(Option<i64>),
}

fn write_title(
    c: &mut Connection,
    rules: &Rules,
    merges: &Merges,
    title: &Title,
    (read_at, now): (u64, u64),
    how: How,
) -> rusqlite::Result<bool> {
    let is_answered = !matches!(how, How::Open | How::Old);
    let Title {
        id,
        kind,
        name,
        category,
        found,
    } = *title;
    let input = KeyInput {
        kind: word(kind),
        name,
        year: Some(&found.year),
        tmdb_id: found.tmdb_id,
        category: Some(category),
    };
    let key = group_key(rules, merges.resolved(), &input).ok_or_else(|| odd("the name"))?;
    let shown_name = display_name_of(rules, word(kind), name).ok_or_else(|| odd("the name"))?;
    let date = sequelize_date(now);

    let t = writing(c)?;
    let mut before = before(&t, id)?;
    let is_new = before.is_none();
    if !is_answered
        && let Some(b) = &before
        && (category != LOCAL
            || b.tmdb_id.is_some_and(|n| n != 0)
            || b.pin.is_some()
            || is_pinned(&t, id)?)
    {
        return Ok(false);
    }
    // The admin may have chosen a match while this one was looked for: that one stays.
    if matches!(how, How::Found | How::Certain)
        && let Some(pin) = before.as_ref().and_then(|b| b.pin)
        && found.tmdb_id != Some(pin)
    {
        return Ok(false);
    }
    if is_new && matches!(how, How::Certain) {
        return Ok(false);
    }
    if is_new && hidden_at(&t, id)?.is_some_and(|at| at > read_at) {
        return Ok(false);
    }
    let mut patch = Patch::default();
    let kept = if is_new { read_work(&t, id)? } else { None };
    let is_back = kept.is_some();
    if let Some(kept) = kept {
        patch.set("artLocked", kept.art_locked);
        patch.set("tmdbIdLocked", kept.pin);
        before = Some(kept.before);
    }
    match how {
        How::ByHand(pin) => patch.set("tmdbIdLocked", pin),
        How::Certain => patch.set("tmdbIdLocked", found.tmdb_id),
        How::Found | How::Open | How::Old => {}
    }
    let known_id = before.as_ref().and_then(|b| b.tmdb_id).filter(|n| *n != 0);
    let lock = before.as_ref().map_or(Lock::default(), |b| b.lock);

    if known_id.is_some_and(|known| known != found.tmdb_id.unwrap_or(0)) {
        for column in OF_THE_MATCH {
            patch.set(column, Sql::Null);
        }
    }
    patch.set("type", word(kind).to_string());
    patch.set("name", name.to_string());
    patch.set("poster", found.poster.clone());
    patch.set("backdrop", found.backdrop.clone());
    patch.set("backdropHd", found.backdrop_hd.clone());
    patch.set("year", found.year.clone());
    patch.set("originalLanguage", found.original_language.clone());
    // Matched to none: the old id goes, or its cast and details would come back.
    patch.set("tmdbId", found.tmdb_id);
    patch.set("source", found.source.to_string());
    // Without an answer the title stays open, or as it was.
    if is_answered {
        patch.set("enrichedAt", date.clone());
    }
    patch.set("groupKey", key);
    patch.set("trimmedName", shown_name);
    patch.set("portalCategoryId", category.to_string());
    patch.set("cast", found.cast.clone());
    patch.set("director", found.director.clone());
    patch.set("overview", found.overview.clone());
    // Only when known: an answer kept from before ratings were stored must not blank one.
    if let Some(rating) = found.rating {
        patch.set("rating", rating);
        patch.set("ratingCount", found.rating_count);
    }
    patch.set_filled("imdbId", &found.imdb_id);
    patch.set_filled("trailerKey", &found.trailer_key);
    if let Some(details) = &found.details {
        add_details(&mut patch, details, lock, now);
    }
    patch.set("updatedAt", date.clone());
    // The admin's own images last.
    if let Some(b) = before {
        if lock.poster {
            patch.set("poster", b.poster);
        }
        if lock.backdrop {
            patch.set("backdrop", b.backdrop);
            patch.set("backdropHd", b.backdrop_hd);
        }
        if lock.logo {
            patch.set("logo", b.logo);
        }
    }
    if is_new {
        patch.set("id", id.to_string());
        patch.set("createdAt", date);
        patch.insert(&t)?;
    } else {
        patch.update(&t, id)?;
    }
    if is_new {
        forget_hidden(&t, id, now)?;
        t.execute(
            "DELETE FROM system_config WHERE key = ?1",
            [hidden_at_key(id)],
        )?;
    }
    if !matches!(how, How::Old) {
        t.execute("DELETE FROM system_config WHERE key = ?1", [was_key(id)])?;
    }
    if is_back {
        t.execute("DELETE FROM system_config WHERE key = ?1", [kept_key(id)])?;
    }
    replace_tags(&t, Tags::Genres, id, &found.genres, None)?;
    replace_tags(&t, Tags::Countries, id, &found.countries, None)?;
    replace_tags(&t, Tags::Themes, id, &found.themes, None)?;
    if let Some(people) = found.details.as_ref().map(|d| &d.people)
        && !people.is_empty()
    {
        store_people(&t, &title_key(kind, id, found.tmdb_id), people)?;
    }
    t.commit()?;
    Ok(true)
}

/// metaEnrichment.ts storeDetails: what a title's page shows, and its cast and crew. Nothing for an
/// unknown title.
pub fn store_details(t: &Transaction, id: &str, d: &Details, now: u64) -> rusqlite::Result<()> {
    let row = t
        .prepare_cached(
            "SELECT type, tmdbId, CAST(artLocked AS TEXT) FROM content_meta WHERE id = ?1",
        )?
        .query_row([id], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .optional()?;
    let Some((kind, tmdb_id, lock)) = row else {
        return Ok(());
    };
    let mut patch = Patch::default();
    add_details(&mut patch, d, lock_of(lock.as_deref())?, now);
    patch.set("updatedAt", sequelize_date(now));
    patch.update(t, id)?;
    if d.people.is_empty() {
        return Ok(());
    }
    let kind = if kind.as_deref() == Some("series") {
        Kind::Series
    } else {
        Kind::Movie
    };
    store_people(t, &title_key(kind, id, tmdb_id), &d.people)
}

// ── hiding ─────────────────────────────────────────────────────────────────────

/// What the caller takes out of the category lists after `hide`: in each of `lists` (keys of
/// `xtream_cache`, where there is one) the entries whose `stream_id` (`vod_streams_*`) or `series_id`
/// (`series_list_*`) is `id` as text. Discover's kept answers are made anew too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TakeOut {
    pub id: String,
    pub lists: Vec<String>,
}

/// profileIds.ts ofOtherProfile: whether a portal id is in another profile's range (2^48 each).
fn of_other_profile(id: &str, slot: i64) -> bool {
    const MAX_SAFE: i64 = (1 << 53) - 1;
    let is_plain = id.len() <= 16 && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit());
    match id.parse::<i64>() {
        Ok(n) if is_plain => (if n <= MAX_SAFE { n >> 48 } else { 0 }) != slot,
        _ => false,
    }
}

/// Notes a hidden title someone has progress of, until the sweep decides (enrich_run.rs end_hidden). The
/// time counts from when it went: again when it had come back, not when it is hidden while it is gone.
fn note_hidden(
    t: &Transaction,
    id: &str,
    category: &str,
    was_there: bool,
    now: u64,
) -> rusqlite::Result<()> {
    let text = read_config(t, HIDDEN_KEY)?.filter(|v| v != "null");
    let mut hidden = JsObject::from_js(text.as_deref().unwrap_or("{}"))
        .ok_or_else(|| odd("the hidden titles"))?;
    if was_there || hidden.get(id).is_none_or(|v| v == "null") {
        let note = format!("{{\"category\":{},\"at\":{now}}}", quoted(category));
        hidden.set(id, Some(note));
    }
    write_config(t, HIDDEN_KEY, &hidden.to_json(), now)
}

fn hidden_at_key(id: &str) -> String {
    format!("hidden_at:{id}")
}

/// When the title was hidden. None: it was not, or it is back.
fn hidden_at(t: &Transaction, id: &str) -> rusqlite::Result<Option<u64>> {
    let at = read_config(t, &hidden_at_key(id))?;
    Ok(at.and_then(|at| at.parse().ok()))
}

/// metaEnrichment.ts noteHiddenAt; those of a month ago go.
fn note_hidden_at(t: &Transaction, id: &str, at: u64, now: u64) -> rusqlite::Result<()> {
    const KEPT_MS: u64 = 30 * 24 * 60 * 60 * 1000;
    write_config(t, &hidden_at_key(id), &at.to_string(), now)?;
    t.execute(
        "DELETE FROM system_config WHERE key LIKE 'hidden_at:%' AND updatedAt < ?1",
        [sequelize_date(now.saturating_sub(KEPT_MS))],
    )?;
    Ok(())
}

/// A title is back: it is no longer noted. A list that cannot be read stays, and ends nothing.
fn forget_hidden(t: &Transaction, id: &str, now: u64) -> rusqlite::Result<()> {
    let text = read_config(t, HIDDEN_KEY)?;
    if let Some(mut hidden) = text.as_deref().and_then(JsObject::from_js)
        && hidden.get(id).is_some()
    {
        hidden.remove(id);
        write_config(t, HIDDEN_KEY, &hidden.to_json(), now)?;
    }
    Ok(())
}

/// metaEnrichment.ts hideTitle: takes a title out of the catalog, and shows another copy of it if it was
/// the one shown. What viewers have of it stays, and what the admin chose for it; both are on the title again when
/// that is listed again.
/// `category`: where it was looked up. `slot`: the active profile's; another profile's title is left.
pub fn hide(
    c: &mut Connection,
    id: &str,
    category: Option<&str>,
    slot: i64,
    now: u64,
) -> rusqlite::Result<TakeOut> {
    hide_until(c, id, category, slot, (now, now))
}

/// As `hide`, for a scan (list_catchup.rs `Gone`), which takes what it hides out of its list only after the last
/// of them: a list read until then still has the title, and proves nothing.
pub fn hide_for_scan(
    c: &mut Connection,
    id: &str,
    category: Option<&str>,
    slot: i64,
    now: u64,
) -> rusqlite::Result<TakeOut> {
    /// metaEnrichment.ts SCAN_WRITES_MS.
    const SCAN_WRITES_MS: u64 = 10 * 60 * 1000;
    hide_until(c, id, category, slot, (now + SCAN_WRITES_MS, now))
}

fn hide_until(
    c: &mut Connection,
    id: &str,
    category: Option<&str>,
    slot: i64,
    (at, now): (u64, u64),
) -> rusqlite::Result<TakeOut> {
    let raw = ["movie_", "series_"]
        .iter()
        .find_map(|p| id.strip_prefix(p))
        .unwrap_or(id);
    if of_other_profile(raw, slot) {
        return Ok(TakeOut::default());
    }
    let category = category.filter(|c| !c.is_empty());
    let t = writing(c)?;
    let row = t
        .prepare_cached(
            "SELECT portalCategoryId, groupKey, isRepresentative FROM content_meta WHERE id = ?1",
        )?
        .query_row([id], |r| {
            Ok((
                filled(r.get(0)?),
                filled(r.get(1)?),
                r.get::<_, Option<bool>>(2)?,
            ))
        })
        .optional()?;
    let own = row.as_ref().and_then(|r| r.0.as_deref());
    let is_watched: bool = t.query_row(
        "SELECT EXISTS (SELECT 1 FROM user_progress WHERE mediaId = ?1)",
        [id],
        |r| r.get(0),
    )?;
    if is_watched {
        let known = [own, category]
            .into_iter()
            .flatten()
            .find(|c| *c != "*")
            .unwrap_or("*");
        note_hidden(&t, id, known, row.is_some(), now)?;
    }
    note_hidden_at(&t, id, at, now)?;
    let mut lists: Vec<String> = Vec::new();
    for category in [category, own].into_iter().flatten() {
        let list = if id.starts_with("movie_") {
            format!("vod_streams_{category}")
        } else {
            format!("series_list_{category}")
        };
        if !lists.contains(&list) {
            lists.push(list);
        }
    }
    if let Some((_, group, is_shown)) = row {
        keep_work(&t, id, now)?;
        note_was(&t, id, now)?;
        remove_tags(&t, id)?;
        t.execute("DELETE FROM content_meta WHERE id = ?1", [id])?;
        if let (Some(group), Some(true)) = (group, is_shown) {
            show_another(&t, &group, now)?;
        }
    }
    t.commit()?;
    Ok(TakeOut {
        id: raw.to_string(),
        lists,
    })
}

/// The copy that takes a hidden one's place, as `choose_shown` would have it: TMDB's match, then My
/// Library's, then one with a poster, then the newest, then the smaller id.
fn show_another(t: &Transaction, group: &str, now: u64) -> rusqlite::Result<()> {
    let copies = t
        .prepare_cached(
            "SELECT id, source, portalCategoryId, poster, enrichedAt FROM content_meta WHERE groupKey = ?1",
        )?
        .query_map([group], |r| {
            let is = |i: usize, what: &str| -> rusqlite::Result<bool> {
                Ok(r.get::<_, Option<String>>(i)?.as_deref() == Some(what))
            };
            let at: Option<String> = r.get(4)?;
            Ok((
                (is(1, "tmdb")?, is(2, LOCAL)?, filled(r.get(3)?).is_some()),
                at.and_then(|date| parse_sequelize_date(&date)).unwrap_or(0),
                Reverse(r.get::<_, String>(0)?),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let best = copies.into_iter().max().map(|(_, _, Reverse(id))| id);
    let Some(best) = best else {
        return Ok(());
    };
    t.execute(
        "UPDATE content_meta SET isRepresentative = 1, updatedAt = ?2 WHERE id = ?1 AND isRepresentative IS NOT 1",
        params![best, sequelize_date(now)],
    )?;
    for table in Tags::ALL {
        let table = table.table();
        t.prepare_cached(&format!(
            "UPDATE {table} SET isRepresentative = 1 WHERE contentId = ?1 AND isRepresentative IS NOT 1"
        ))?
        .execute([&best])?;
    }
    Ok(())
}

// ── which copy is shown ────────────────────────────────────────────────────────

/// The order of a group's copies, the shown one first.
const BEST_FIRST: &str = "(source = 'tmdb') DESC, (portalCategoryId = 'local') DESC, poster IS NOT NULL DESC, enrichedAt DESC, id ASC";

/// Sets one group right: its best copy is shown, the others and their tags are not. How many rows were
/// wrong.
fn settle_group(t: &Transaction, group: &str) -> rusqlite::Result<usize> {
    let best: Option<String> = t
        .prepare_cached(&format!(
            "SELECT id FROM content_meta WHERE groupKey = ?1 ORDER BY {BEST_FIRST} LIMIT 1"
        ))?
        .query_row([group], |r| r.get(0))
        .optional()?;
    let Some(best) = best else {
        return Ok(0);
    };
    let mut written = t
        .prepare_cached(
            "UPDATE content_meta SET isRepresentative = (id = ?2) WHERE groupKey = ?1 AND isRepresentative IS NOT (id = ?2)",
        )?
        .execute([group, &best])?;
    for table in Tags::ALL {
        let table = table.table();
        written += t
            .prepare_cached(&format!(
                "UPDATE {table} SET isRepresentative = (contentId = ?2)
                 WHERE contentId IN (SELECT id FROM content_meta WHERE groupKey = ?1) AND isRepresentative IS NOT (contentId = ?2)"
            ))?
            .execute([group, &best])?;
    }
    Ok(written)
}

/// A title of no group, or tags of no title: not shown.
fn settle_alone(t: &Transaction, id: &str) -> rusqlite::Result<usize> {
    let mut written = t
        .prepare_cached(
            "UPDATE content_meta SET isRepresentative = 0 WHERE id = ?1 AND isRepresentative IS NOT 0",
        )?
        .execute([id])?;
    for table in Tags::ALL {
        let table = table.table();
        written += t
            .prepare_cached(&format!(
                "UPDATE {table} SET isRepresentative = 0 WHERE contentId = ?1 AND isRepresentative IS NOT 0"
            ))?
            .execute([id])?;
    }
    Ok(written)
}

/// The titles that are, or whose tags are, marked shown and should not be, or the other way round. Reads
/// only: the list of shown titles is in this connection's own temporary table, gone at the end.
fn wrongly_shown(c: &mut Connection) -> rusqlite::Result<Vec<String>> {
    let t = c.transaction()?;
    t.execute_batch(&format!(
        "CREATE TEMP TABLE shown_titles (id TEXT PRIMARY KEY) WITHOUT ROWID;
         INSERT INTO temp.shown_titles SELECT id FROM (
             SELECT id, ROW_NUMBER() OVER (PARTITION BY groupKey ORDER BY {BEST_FIRST}) AS place
             FROM content_meta WHERE groupKey IS NOT NULL
         ) WHERE place = 1;"
    ))?;
    let mut parts = vec![
        "SELECT id FROM content_meta WHERE isRepresentative IS NOT (id IN temp.shown_titles)"
            .to_string(),
    ];
    for table in Tags::ALL {
        let table = table.table();
        parts.push(format!(
            "SELECT contentId FROM {table} WHERE contentId IS NOT NULL AND isRepresentative IS NOT (contentId IN temp.shown_titles)"
        ));
    }
    t.prepare(&parts.join(" UNION "))?
        .query_map([], |r| r.get(0))?
        .collect()
}

/// metaEnrichment.ts recomputeRepresentatives: one copy of each title is shown, and its tags say so. How
/// many rows were wrong; 0 when nothing was written.
pub fn choose_shown(c: &mut Connection) -> rusqlite::Result<usize> {
    let wrong = wrongly_shown(c)?;
    let mut settled: HashSet<String> = HashSet::new();
    let mut written = 0;
    for (i, some) in wrong.chunks(AT_ONCE).enumerate() {
        if i > 0 {
            std::thread::sleep(PAUSE);
        }
        let t = writing(c)?;
        for id in some {
            // Looked at again: it may have changed since.
            let group: Option<Option<String>> = t
                .prepare_cached("SELECT groupKey FROM content_meta WHERE id = ?1")?
                .query_row([id], |r| r.get(0))
                .optional()?;
            match group.flatten() {
                None => written += settle_alone(&t, id)?,
                Some(group) => {
                    if !settled.contains(&group) {
                        written += settle_group(&t, &group)?;
                        settled.insert(group);
                    }
                }
            }
        }
        t.commit()?;
    }
    Ok(written)
}

// ── merging ────────────────────────────────────────────────────────────────────

/// A merge that was made.
#[derive(Debug)]
pub struct Merged {
    /// The group merged away, and the one its copies are in now.
    pub from: String,
    pub to: String,
    pub moved: usize,
    /// The merges from now on: whoever keeps them in memory takes these.
    pub merges: Merges,
}

/// A merge that was undone.
#[derive(Debug)]
pub struct Unmerged {
    pub moved: usize,
    pub merges: Merges,
}

/// A title as grouping reads it.
struct Grouped {
    id: String,
    kind: String,
    name: String,
    year: Option<String>,
    tmdb_id: Option<i64>,
    category: Option<String>,
    group: Option<String>,
    trimmed: Option<String>,
}

const GROUPED: &str = "SELECT id, type, name, year, tmdbId, portalCategoryId, groupKey, trimmedName FROM content_meta";

impl Grouped {
    fn read(r: &rusqlite::Row) -> rusqlite::Result<Grouped> {
        Ok(Grouped {
            id: r.get(0)?,
            kind: r.get(1)?,
            name: r.get(2)?,
            year: r.get(3)?,
            tmdb_id: r.get(4)?,
            category: r.get(5)?,
            group: filled(r.get(6)?),
            trimmed: filled(r.get(7)?),
        })
    }

    fn find(t: &Transaction, id: &str) -> rusqlite::Result<Option<Grouped>> {
        t.query_row(&format!("{GROUPED} WHERE id = ?1"), [id], Grouped::read)
            .optional()
    }

    /// Its group by its own name, year and match.
    fn natural(&self, rules: &Rules) -> rusqlite::Result<String> {
        let input = KeyInput {
            kind: &self.kind,
            name: &self.name,
            year: self.year.as_deref(),
            tmdb_id: self.tmdb_id,
            category: self.category.as_deref(),
        };
        natural_group_key(rules, &input).ok_or_else(|| odd("a name"))
    }

    fn shown_name(&self) -> &str {
        self.trimmed.as_deref().unwrap_or(&self.name)
    }
}

/// metaEnrichment.ts regroupKeys: titles in one of `groups` that belong to another under `merges` go
/// there; then one copy is shown in each group that had to do with it. How many went.
fn regroup(
    t: &Transaction,
    rules: &Rules,
    merges: &Merges,
    kind: &str,
    groups: &[&str],
    now: u64,
) -> rusqlite::Result<usize> {
    let mut touched: BTreeSet<String> = groups.iter().map(|g| g.to_string()).collect();
    let mut titles = Vec::new();
    for group in &touched {
        let mut found =
            t.prepare_cached(&format!("{GROUPED} WHERE type = ?1 AND groupKey = ?2"))?;
        for title in found.query_map([kind, group], Grouped::read)? {
            titles.push(title?);
        }
    }
    let date = sequelize_date(now);
    let mut moved = 0;
    for title in titles {
        let natural = title.natural(rules)?;
        let group = merges.target(&natural);
        if title.group.as_deref() == Some(group) {
            continue;
        }
        t.prepare_cached("UPDATE content_meta SET groupKey = ?2, updatedAt = ?3 WHERE id = ?1")?
            .execute(params![title.id, group, date])?;
        touched.insert(group.to_string());
        moved += 1;
    }
    for group in &touched {
        settle_group(t, group)?;
    }
    Ok(moved)
}

/// metaEnrichment.ts mergeTitles, the admin's "Merge with…": every copy of `from`'s title becomes a
/// version of `into`'s, and so does each new copy. No title goes, so nothing a viewer has does.
pub fn merge(
    c: &mut Connection,
    rules: &Rules,
    from: &str,
    into: &str,
    now: u64,
) -> Result<Merged, Refused> {
    let t = writing(c)?;
    let merges = Merges::read(&t)?;
    let (Some(a), Some(b)) = (Grouped::find(&t, from)?, Grouped::find(&t, into)?) else {
        return Err(Refused::Unknown);
    };
    if a.kind != b.kind {
        return Err(Refused::OtherType);
    }
    let from = a.natural(rules)?;
    let to = match &b.group {
        Some(group) => group.clone(),
        None => merges.target(&b.natural(rules)?).to_string(),
    };
    if let Some(problem) = merges.problem(&from, &to) {
        return Err(problem);
    }
    let mut made = TitleMerge {
        kind: a.kind.clone(),
        from: from.clone(),
        to: to.clone(),
        from_name: a.shown_name().to_string(),
        to_name: b.shown_name().to_string(),
        at: iso(now),
        raw: String::new(),
    };
    made.raw = format!(
        "{{\"type\":{},\"from\":{},\"to\":{},\"fromName\":{},\"toName\":{},\"at\":{}}}",
        quoted(&made.kind),
        quoted(&made.from),
        quoted(&made.to),
        quoted(&made.from_name),
        quoted(&made.to_name),
        quoted(&made.at)
    );
    let merges = merges.changed(&from, Some(made));
    merges.write(&t, now)?;
    let had = a.group.as_deref().unwrap_or(&from);
    let moved = regroup(&t, rules, &merges, &a.kind, &[&from, had], now)?;
    t.commit()?;
    Ok(Merged {
        to: merges.target(&from).to_string(),
        from,
        moved,
        merges,
    })
}

/// metaEnrichment.ts unmergeTitle: the copies of the title whose own group is `from` are a title of their
/// own again. None: there is no such merge.
pub fn unmerge(
    c: &mut Connection,
    rules: &Rules,
    from: &str,
    now: u64,
) -> Result<Option<Unmerged>, Refused> {
    let t = writing(c)?;
    let merges = Merges::read(&t)?;
    let Some(merge) = merges.list().iter().find(|m| m.from == from) else {
        return Ok(None);
    };
    let left = merges.changed(from, None);
    left.write(&t, now)?;
    let moved = regroup(&t, rules, &left, &merge.kind, &[merges.target(from)], now)?;
    t.commit()?;
    Ok(Some(Unmerged {
        moved,
        merges: left,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmdb_meta::Person;
    use portalcast_base::testing::fill;
    use rusqlite::types::ValueRef;
    use serde_json::{Map, json};
    use std::collections::BTreeMap;

    type Row = Map<String, Value>;
    type Tables = BTreeMap<String, Vec<Row>>;

    const TABLES: [(&str, &str); 9] = [
        ("content_meta", "id"),
        ("content_genres", "id"),
        ("content_countries", "id"),
        ("content_themes", "id"),
        ("people", "id"),
        ("title_people", "rowid"),
        ("system_config", "key"),
        ("user_progress", "userId, mediaId"),
        ("user_list", "userId, contentId"),
    ];
    const NOW: u64 = 1_798_000_000_000;

    // ── recorded values ────────────────────────────────────────────────────────

    fn text(v: &Value) -> Option<String> {
        v.as_str().map(String::from)
    }

    fn texts(v: &Value) -> Vec<String> {
        v.as_array().unwrap().iter().filter_map(text).collect()
    }

    fn people_of(v: &Value) -> Vec<Person> {
        let kinds = ["cast", "director", "writer", "creator"];
        let one = |p: &Value| Person {
            kind: kinds.into_iter().find(|k| p["kind"] == *k).unwrap(),
            name: text(&p["name"]).unwrap(),
            role: text(&p["role"]),
            order: p["order"].as_i64().unwrap(),
            tmdb_person_id: p["tmdbPersonId"].as_i64(),
            photo: text(&p["photo"]),
            gender: p["gender"].as_i64(),
        };
        v.as_array().unwrap().iter().map(one).collect()
    }

    fn details_of(v: &Value) -> Option<Details> {
        (!v.is_null()).then(|| Details {
            tagline: text(&v["tagline"]),
            age_rating: text(&v["ageRating"]),
            runtime: v["runtime"].as_f64(),
            studios: texts(&v["studios"]),
            collection: text(&v["collection"]),
            original_title: text(&v["originalTitle"]),
            premiered: text(&v["premiered"]),
            logo: text(&v["logo"]),
            people: people_of(&v["people"]),
        })
    }

    fn found_of(v: &Value) -> Resolved {
        let sources = ["tmdb", "provider", "none"];
        Resolved {
            poster: text(&v["poster"]),
            backdrop: text(&v["backdrop"]),
            backdrop_hd: text(&v["backdropHd"]),
            year: text(&v["year"]).unwrap(),
            original_language: text(&v["originalLanguage"]),
            tmdb_id: v["tmdbId"].as_i64(),
            source: sources.into_iter().find(|s| v["source"] == *s).unwrap(),
            genres: texts(&v["genres"]),
            countries: texts(&v["countries"]),
            themes: texts(&v["themes"]),
            cast: text(&v["cast"]),
            director: text(&v["director"]),
            overview: text(&v["overview"]),
            rating: v["rating"].as_f64(),
            rating_count: v["ratingCount"].as_i64(),
            imdb_id: text(&v["imdbId"]),
            trailer_key: text(&v["trailerKey"]),
            details: details_of(&v["details"]),
        }
    }

    // ── a small database ───────────────────────────────────────────────────────

    fn database(tables: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        assert!(crate::schema::prepare(&conn).failures.is_empty());
        fill(&conn, tables);
        // A recording leaves out what is NULL, and this column has a default.
        for title in tables["content_meta"].as_array().into_iter().flatten() {
            if title.get("source").is_none() {
                let sql = "UPDATE content_meta SET source = NULL WHERE id = ?1";
                conn.execute(sql, [title["id"].as_str().unwrap()]).unwrap();
            }
        }
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        conn
    }

    /// Every row as SQLite holds it, without what is NULL.
    fn dump(conn: &Connection) -> Tables {
        let one = |(table, order): (&str, &str)| {
            let mut read = conn
                .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
                .unwrap();
            let names: Vec<String> = read.column_names().map(|c| c.to_string()).collect();
            let rows = read
                .query_map([], |r| {
                    let mut row = Row::new();
                    for (i, name) in names.iter().enumerate() {
                        let value = match r.get_ref(i)? {
                            ValueRef::Null => continue,
                            ValueRef::Integer(n) => json!(n),
                            // JavaScript has one kind of number.
                            ValueRef::Real(f) if f.fract() == 0.0 => json!(f as i64),
                            ValueRef::Real(f) => json!(f),
                            ValueRef::Text(s) => json!(std::str::from_utf8(s).unwrap()),
                            ValueRef::Blob(_) => panic!("a blob in {table}"),
                        };
                        row.insert(name.clone(), value);
                    }
                    Ok(row)
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (table.to_string(), rows)
        };
        TABLES.into_iter().map(one).collect()
    }

    fn by<'a>(rows: &'a [Row], column: &str) -> BTreeMap<&'a str, Vec<&'a Row>> {
        let mut out: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
        for row in rows {
            out.entry(row[column].as_str().unwrap())
                .or_default()
                .push(row);
        }
        out
    }

    fn tags_of<'a>(rows: &[&'a Row]) -> Vec<(&'a Value, Option<i64>)> {
        let flag = |r: &Row| r.get("isRepresentative").and_then(Value::as_i64);
        rows.iter().map(|r| (&r["value"], flag(r))).collect()
    }

    /// Node's rows and ours. The ids of tags and credits are not compared, only their order within a title;
    /// and tags that were not written again may keep their flag where Node has NULL.
    fn compare(label: &str, node: &Tables, ours: &Tables, before: &Tables) {
        for (table, want) in node {
            let got = &ours[table];
            if table == "title_people" {
                assert_eq!(
                    by(got, "titleKey"),
                    by(want, "titleKey"),
                    "{label}: {table}"
                );
            } else if Tags::ALL.iter().any(|t| t.table() == table) {
                let (got, want) = (by(got, "contentId"), by(want, "contentId"));
                let old = by(&before[table], "contentId");
                assert_eq!(
                    got.keys().collect::<Vec<_>>(),
                    want.keys().collect::<Vec<_>>(),
                    "{label}: {table}"
                );
                for (id, want) in &want {
                    let (got, want) = (tags_of(&got[id]), tags_of(want));
                    let is_kept = old.get(id).is_some_and(|o| tags_of(o) == got)
                        && want.iter().all(|w| w.1.is_none())
                        && got.iter().map(|g| g.0).eq(want.iter().map(|w| w.0));
                    assert!(
                        got == want || is_kept,
                        "{label}: {table} {id}\n ours {got:?}\n Node {want:?}"
                    );
                }
            } else {
                assert_eq!(got.len(), want.len(), "{label}: {table}");
                for (got, want) in got.iter().zip(want) {
                    assert_eq!(got, want, "{label}: {table}");
                }
            }
        }
    }

    // ── the steps ──────────────────────────────────────────────────────────────

    fn answer(done: Result<Value, Refused>) -> rusqlite::Result<Value> {
        match done {
            Ok(v) => Ok(v),
            Err(Refused::Database(e)) => Err(e),
            Err(refused) => Ok(json!({ "refused": refused.message() })),
        }
    }

    /// One recorded step; what it answers, and what is to leave the lists.
    fn take(
        conn: &mut Connection,
        rules: &Rules,
        step: &Value,
    ) -> rusqlite::Result<(Value, TakeOut)> {
        let s = |key: &str| step[key].as_str().unwrap_or_default();
        let now = step["now"].as_u64().unwrap();
        let mut out = (Value::Null, TakeOut::default());
        match s("do") {
            what @ ("store" | "open" | "hand") => {
                let title = Title {
                    id: s("id"),
                    kind: if s("kind") == "series" {
                        Kind::Series
                    } else {
                        Kind::Movie
                    },
                    name: s("name"),
                    category: s("category"),
                    found: &found_of(&step["found"]),
                };
                let merges = Merges::read(conn)?;
                if what == "store" {
                    store(conn, rules, &merges, &title, now)?;
                } else if what == "hand" {
                    let pin = step["pin"].as_i64();
                    store_by_hand(conn, rules, &merges, &title, pin, now)?;
                } else {
                    store_open(conn, rules, &merges, &title, now)?;
                }
            }
            "details" => {
                let t = writing(conn)?;
                store_details(&t, s("id"), &details_of(&step["details"]).unwrap(), now)?;
                t.commit()?;
            }
            "tags" => {
                let table = Tags::ALL.into_iter().find(|t| t.table() == s("table"));
                let t = writing(conn)?;
                let values = texts(&step["values"]);
                replace_tags(
                    &t,
                    table.unwrap(),
                    s("id"),
                    &values,
                    step["shown"].as_bool(),
                )?;
                t.commit()?;
            }
            "people" => {
                let t = writing(conn)?;
                store_people(&t, s("key"), &people_of(&step["people"]))?;
                t.commit()?;
            }
            "hide" => {
                let slot = step["slot"].as_i64().unwrap();
                out.1 = hide(conn, s("id"), step["category"].as_str(), slot, now)?;
            }
            "shown" => {
                choose_shown(conn)?;
            }
            "merge" => {
                let done = merge(conn, rules, s("from"), s("into"), now);
                out.0 =
                    answer(done.map(|m| json!({ "from": m.from, "to": m.to, "moved": m.moved })))?;
            }
            "unmerge" => {
                let done = unmerge(conn, rules, s("from"), now);
                out.0 =
                    answer(done.map(|m| m.map_or(Value::Null, |m| json!({ "moved": m.moved }))))?;
            }
            "sql" => conn.execute_batch(s("sql"))?,
            other => panic!("{other}"),
        }
        Ok(out)
    }

    /// What the owner of the lists does with a TakeOut.
    fn take_out(lists: &mut Value, gone: &TakeOut) {
        for key in &gone.lists {
            let field = if key.starts_with("vod_streams_") {
                "stream_id"
            } else {
                "series_id"
            };
            if let Some(list) = lists.get_mut(key).and_then(Value::as_array_mut) {
                list.retain(|item| match &item[field] {
                    Value::String(id) => *id != gone.id,
                    Value::Number(id) => id.to_string() != gone.id,
                    _ => true,
                });
            }
        }
    }

    /// Whole tables, or the rows that changed or went.
    fn follow(node: &mut Tables, after: &Value) {
        for (table, now) in after.as_object().unwrap() {
            if now.is_array() {
                node.extend(tables_of(&json!({ table: now })));
                continue;
            }
            let key = if table == "system_config" {
                "key"
            } else {
                "id"
            };
            let gone = now["gone"].as_array().unwrap();
            let set = now["set"].as_array().unwrap();
            let rows = node.get_mut(table).unwrap();
            rows.retain(|r| !gone.contains(&r[key]) && set.iter().all(|s| s[key] != r[key]));
            rows.extend(set.iter().map(|r| r.as_object().unwrap().clone()));
            // As SQLite orders them.
            rows.sort_by_key(|r| (r[key].as_i64(), text(&r[key])));
        }
    }

    fn tables_of(v: &Value) -> Tables {
        let rows = |v: &Value| -> Vec<Row> {
            let list = v.as_array().unwrap().iter();
            list.map(|r| r.as_object().unwrap().clone()).collect()
        };
        let all = v.as_object().unwrap().iter();
        all.map(|(t, r)| (t.clone(), rows(r))).collect()
    }

    fn recorded() -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(portalcast_base::testing::cases().join("title-store.json"))
                .unwrap(),
        )
        .unwrap()
    }

    /// Takes the recorded steps and compares after each that has rows; how many were compared.
    fn replay(data: &Value) -> usize {
        let rules = Rules::new(None);
        let mut compared = 0;
        for scenario in data["scenarios"].as_array().unwrap() {
            let mut conn = database(&scenario["before"]);
            let mut node = tables_of(&scenario["before"]);
            let mut lists = scenario["lists"].clone();
            let mut known = dump(&conn);
            for (i, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
                let label = format!("{}, step {i} ({})", scenario["name"], step["do"]);
                let (answer, gone) =
                    take(&mut conn, &rules, step).unwrap_or_else(|e| panic!("{label}: {e}"));
                assert_eq!(answer, step["answer"], "{label}");
                take_out(&mut lists, &gone);
                if let Some(want) = step.get("lists") {
                    assert_eq!(&lists, want, "{label}: lists");
                }
                let Some(after) = step.get("after") else {
                    continue;
                };
                follow(&mut node, after);
                let ours = dump(&conn);
                compare(&label, &node, &ours, &known);
                known = ours;
                compared += 1;
            }
        }
        compared
    }

    #[test]
    fn titles_are_stored_hidden_and_merged_as_node_does() {
        let compared = replay(&recorded());
        assert!(compared > 150, "only {compared} steps");
    }

    /// A recording over a copy of a real database (gen-title-store.ts), kept outside the repository.
    #[test]
    fn a_private_recording_gives_the_same_rows() {
        let Ok(path) = std::env::var("TITLE_STORE_PRIVATE") else {
            eprintln!("TITLE_STORE_PRIVATE not set: the private comparison is skipped");
            return;
        };
        let data = std::fs::read_to_string(path).expect("the private file");
        assert_eq!(replay(&serde_json::from_str(&data).unwrap()), 1);
    }

    // ── cut short ──────────────────────────────────────────────────────────────

    /// Counts the rows written from now on; the `at`th fails (0: none does).
    fn count_writes(conn: &Connection, at: usize) {
        let mut sql = format!(
            "DROP TABLE IF EXISTS temp.cut; CREATE TEMP TABLE cut (n INTEGER, at INTEGER); INSERT INTO cut VALUES (0, {at});"
        );
        for (table, _) in TABLES {
            for event in ["INSERT", "UPDATE", "DELETE"] {
                sql += &format!(
                    "CREATE TEMP TRIGGER IF NOT EXISTS cut_{table}_{event} AFTER {event} ON main.{table} BEGIN
                         UPDATE cut SET n = n + 1; SELECT RAISE(ABORT, 'cut') FROM cut WHERE n = at;
                     END;"
                );
            }
        }
        conn.execute_batch(&sql).unwrap();
    }

    fn writes(conn: &Connection) -> i64 {
        conn.query_row("SELECT n FROM temp.cut", [], |r| r.get(0))
            .unwrap()
    }

    /// The database as a recorded scenario has it before its step `until`.
    fn at_step(name: &str, until: usize) -> (Connection, Value) {
        let data = recorded();
        let all = data["scenarios"].as_array().unwrap();
        let scenario = all.iter().find(|s| s["name"] == name).unwrap();
        let mut conn = database(&scenario["before"]);
        let steps = scenario["steps"].as_array().unwrap();
        for step in &steps[..until] {
            take(&mut conn, &Rules::new(None), step).unwrap();
        }
        (conn, steps[until].clone())
    }

    const LIFE: &str = "one title over its life";
    const COPIES: &str = "two copies of one film, the shown one hidden and back";
    const KEPT: &str = "the admin's work outlives a hidden title";
    const MERGED: &str = "titles merged by the admin";

    #[test]
    fn a_cut_at_any_write_leaves_everything_as_it_was() {
        // A new title, the same with another match, a hidden one, the shown ones chosen, a merge, its undoing.
        let cases = [
            (LIFE, 0, "store", 20),
            (LIFE, 7, "store", 6),
            (COPIES, 3, "hide", 12),
            (COPIES, 2, "shown", 10),
            (KEPT, 0, "hide", 3),
            (KEPT, 11, "store", 20),
            (MERGED, 13, "merge", 4),
            (MERGED, 23, "unmerge", 5),
        ];
        for (name, step, what, at_least) in cases {
            let (mut conn, step) = at_step(name, step);
            assert_eq!(step["do"], what, "{name}");
            let whole = dump(&conn);
            let mut cut = 1;
            loop {
                count_writes(&conn, cut);
                match take(&mut conn, &Rules::new(None), &step) {
                    Ok((answer, _)) => {
                        assert_eq!(answer, step["answer"], "{name}: {what}");
                        break;
                    }
                    Err(e) => assert!(e.to_string().contains("cut"), "{name}: {e}"),
                }
                assert_eq!(dump(&conn), whole, "{name}: {what} cut at write {cut}");
                cut += 1;
            }
            assert!(cut > at_least, "{name}: {what} is only {cut} writes");
            assert_ne!(dump(&conn), whole);
        }
    }

    // ── what is written ────────────────────────────────────────────────────────

    #[test]
    fn the_same_title_again_writes_its_row_alone() {
        let (mut conn, step) = at_step(LIFE, 3);
        count_writes(&conn, 0);
        take(&mut conn, &Rules::new(None), &step).unwrap();
        assert_eq!(writes(&conn), 1);
        // Its tags still say that it is shown, so there is nothing to choose.
        assert_eq!(choose_shown(&mut conn).unwrap(), 0);
        assert_eq!(writes(&conn), 1);
    }

    #[test]
    fn choosing_waits_for_nobody_when_nothing_is_wrong() {
        let dir = crate::db::test_folder().join(format!("pc-title-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shown.db");
        let mut conn = crate::db::for_tests(&path);
        assert!(crate::schema::prepare(&conn).failures.is_empty());
        conn.execute_batch(
            "INSERT INTO content_meta (id, groupKey, isRepresentative, createdAt, updatedAt) VALUES ('movie_1', 'movie:a:', 1, '', '')",
        )
        .unwrap();
        conn.busy_timeout(Duration::ZERO).unwrap();
        let mut other = crate::db::for_tests(&path);
        let held = writing(&mut other).unwrap();
        assert_eq!(choose_shown(&mut conn).unwrap(), 0);
        // With something wrong it needs the lock, and says so.
        held.execute_batch("UPDATE content_meta SET isRepresentative = 0")
            .unwrap();
        held.commit().unwrap();
        let held = writing(&mut other).unwrap();
        assert!(choose_shown(&mut conn).is_err());
        drop(held);
        assert_eq!(choose_shown(&mut conn).unwrap(), 1);
        drop((conn, other));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn many_groups_are_set_right_in_turns() {
        let mut conn = database(&json!({}));
        conn.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 2399)
             INSERT INTO content_meta (id, groupKey, source, enrichedAt, createdAt, updatedAt)
             SELECT 'movie_' || i, 'movie:' || (i / 2) || ':', 'none', i % 2, '', '' FROM n;
             INSERT INTO content_genres (contentId, value) SELECT id, 'Drama' FROM content_meta;",
        )
        .unwrap();
        assert_eq!(choose_shown(&mut conn).unwrap(), 4800);
        let shown = |table: &str, id: &str| -> i64 {
            let sql = format!(
                "SELECT COUNT(*) FROM {table} WHERE isRepresentative = CAST(substr({id}, 7) AS INTEGER) % 2"
            );
            conn.query_row(&sql, [], |r| r.get(0)).unwrap()
        };
        assert_eq!(shown("content_meta", "id"), 2400);
        assert_eq!(shown("content_genres", "contentId"), 2400);
        assert_eq!(choose_shown(&mut conn).unwrap(), 0);
    }

    // ── what viewers have ──────────────────────────────────────────────────────

    /// Hidden, chosen, merged, undone, matched anew: no row of a viewer changes, and a title that comes
    /// back has all of them again.
    #[test]
    fn nothing_a_viewer_has_is_ever_lost() {
        let data = recorded();
        let rules = Rules::new(None);
        let mut steps = 0;
        for scenario in data["scenarios"].as_array().unwrap() {
            let mut conn = database(&scenario["before"]);
            // Every title there will be is watched and saved by two viewers, on two profiles.
            let mut ids: BTreeSet<String> = BTreeSet::new();
            let titles = scenario["before"]["content_meta"].as_array().unwrap();
            for v in titles.iter().chain(scenario["steps"].as_array().unwrap()) {
                ids.extend(text(&v["id"]));
            }
            for id in &ids {
                for viewer in [7, 8] {
                    conn.execute(
                        "INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (?1, ?1, ?2, 0.4, 1, '{}', '', '')",
                        params![viewer, id],
                    )
                    .unwrap();
                    conn.execute(
                        "INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (?1, ?1, ?2, 1)",
                        params![viewer, id],
                    )
                    .unwrap();
                }
            }
            let viewers = |c: &Connection| {
                let mut all = dump(c);
                (all.remove("user_progress"), all.remove("user_list"))
            };
            let had = viewers(&conn);
            for step in scenario["steps"].as_array().unwrap() {
                take(&mut conn, &rules, step).unwrap();
                assert_eq!(viewers(&conn), had, "{}: {step}", scenario["name"]);
                steps += 1;
            }
        }
        assert!(steps > 150, "only {steps} steps");

        // Hidden and listed again: the same id, so the same progress and place in My List.
        let (mut conn, again) = at_step(COPIES, 9);
        let count = |c: &Connection| -> (i64, i64) {
            c.query_row(
                "SELECT (SELECT COUNT(*) FROM user_progress p JOIN content_meta m ON m.id = p.mediaId WHERE m.id = 'movie_1'),
                        (SELECT COUNT(*) FROM user_list l JOIN content_meta m ON m.id = l.contentId WHERE m.id = 'movie_1')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(count(&conn), (0, 0));
        take(&mut conn, &rules, &again).unwrap();
        assert_eq!(count(&conn), (2, 2));
    }

    /// Hidden, back, and hidden again more than a week after the first time: the week begins again.
    #[tokio::test]
    async fn a_title_hidden_again_keeps_its_progress_for_another_week() {
        struct Nobody;
        impl crate::list_source::ListSource for Nobody {
            async fn ask(&self, op: &'static str, _: Value) -> crate::list_source::Reply {
                panic!("asked for {op}")
            }
            fn slot(&self) -> u64 {
                0
            }
        }
        const DAY: u64 = 86_400_000;
        let rules = Rules::new(None);
        let (mut conn, step) = at_step(LIFE, 3);
        let found = found_of(&step["found"]);
        let none = Merges::default();
        let known = title("Glass Orchard", &found);
        let noted = |c: &Connection| -> Value {
            let text = read_config(c, HIDDEN_KEY).unwrap().unwrap();
            serde_json::from_str(&text).unwrap()
        };
        hide(&mut conn, "movie_1", None, 0, NOW).unwrap();
        // While it is gone the first time counts.
        hide(&mut conn, "movie_1", Some("1"), 0, NOW + DAY / 2).unwrap();
        assert_eq!(noted(&conn)["movie_1"]["at"], json!(NOW));
        store(&mut conn, &rules, &none, &known, NOW + DAY).unwrap();
        assert_eq!(noted(&conn), json!({}));
        hide(&mut conn, "movie_1", None, 0, NOW + 8 * DAY).unwrap();
        assert_eq!(noted(&conn)["movie_1"]["at"], json!(NOW + 8 * DAY));
        // So too for a note an earlier version left on a title that is there.
        store(&mut conn, &rules, &none, &known, NOW + 9 * DAY).unwrap();
        let old = format!(r#"{{"movie_1":{{"category":"1","at":{NOW}}}}}"#);
        let t = writing(&mut conn).unwrap();
        write_config(&t, HIDDEN_KEY, &old, NOW).unwrap();
        t.commit().unwrap();
        hide(&mut conn, "movie_1", None, 0, NOW + 9 * DAY).unwrap();
        assert_eq!(noted(&conn)["movie_1"]["at"], json!(NOW + 9 * DAY));

        let had = dump(&conn)["user_progress"].clone();
        assert_eq!(had.len(), 2);
        let db = std::sync::Mutex::new(conn);
        let swept = crate::enrich_run::HiddenCtx {
            source: &Nobody,
            db: &db,
            now: NOW + 9 * DAY + 60_000,
        };
        let all = HashSet::from(["1".to_string()]);
        let done = crate::enrich_run::end_hidden(&swept, &all, &all).await;
        assert_eq!(done.ok(), Some(crate::enrich_run::Hidden::default()));
        assert_eq!(dump(&db.lock().unwrap())["user_progress"], had);
    }

    /// A pass that read its list before a title was hidden has it still, for hours: it does not make it again,
    /// whether someone has progress of it or not. One that reads it in a list later does.
    #[test]
    fn a_pass_that_began_before_does_not_bring_a_hidden_title_back() {
        let rules = Rules::new(None);
        for is_watched in [false, true] {
            let (mut conn, step) = at_step(LIFE, 3);
            if !is_watched {
                conn.execute("DELETE FROM user_progress", []).unwrap();
            }
            let found = found_of(&step["found"]);
            let none = Merges::default();
            let known = title("Glass Orchard", &found);
            let c = &mut conn;
            hide(c, "movie_1", None, 0, NOW).unwrap();
            let gone = dump(c);
            for read_at in [0, NOW - 1] {
                let times = (read_at, NOW + 60_000);
                assert!(!store_listed(c, &rules, &none, &known, times).unwrap());
                assert!(!store_open_listed(c, &rules, &none, &known, times).unwrap());
            }
            assert_eq!(dump(c), gone);
            let times = (NOW + 1, NOW + 60_000);
            assert!(store_listed(c, &rules, &none, &known, times).unwrap());
            let left: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM system_config WHERE key LIKE 'hidden_at:%'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(left, 0);
            // A row that is there is refreshed whenever it was read.
            assert!(store_listed(c, &rules, &none, &known, (0, NOW + 60_000)).unwrap());

            // A scan's list still has it for a while.
            hide_for_scan(c, "movie_1", None, 0, NOW + 100_000).unwrap();
            let times = (NOW + 160_000, NOW + 160_000);
            assert!(!store_listed(c, &rules, &none, &known, times).unwrap());
            let times = (NOW + 800_000, NOW + 800_000);
            assert!(store_listed(c, &rules, &none, &known, times).unwrap());
        }
    }

    /// Stored and not pinned, a later pass could match the title again: there is no moment between the two.
    #[test]
    fn a_certain_match_is_stored_and_pinned_or_neither() {
        let rules = Rules::new(None);
        let none = Merges::default();
        let (mut conn, step) = at_step(LIFE, 3);
        let mut found = found_of(&step["found"]);
        found.tmdb_id = Some(900);
        let certain = title("Glass Orchard", &found);
        let whole = dump(&conn);
        let mut cut = 1;
        loop {
            count_writes(&conn, cut);
            match store_pinned(&mut conn, &rules, &none, &certain, NOW) {
                Ok(is_stored) => {
                    assert!(is_stored);
                    break;
                }
                Err(e) => assert!(e.to_string().contains("cut"), "{e}"),
            }
            assert_eq!(dump(&conn), whole, "cut at write {cut}");
            cut += 1;
        }
        assert!(cut > 1);
        let pinned = dump(&conn);
        let row = &pinned["content_meta"][0];
        assert_eq!(
            (&row["tmdbId"], &row["tmdbIdLocked"]),
            (&json!(900), &json!(900))
        );
        // Another pin stays, and a title that is gone does not come back.
        found.tmdb_id = Some(901);
        let other = title("Glass Orchard", &found);
        assert!(!store_pinned(&mut conn, &rules, &none, &other, NOW + 1).unwrap());
        assert_eq!(dump(&conn), pinned);
        let gone = Title {
            id: "movie_99",
            ..title("Glass Orchard", &found)
        };
        assert!(!store_pinned(&mut conn, &rules, &none, &gone, NOW + 1).unwrap());
        assert_eq!(dump(&conn), pinned);
    }

    /// The admin fixes a match while a pass waits for TMDB: the pass's answer comes too late.
    #[test]
    fn a_match_chosen_by_hand_is_not_overwritten() {
        let rules = Rules::new(None);
        let (mut conn, step) = at_step(LIFE, 3);
        let mut found = found_of(&step["found"]);
        let none = Merges::default();
        found.tmdb_id = Some(900);
        let chosen = title("Glass Orchard", &found);
        store_by_hand(&mut conn, &rules, &none, &chosen, Some(900), NOW).unwrap();
        let whole = dump(&conn);
        assert_eq!(whole["content_meta"][0]["tmdbIdLocked"], 900);
        for late in [Some(500), None] {
            let mut found = found.clone();
            found.tmdb_id = late;
            let late = title("Glass Orchard", &found);
            assert!(!store(&mut conn, &rules, &none, &late, NOW + 1).unwrap());
            assert_eq!(dump(&conn), whole);
        }
        // The same match is refreshed, another choice is taken, and so is taking the choice back.
        assert!(store(&mut conn, &rules, &none, &chosen, NOW + 2).unwrap());
        let mut found = found.clone();
        for pin in [Some(901), None] {
            found.tmdb_id = Some(901);
            let other = title("Glass Orchard", &found);
            store_by_hand(&mut conn, &rules, &none, &other, pin, NOW + 3).unwrap();
            let row = &dump(&conn)["content_meta"][0];
            assert_eq!(row["tmdbId"], 901);
            assert_eq!(row.get("tmdbIdLocked").and_then(Value::as_i64), pin);
        }
        found.tmdb_id = Some(902);
        let free = title("Glass Orchard", &found);
        assert!(store(&mut conn, &rules, &none, &free, NOW + 4).unwrap());
    }

    // ── left alone ─────────────────────────────────────────────────────────────

    fn title<'a>(name: &'a str, found: &'a Resolved) -> Title<'a> {
        Title {
            id: "movie_1",
            kind: Kind::Movie,
            name,
            category: "1",
            found,
        }
    }

    #[test]
    fn what_cannot_be_read_exactly_is_left_alone() {
        let rules = Rules::new(None);
        let (mut conn, step) = at_step(LIFE, 3);
        let found = found_of(&step["found"]);
        let whole = dump(&conn);
        let none = Merges::default();
        let name = "Gla\u{17f}s Orchard";
        let e = store(&mut conn, &rules, &none, &title(name, &found), NOW).unwrap_err();
        assert!(is_odd(&e), "{e}");
        assert_eq!(dump(&conn), whole);
        assert!(!is_odd(&rusqlite::Error::QueryReturnedNoRows));

        for (sql, what) in [
            ("UPDATE content_meta SET artLocked = '{\"poster\"'", "store"),
            (
                "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('hidden_titles', '{\"movie_2\"', '', '')",
                "hide",
            ),
            (
                "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('title_merges', '[{]', '', '')",
                "merge",
            ),
        ] {
            conn.execute_batch(sql).unwrap();
            let whole = dump(&conn);
            let is_left = match what {
                "store" => store(
                    &mut conn,
                    &rules,
                    &none,
                    &title("Glass Orchard", &found),
                    NOW,
                )
                .is_err_and(|e| is_odd(&e)),
                "hide" => hide(&mut conn, "movie_1", None, 0, NOW).is_err_and(|e| is_odd(&e)),
                _ => matches!(
                    merge(&mut conn, &rules, "movie_1", "movie_1", NOW),
                    Err(Refused::Odd)
                ),
            };
            assert!(is_left, "{what}");
            assert_eq!(dump(&conn), whole, "{what}");
        }
    }

    #[test]
    fn a_title_without_an_answer_is_new_or_as_it_was() {
        let rules = Rules::new(None);
        let (mut conn, step) = at_step(LIFE, 3);
        let mut found = found_of(&step["found"]);
        (found.tmdb_id, found.source, found.details) = (None, "none", None);
        let none = Merges::default();
        let whole = dump(&conn);
        let known = title("Glass Orchard", &found);
        assert!(!store_open(&mut conn, &rules, &none, &known, NOW).unwrap());
        assert_eq!(dump(&conn), whole);
        let new = Title {
            id: "movie_2",
            ..known
        };
        assert!(store_open(&mut conn, &rules, &none, &new, NOW).unwrap());
        // One of My Library with an id of its folder is as it was, matched or not.
        conn.execute_batch(
            "INSERT INTO local_items (id, tmdbIdHint, createdAt, updatedAt) VALUES (3, 77, '', '');
             INSERT INTO content_meta (id, type, name, portalCategoryId, createdAt, updatedAt) VALUES ('movie_L3', 'movie', 'Old', 'local', '', '')",
        )
        .unwrap();
        let whole = dump(&conn);
        let pinned = Title {
            id: "movie_L3",
            category: LOCAL,
            ..new
        };
        assert!(!store_open(&mut conn, &rules, &none, &pinned, NOW).unwrap());
        assert_eq!(dump(&conn), whole);
        let row = &dump(&conn)["content_meta"][1];
        assert_eq!(row["id"], "movie_2");
        assert_eq!(row["groupKey"], "movie:glass orchard:2019");
        assert_eq!(row["createdAt"], json!(sequelize_date(NOW)));
        assert!(!row.contains_key("enrichedAt") && !row.contains_key("tmdbId"));
    }

    #[test]
    fn a_merge_never_leads_back() {
        let of = |pairs: &[(&str, &str)]| {
            let one = |(from, to): &(&str, &str)| TitleMerge {
                from: from.to_string(),
                to: to.to_string(),
                ..TitleMerge::default()
            };
            Merges::of(pairs.iter().map(one).collect())
        };
        let chain = of(&[("movie:a", "movie:b"), ("movie:b", "movie:c")]);
        assert_eq!(chain.target("movie:a"), "movie:c");
        assert_eq!(chain.target("movie:x"), "movie:x");
        assert!(chain.problem("movie:x", "movie:a").is_none());
        assert!(matches!(
            chain.problem("movie:c", "movie:a"),
            Some(Refused::AlreadyOne)
        ));
        assert!(matches!(
            chain.problem("movie:a", "series:a"),
            Some(Refused::OtherType)
        ));
        assert!(matches!(
            chain.problem("", "movie:a"),
            Some(Refused::NoGroup)
        ));
        // Only a list that already goes round gets here.
        let round = of(&[
            ("movie:a", "movie:b"),
            ("movie:b", "movie:c"),
            ("movie:c", "movie:b"),
        ]);
        assert!(matches!(
            round.problem("movie:c", "movie:b"),
            Some(Refused::Loop)
        ));
    }

    #[test]
    fn a_profile_hides_only_its_own_titles() {
        const SPAN: i64 = 1 << 48;
        for (id, slot, is_other) in [
            ("5", 0, false),
            ("5", 1, true),
            ("0", 1, false),
            ("", 1, false),
            ("L4", 1, false),
            ("12:3", 1, false),
            ("9999999999999999", 1, true),
            ("9999999999999999", 0, false),
            ("99999999999999999", 1, false),
        ] {
            assert_eq!(of_other_profile(id, slot), is_other, "{id} in {slot}");
        }
        let second = (SPAN + 5).to_string();
        assert!(of_other_profile(&second, 0) && !of_other_profile(&second, 1));
    }
}
