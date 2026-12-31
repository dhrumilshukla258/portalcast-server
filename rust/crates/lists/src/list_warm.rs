//! The provider's film and series lists, filled and kept up (src/services/xtreamCache.ts): the daily warm-up,
//! a category somebody opens before that, and a series' seasons and episodes. What was taken out at the
//! provider is list_catchup.rs's.
//!
//! **Nothing here takes a title out of a list.** The pages are read, then the list is read again, made anew and
//! packed, all without holding the database; it is written only while it is still what was read (`change`).
//! What an open or a second reader changed meanwhile stays changed. A question without an answer
//! (list_source.rs) ends its category, with nothing written.
//!
//! What a category keeps while it is read: the new titles and the ids of the known ones, not the lists.
//!
//! Differences from Node, on purpose:
//! - **A page that brings no id not seen in this reading is the end.** Node asks a portal that ignores `page`
//!   for ever.
//! - The categories of another profile are not asked for: this portal knows nothing of them.
//! - A title that comes twice in one reading is stored once. Node stores it twice, and the length of the list
//!   then agrees with the provider's total although another title was missed.
//! - A list that was there and is gone when it is to be written is not brought back. Nothing is written when
//!   the category was taken off or stored anew meanwhile (the profile was edited): the pages may be the old
//!   portal's.
//! - Where the portal keeps its series apart, a category of films and one of series can have the same number,
//!   and so can a film and a series: neither says anything about the other.
//! - "This category holds no series" is only stored by a scan that read something, or where no films are
//!   stored either. After an empty answer Node stores it, and the clean-up then takes the category off.
//! - A series the provider answers with nothing at all is not stored as one without episodes, and a season
//!   that comes with fewer of the same episodes, or none, keeps those stored.
//! - An id is compared as it is stored (`parseInt`), so "0012" is known the next day too.
//! - `added` as a text that is neither a time in seconds nor a date as SQL writes it is no date (Node: V8's
//!   guess).

#![allow(dead_code)] // wired by the lead

use crate::catalog_build_json::{self, each_item, push_number};
use crate::heavy_turn::{self, Patience};
use crate::js_json::JsObject;
use crate::list_source::{ListSource, NO_SLOT, Pace, Reply};
use crate::list_store::{
    CategoryLocks, Genre, TTL_MS, genres, is_packed, native_series_source, pack, read, read_at,
    remember_episodes, upsert_genre,
};
use crate::local_time::Zone;
use crate::provider_ids::of_other_profile;
use crate::provider_json::{entries, is_list, is_truthy, member, place_of, quoted};
use crate::provider_pace::locked;
use crate::provider_values::{
    Js, Object, as_number, is_true, maybe, or, pairs, parse_int, template,
};
use crate::provider_wire::Trouble;
use crate::time::sequelize_date;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// Before each series and each season (xtreamCache.ts), beside the background's own pace.
const SERIES_GAP_MS: u64 = 500;
const SEASON_GAP_MS: u64 = 300;
/// Past this a JavaScript number is not exact.
const EXACT: f64 = (1u64 << 53) as f64;

/// What the work on the lists needs. `source`: `ProviderLists::in_background`, but for `category`, which
/// somebody waits for.
pub struct Ctx<'a, S, P> {
    pub source: &'a S,
    pub pace: &'a P,
    pub db: &'a Path,
    pub locks: &'a CategoryLocks,
    pub turns: &'a Turns,
    /// The setting seriesFlag: the field that is 1 for a series in a list of films.
    pub series_flag: &'a str,
    /// `http://host:port` of the active profile, before a picture's path.
    pub icon_base: &'a str,
    /// Node's local time, for dates without a zone. None: it is not known, and UTC.
    pub zone: Option<&'a Zone>,
}

/// Why there is no result. Nothing was written.
#[derive(Clone, Debug, PartialEq)]
pub enum Missed {
    Down,
    Failed(Option<u16>),
    Paused,
    /// The profile was switched meanwhile.
    Switched,
    /// The category was taken off or stored anew meanwhile.
    Edited,
    /// What came or what is stored is not what it should be, or the database failed. Never holds the
    /// provider's data.
    Broken(String),
}

impl From<rusqlite::Error> for Missed {
    fn from(error: rusqlite::Error) -> Missed {
        Missed::Broken(error.to_string())
    }
}

/// Where JavaScript would throw (provider_values.rs).
impl From<Trouble> for Missed {
    fn from(_: Trouble) -> Missed {
        broken("a value of another kind than expected")
    }
}

pub fn broken(why: &str) -> Missed {
    Missed::Broken(why.to_string())
}

/// What a run did.
#[derive(Debug, Default, PartialEq)]
pub struct Ran {
    /// false: another one is under way, or no provider is there to ask. `refresh`: also when it got no answer.
    pub ran: bool,
    /// The keys of the lists whose text is another now.
    pub changed: Vec<String>,
    /// A category was written, so what others hold of them is old.
    pub genres: bool,
}

impl Ran {
    pub fn began() -> Ran {
        Ran {
            ran: true,
            ..Ran::default()
        }
    }

    pub fn note(&mut self, done: Ran) {
        self.changed.extend(done.changed);
        self.genres |= done.genres;
    }
}

// ---- one at a time ----

type Filled = Result<Arc<str>, Missed>;

/// A category being read from start to end; whoever wants it meanwhile waits for the same answer.
#[derive(Default)]
struct Flight(tokio::sync::Mutex<Option<Filled>>);

/// What is under way. One for the server.
#[derive(Default)]
pub struct Turns {
    running: Mutex<HashSet<String>>,
    flights: Mutex<HashMap<String, Arc<Flight>>>,
    /// Told of every category that was written, at once.
    listener: OnceLock<Listener>,
}

type Listener = Box<dyn Fn(&Ran) + Send + Sync>;

pub struct Turn<'a> {
    turns: &'a Turns,
    name: String,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        locked(&self.turns.running).remove(&self.name);
    }
}

impl Turns {
    /// `told` hears of each category as soon as it is written, whoever had it written. It must not wait.
    pub fn listen(&self, told: impl Fn(&Ran) + Send + Sync + 'static) {
        let _ = self.listener.set(Box::new(told));
    }

    /// None: it is under way already.
    pub fn take(&self, name: &str) -> Option<Turn<'_>> {
        let is_free = locked(&self.running).insert(name.to_string());
        if !is_free {
            crate::log(json!({ "event": "lists_running_already", "what": name }));
        }
        is_free.then(|| Turn {
            turns: self,
            name: name.to_string(),
        })
    }

    fn flight(&self, key: &str) -> Arc<Flight> {
        let mut flights = locked(&self.flights);
        // Those whose readers all went away.
        flights.retain(|_, flight| Arc::strong_count(flight) > 1);
        flights.entry(key.to_string()).or_default().clone()
    }

    fn landed(&self, key: &str) {
        locked(&self.flights).remove(key);
    }
}

// ---- the database ----

/// `work` on a thread where waiting for the disk is allowed.
pub async fn on_db<T, F>(path: &Path, work: F) -> Result<T, Missed>
where
    T: Send + 'static,
    F: FnOnce(&mut Connection) -> Result<T, Missed> + Send + 'static,
{
    let path = path.to_path_buf();
    let done = tokio::task::spawn_blocking(move || work(&mut crate::db::open(&path)?));
    let given_up = |_| Err(broken("the work on the database was given up"));
    done.await.unwrap_or_else(given_up)
}

/// What is to be stored of a category.
#[derive(Default)]
pub struct Plan {
    pub lists: Vec<Ready>,
    /// `upsertGenre`: the category is shown among those of the kind.
    pub shown: Vec<(Kind, Genre)>,
}

/// So often a plan is made again because somebody else wrote the same list meanwhile.
const TRIES: usize = 5;

/// Changes what is stored of a category, under its lock, and only while the profile is the one that was asked
/// and the rows of `of` are as they were. `plan` reads, unpacks and packs, seconds for a large list, while the
/// database is free for others; what it gives is then written in one short transaction, or made again when
/// the list is not what it read.
pub async fn change<S, P, F>(
    x: &Ctx<'_, S, P>,
    slot: u64,
    category: &str,
    of: Vec<Genre>,
    plan: F,
) -> Result<Ran, Missed>
where
    S: ListSource,
    P: Pace,
    F: Fn(&Connection) -> Result<Plan, Missed> + Send + 'static,
{
    let _mine = x.locks.hold(category).await;
    if x.source.slot() != slot {
        return Err(Missed::Switched);
    }
    let now = x.pace.now_ms();
    let done = on_db(x.db, move |c| {
        for _ in 0..TRIES {
            // One moment of the database for all that is read.
            let look = c.transaction()?;
            let plan = plan(&look)?;
            drop(look);
            let change = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !is_as_it_was(&change, &of)? {
                return Err(Missed::Edited);
            }
            if let Some(ran) = store(&change, &plan, now)? {
                change.commit()?;
                return Ok(ran);
            }
        }
        Err(broken("a list that others kept writing"))
    });
    let ran = done.await?;
    if let Some(told) = x.turns.listener.get()
        && (ran.genres || !ran.changed.is_empty())
    {
        told(&ran);
    }
    Ok(ran)
}

/// None: a list is not what the plan was made from.
fn store(c: &Connection, plan: &Plan, now: u64) -> Result<Option<Ran>, Missed> {
    let mut ran = Ran::began();
    for list in &plan.lists {
        if !list.store(c, now)? {
            return Ok(None);
        }
        if list.new.is_some() {
            ran.changed.push(list.key.clone());
        }
    }
    for (kind, genre) in &plan.shown {
        upsert_genre(c, kind.genre(), genre, now)?;
        ran.genres = true;
    }
    Ok(Some(ran))
}

/// The rows of a category, among the films and among the series.
fn rows_of(c: &Connection, category: &str) -> Result<Vec<Genre>, Missed> {
    let mut rows = genres(c, Kind::Films.genre(), None)?;
    rows.extend(genres(c, Kind::Shows.genre(), None)?);
    rows.retain(|genre| genre.id == category);
    Ok(rows)
}

/// Whether each of these categories is still there and not stored anew since.
pub fn is_as_it_was(c: &Connection, of: &[Genre]) -> Result<bool, Missed> {
    for genre in of {
        let all = genres(c, &genre.kind, genre.profile_id)?;
        let same = |one: &Genre| one.id == genre.id && one.created_at == genre.created_at;
        if !all.iter().any(same) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Films,
    Shows,
}

impl Kind {
    pub fn key(self, category: &str) -> String {
        match self {
            Kind::Films => format!("vod_streams_{category}"),
            Kind::Shows => format!("series_list_{category}"),
        }
    }

    /// The field of an entry with its id.
    fn id(self) -> &'static str {
        match self {
            Kind::Films => "stream_id",
            Kind::Shows => "series_id",
        }
    }

    /// The `type` of a category.
    pub fn genre(self) -> &'static str {
        match self {
            Kind::Films => "movie",
            Kind::Shows => "series",
        }
    }
}

/// `parseInt(id)`. None: no number, or one past what JavaScript holds exactly.
pub type Id = Option<i64>;

fn id_of(value: Js<'_>) -> Id {
    let digits = value?.trim_matches('"');
    if !digits.is_empty() && digits.len() < 16 && digits.bytes().all(|b| b.is_ascii_digit()) {
        return digits.parse().ok();
    }
    let n = parse_int(value, false);
    (n.abs() < EXACT).then_some(n as i64)
}

/// A list as it is stored.
pub struct Stored {
    text: String,
    items: Vec<Range<usize>>,
    is_stale: bool,
}

impl Stored {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn items(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|at| &self.text[at.clone()])
    }

    pub fn ids(&self, kind: Kind) -> impl Iterator<Item = Id> {
        self.items().map(move |item| id_of(member(item, kind.id())))
    }
}

/// The list under `key`. None: there is none, or its text cannot be read (`undefined` in Node). An error for
/// something else in its place: whatever it holds is not to be written over.
pub fn stored(c: &Connection, key: &str) -> Result<Option<Stored>, Missed> {
    stored_at(c, key, 0)
}

/// `now`: for `is_stale`.
fn stored_at(c: &Connection, key: &str, now: u64) -> Result<Option<Stored>, Missed> {
    let Some(held) = read_at(c, key, now)? else {
        return Ok(None);
    };
    let (text, is_stale) = (held.json, held.stale);
    let mut has_others = false;
    let is_whole = each_item(
        catalog_build_json::Stored::Text(text.as_bytes()),
        &mut |item| {
            has_others |= !item.object;
            Ok(())
        },
    );
    match is_whole {
        Err(_) => return Err(broken("a stored list only Node reads")),
        // Cut off, or `null`.
        Ok(false) if is_list(&text) || matches!(text.as_str(), "" | "null") => return Ok(None),
        Ok(false) => return Err(broken("a stored list is none")),
        Ok(true) if has_others => {
            return Err(broken("a stored list holds something that is no title"));
        }
        Ok(true) => {}
    }
    let items = entries(&text, 0).map(Iterator::collect).unwrap_or_default();
    Ok(Some(Stored {
        text,
        items,
        is_stale,
    }))
}

/// New titles of one kind, in the order they came, as the list they would be: a category that is read for the
/// first time is held once.
#[derive(Default)]
pub struct Batch {
    list: Rows,
    ids: Vec<Id>,
    /// Where each one's row is.
    places: Vec<Range<usize>>,
}

impl Batch {
    fn push(&mut self, id: Id, row: &str) {
        self.places.push(self.list.push(row));
        self.ids.push(id);
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    fn iter(&self) -> impl Iterator<Item = (Id, &str)> {
        let rows = self.places.iter().map(|at| &self.list.text[at.clone()]);
        self.ids.iter().copied().zip(rows)
    }
}

/// What a list becomes.
pub struct Change<'a> {
    pub kind: Kind,
    pub category: &'a str,
    /// The list was there when the reading began.
    pub was_there: bool,
    /// Go to the front.
    pub added: &'a Batch,
    pub gone: &'a HashSet<i64>,
    /// `num` is written again even when nothing is added or gone.
    pub renumber: bool,
}

/// A list ready to be written.
pub struct Ready {
    key: String,
    /// The stored value it was made from.
    old: Option<Sql>,
    /// None: the same, which lives another day.
    new: Option<Sql>,
}

/// The list as it is now, changed. With nothing to change its time to live begins again, and a list that is
/// not there becomes an empty one. None: the list was forgotten meanwhile, and stays so. `c`: one moment of the
/// database.
pub fn ready(c: &Connection, change: &Change<'_>) -> Result<Option<Ready>, Missed> {
    let key = change.kind.key(change.category);
    let old = raw(c, &key)?;
    let list = stored(c, &key)?;
    if change.was_there && list.is_none() {
        return Ok(None);
    }
    let text = match &list {
        None => Cow::Borrowed(change.added.list.text.as_str()),
        Some(list) => changed(list, change),
    };
    let before = list.as_ref().map(|list| list.text.as_str());
    let new = new_value(old.as_ref(), before, &text);
    Ok(Some(Ready { key, old, new }))
}

/// The value as it is stored.
fn raw(c: &Connection, key: &str) -> rusqlite::Result<Option<Sql>> {
    let sql = "SELECT value FROM xtream_cache WHERE key = ?1";
    c.query_row(sql, [key], |row| row.get(0)).optional()
}

/// `text` as it is to be stored in place of `old`, which reads `before`. None: it is there already, in the form
/// it would be written in.
fn new_value(old: Option<&Sql>, before: Option<&str>, text: &str) -> Option<Sql> {
    let is_packed = is_packed(text);
    let is_same_form = match old {
        Some(Sql::Blob(_)) => is_packed,
        Some(Sql::Text(_)) => !is_packed,
        _ => false,
    };
    if is_same_form && before == Some(text) {
        return None;
    }
    Some(if is_packed {
        Sql::Blob(pack(text))
    } else {
        Sql::Text(text.to_string())
    })
}

fn changed<'a>(list: &'a Stored, change: &Change<'_>) -> Cow<'a, str> {
    let mut known: HashSet<Id> = list.ids(change.kind).collect();
    let added = change.added.iter().filter(|(id, _)| !known.contains(id));
    let added: Vec<&str> = added.map(|(_, row)| row).collect();
    if added.is_empty() && change.gone.is_empty() && !change.renumber {
        return Cow::Borrowed(&list.text);
    }
    let mut rows = Rows::default();
    for row in added {
        rows.push(row);
    }
    for (item, id) in list.items().zip(list.ids(change.kind)) {
        // One that Node stored twice is written once.
        let stays = id.is_none_or(|id| !change.gone.contains(&id) && known.remove(&Some(id)));
        if stays {
            rows.push(item);
        }
    }
    Cow::Owned(rows.text)
}

impl Ready {
    /// false: what is stored is not what this was made from.
    fn store(&self, c: &Connection, now: u64) -> rusqlite::Result<bool> {
        let expires = sequelize_date(now + TTL_MS);
        let count = match (&self.old, &self.new) {
            (old, None) => c.execute(
                "UPDATE xtream_cache SET expiresAt = ?2 WHERE key = ?1 AND value IS ?3",
                params![self.key, expires, old],
            )?,
            (None, Some(new)) => c.execute(
                "INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(key) DO NOTHING",
                params![self.key, new, expires],
            )?,
            (Some(old), Some(new)) => c.execute(
                "UPDATE xtream_cache SET value = ?2, expiresAt = ?3 WHERE key = ?1 AND value IS ?4",
                params![self.key, new, expires, old],
            )?,
        };
        Ok(count == 1)
    }
}

/// A list being written, its entries numbered from 1. `text` is whole after each one.
struct Rows {
    text: String,
    count: usize,
}

impl Default for Rows {
    fn default() -> Rows {
        Rows {
            text: "[]".into(),
            count: 0,
        }
    }
}

impl Rows {
    /// `{ ...row, num }`: it keeps its place, and is the last where there was none. Gives where the row is.
    fn push(&mut self, row: &str) -> Range<usize> {
        self.text.pop();
        if self.count > 0 {
            self.text.push(',');
        }
        self.count += 1;
        let start = self.text.len();
        let num = self.count.to_string();
        if let Some(at) = place_of(row, 0, "num") {
            self.text.push_str(&row[..at.start]);
            self.text.push_str(&num);
            self.text.push_str(&row[at.end..]);
        } else {
            self.text.push_str(&row[..row.len() - 1]);
            if row != "{}" {
                self.text.push(',');
            }
            self.text.push_str("\"num\":");
            self.text.push_str(&num);
            self.text.push('}');
        }
        let end = self.text.len();
        self.text.push(']');
        start..end
    }
}

/// The ids the two lists of a category hold. None: that list is not there.
pub struct Known {
    pub films: Option<Vec<Id>>,
    pub shows: Option<Vec<Id>>,
}

impl Known {
    pub fn read(c: &Connection, category: &str) -> Result<Known, Missed> {
        let ids = |kind: Kind| -> Result<Option<Vec<Id>>, Missed> {
            let list = stored(c, &kind.key(category))?;
            Ok(list.map(|list| list.ids(kind).collect()))
        };
        Ok(Known {
            films: ids(Kind::Films)?,
            shows: ids(Kind::Shows)?,
        })
    }

    /// `is_native`: the portal keeps its series apart, and a number is a film and a series. Else a title that
    /// is in either list is known, whatever it is marked as now.
    fn titles(&self, is_native: bool) -> HashSet<Key> {
        let ids = |list: &Option<Vec<Id>>| list.iter().flatten().copied().collect::<Vec<Id>>();
        let (films, shows) = (ids(&self.films), ids(&self.shows));
        let mut all = HashSet::new();
        for (is_show, of_kind, of_other) in [(false, &films, &shows), (true, &shows, &films)] {
            all.extend(of_kind.iter().map(|id| (is_show, *id)));
            if !is_native {
                all.extend(of_other.iter().map(|id| (is_show, *id)));
            }
        }
        all
    }
}

fn has_any(list: Option<&Vec<Id>>) -> bool {
    list.is_some_and(|list| !list.is_empty())
}

pub async fn known_of<S, P>(x: &Ctx<'_, S, P>, category: &str) -> Result<Known, Missed> {
    let category = category.to_string();
    on_db(x.db, move |c| Known::read(c, &category)).await
}

/// Before the first question: a run can take hours, and its categories were listed when it began.
pub async fn still_there<S, P>(x: &Ctx<'_, S, P>, genre: &Genre) -> Result<(), Missed> {
    let of = [genre.clone()];
    let is_there = on_db(x.db, move |c| is_as_it_was(c, &of)).await?;
    is_there.then_some(()).ok_or(Missed::Edited)
}

/// The categories to go through, those of other profiles left out.
pub fn own_genres(all: Vec<Genre>, slot: u64) -> impl Iterator<Item = Genre> {
    let slot = i64::try_from(slot).unwrap_or(i64::MAX);
    all.into_iter().filter(move |genre| {
        !genre.id.is_empty() && genre.id != "*" && !of_other_profile(&genre.id, slot)
    })
}

pub fn log_missed(what: &str, category: Option<&str>, missed: &Missed) {
    let why = format!("{missed:?}");
    crate::log(json!({
        "event": "lists_not_read", "what": what, "category": category, "why": why,
    }));
}

// ---- the provider's answers ----

/// One question; an answer for another profile than the one of `slot` is none.
async fn ask<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    slot: u64,
    op: &'static str,
    args: Value,
) -> Result<Page, Missed> {
    if x.source.slot() != slot {
        return Err(Missed::Switched);
    }
    let given = match x.source.ask(op, args).await {
        Reply::Ok(given) => given,
        Reply::Down => return Err(Missed::Down),
        Reply::Failed(status) => return Err(Missed::Failed(status)),
        Reply::Paused => return Err(Missed::Paused),
    };
    let is_ours = given.slot.is_none_or(|of| u64::try_from(of) == Ok(slot));
    if !is_ours || x.source.slot() != slot {
        return Err(Missed::Switched);
    }
    Page::read(given.json)
}

/// `{js: {data: [...], total_items}}`.
pub struct Page {
    json: String,
    items: Vec<Range<usize>>,
    /// `Number(total_items ?? 0)`.
    pub total: f64,
    /// There is a list, if an empty one.
    is_answer: bool,
}

impl Page {
    fn read(json: String) -> Result<Page, Missed> {
        let js = place_of(&json, 0, "js");
        let of = |name: &str| place_of(&json, js.as_ref()?.start, name);
        let data = of("data");
        let written = data.as_ref().map(|at| &json[at.clone()]);
        if written.is_some_and(|data| is_truthy(data) && !is_list(data)) {
            return Err(broken("something else in the place of a list"));
        }
        let items = data.and_then(|at| entries(&json, at.start));
        let is_answer = items.is_some();
        let items: Vec<Range<usize>> = items.map(Iterator::collect).unwrap_or_default();
        if items.iter().any(|at| &json[at.clone()] == "null") {
            return Err(broken("a list with nothing in the place of a title"));
        }
        let total = of("total_items").map_or(0.0, |at| as_number(Some(&json[at])));
        Ok(Page {
            items,
            total,
            is_answer,
            json,
        })
    }

    fn items(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|at| &self.json[at.clone()])
    }
}

/// Whether it is a series, and its id.
pub type Key = (bool, Id);

/// A page of a category.
pub struct Titles {
    pub page: Page,
    /// Each title's key. None: it came before in this reading.
    keys: Vec<Option<Key>>,
}

impl Titles {
    /// Those that are new to this reading.
    pub fn iter(&self) -> impl Iterator<Item = (Key, &str)> {
        let all = self.keys.iter().zip(self.page.items());
        all.filter_map(|(key, item)| Some(((*key)?, item)))
    }
}

/// A category read page by page, one question at a time.
pub struct Walk<'a, S, P> {
    x: &'a Ctx<'a, S, P>,
    slot: u64,
    is_native: bool,
    category: &'a str,
    page: u64,
    /// The different titles so far. The number of entries proves nothing: pages overlap when a title is
    /// added while they are read, and then one was missed though as many came as there are.
    pub seen: HashSet<Key>,
    /// The first page was a list.
    pub is_answered: bool,
}

impl<'a, S: ListSource, P: Pace> Walk<'a, S, P> {
    /// `is_native`: a category of the portal's own series; else series are among the films.
    pub fn new(x: &'a Ctx<'a, S, P>, slot: u64, is_native: bool, category: &'a str) -> Self {
        Walk {
            x,
            slot,
            is_native,
            category,
            page: 0,
            seen: HashSet::new(),
            is_answered: false,
        }
    }

    /// None: the end, which is an empty page or one without a title that is new to this reading.
    pub async fn next(&mut self) -> Result<Option<Titles>, Missed> {
        self.page += 1;
        let op = if self.is_native { "series" } else { "movies" };
        let args = json!({ "category": self.category, "page": self.page });
        let page = ask(self.x, self.slot, op, args).await?;
        if self.page == 1 {
            self.is_answered = page.is_answer;
        }
        let key_of = |item: &str| {
            let is_show = self.is_native || as_number(member(item, self.x.series_flag)) == 1.0;
            (is_show, id_of(member(item, "id")))
        };
        let keys: Vec<Key> = page.items().map(key_of).collect();
        let new_ones = keys
            .into_iter()
            .map(|key| self.seen.insert(key).then_some(key));
        let keys: Vec<Option<Key>> = new_ones.collect();
        if keys.iter().any(Option::is_some) {
            return Ok(Some(Titles { page, keys }));
        }
        if !keys.is_empty() {
            crate::log(json!({
                "event": "lists_page_repeated", "category": self.category, "page": self.page,
            }));
        }
        Ok(None)
    }

    /// The title as it is stored, with its kind's.
    pub fn keep(&self, found: &mut Found, (is_show, id): Key, item: &str) -> Result<(), Missed> {
        if is_show {
            let row = show_row(item, self.category, self.x)?;
            found.shows.push(id, &row);
        } else {
            let row = film_row(item, self.category, self.x)?;
            found.films.push(id, &row);
        }
        Ok(())
    }
}

/// New titles by their kind.
#[derive(Default)]
pub struct Found {
    pub films: Batch,
    pub shows: Batch,
}

impl Found {
    fn is_empty(&self) -> bool {
        self.films.is_empty() && self.shows.is_empty()
    }
}

/// fetchUntilKnown: the titles before the first page with a known one, and the new ones on it.
async fn until_known<S: ListSource, P: Pace>(
    walk: &mut Walk<'_, S, P>,
    known: &HashSet<Key>,
    films_apart: bool,
) -> Result<Found, Missed> {
    let mut found = Found::default();
    while let Some(page) = walk.next().await? {
        // Films where series are apart (xtreamCache.ts filmsOnly): a flagged item among them is left alone,
        // and a page of only such ends the reading.
        if films_apart && page.iter().all(|(key, _)| key.0) {
            break;
        }
        let mut is_met = false;
        for (key, item) in page.iter() {
            if films_apart && key.0 {
                continue;
            }
            if known.contains(&key) {
                is_met |= key.1.is_some();
            } else {
                walk.keep(&mut found, key, item)?;
            }
        }
        if is_met {
            break;
        }
    }
    Ok(found)
}

/// fetchAllPages.
async fn all_pages<S: ListSource, P: Pace>(walk: &mut Walk<'_, S, P>) -> Result<Found, Missed> {
    until_known(walk, &HashSet::new(), false).await
}

// ---- a title as it is stored ----

/// `value || ""`.
fn or_none(value: Js<'_>) -> Js<'_> {
    or(value, Some("\"\""))
}

/// buildIconUrl: the picture's address at the provider. Which one the apps get is decided when it is sent.
fn icon(uri: Js<'_>, base: &str) -> Result<String, Missed> {
    let Some(uri) = uri.filter(|uri| is_truthy(uri)) else {
        return Ok("\"\"".into());
    };
    let Some(path) = uri.strip_prefix('"') else {
        return Err(broken("a picture that is no text"));
    };
    if path.starts_with("http") {
        return Ok(uri.to_string());
    }
    let base = quoted(base);
    Ok(format!("{}{path}", &base[..base.len() - 1]))
}

/// `String(n)`.
fn number_text(n: f64) -> String {
    let mut text = Vec::new();
    push_number(n, &mut text);
    String::from_utf8_lossy(&text).into_owned()
}

/// unixTime: the Xtream client has the time a title was added in `time`; a portal has its length there.
fn unix_time(time: Js<'_>) -> Option<String> {
    let n = as_number(time);
    (n.is_finite() && n > 1e9).then(|| quoted(&number_text(n.floor())))
}

/// toUnixAdded: seconds since 1970 as text, "" when it is no time.
fn unix_added(added: Js<'_>, zone: Option<&Zone>) -> String {
    let Some(added) = added.filter(|added| is_truthy(added)) else {
        return String::new();
    };
    let n = as_number(Some(added));
    if n > 1e9 {
        return number_text(n);
    }
    let ms = if !added.starts_with('"') {
        n
    } else if n.is_nan() {
        template(Some(added)).map_or(f64::NAN, |text| date_ms(&text, zone))
    } else {
        f64::NAN
    };
    if ms.is_finite() {
        number_text((ms / 1000.0).floor())
    } else {
        String::new()
    }
}

/// `new Date("2026-12-22 10:00:00")`: local time. With a zone, or without a time, as it says.
fn date_ms(text: &str, zone: Option<&Zone>) -> f64 {
    let is_local = matches!(text.len(), 16 | 19);
    let spaced = if is_local {
        text.replacen('T', " ", 1)
    } else {
        text.to_string()
    };
    match (catalog_build_json::date_ms(&spaced), zone) {
        // Read as UTC: the same day and hour in the zone.
        (Ok(ms), Some(zone)) if is_local && ms.is_finite() => {
            zone.to_utc(Zone::utc().fields(ms as i64)) as f64
        }
        (Ok(ms), _) => ms,
        (Err(_), _) => f64::NAN,
    }
}

/// mapVodItem.
fn film_row<S, P>(m: &str, category: &str, x: &Ctx<'_, S, P>) -> Result<String, Missed> {
    let of = |name: &str| member(m, name);
    let icon = icon(of("screenshot_uri"), x.icon_base)?;
    let time = unix_time(of("time"));
    let added = unix_added(or(of("added"), time.as_deref()), x.zone);
    let row = Object::new()
        .put("num", Some("0"))
        .put("name", of("name"))
        .text("stream_type", "movie")
        .number("stream_id", parse_int(of("id"), false))
        .put("stream_icon", Some(&icon))
        .put("rating", or(of("rating_imdb"), Some("0")))
        .put("year", or_none(of("year")))
        .text("added", &added)
        .text("category_id", category)
        .text("container_extension", "m3u8")
        .text("custom_sid", "")
        .text("direct_source", "")
        .put("screenshot_uri", or_none(of("screenshot_uri")))
        .put("description", or_none(of("description")))
        .put("actors", or_none(of("actors")))
        .put("director", or_none(of("director")))
        .put("genres_str", or_none(of("genres_str")))
        .put("rating_imdb", of("rating_imdb"))
        .put("rating_mpaa", or_none(of("rating_mpaa")))
        .put("age", or_none(of("age")))
        .put("country", or_none(of("country")))
        .put("duration", of("duration"));
    Ok(row.end())
}

/// mapSeriesItem.
fn show_row<S, P>(s: &str, category: &str, x: &Ctx<'_, S, P>) -> Result<String, Missed> {
    let of = |name: &str| member(s, name);
    let cover = icon(of("screenshot_uri"), x.icon_base)?;
    let time = unix_time(of("time"));
    let row = Object::new()
        .put("num", Some("0"))
        .put("name", of("name"))
        .number("series_id", parse_int(of("id"), false))
        .put("cover", Some(&cover))
        .put("plot", or_none(of("description")))
        .put("cast", or_none(of("actors")))
        .put("director", or_none(of("director")))
        .put("genre", or_none(of("genres_str")))
        .put("releaseDate", or_none(of("year")))
        .put("last_modified", or_none(or(of("added"), time.as_deref())))
        .put("rating", or(of("rating_imdb"), Some("0")))
        .text("category_id", category)
        .text("youtube_trailer", "")
        .text("episode_run_time", "")
        .put("backdrop_path", Some("[]"))
        .put("screenshot_uri", or_none(of("screenshot_uri")))
        .put("description", or_none(of("description")))
        .put("actors", or_none(of("actors")))
        .put("genres_str", or_none(of("genres_str")))
        .put("rating_imdb", of("rating_imdb"))
        .put("rating_mpaa", or_none(of("rating_mpaa")))
        .put("age", or_none(of("age")))
        .put("country", or_none(of("country")));
    Ok(row.end())
}

// ---- the daily warm-up ----

/// warmVodCache: what is new in every category of films; where series are among the films, those too.
/// `warm_series` comes after it, not beside it: on such a portal both write the same two lists.
pub async fn warm_films<S: ListSource, P: Pace>(x: &Ctx<'_, S, P>) -> Ran {
    warm(x, Kind::Films).await
}

/// warmSeriesCache.
pub async fn warm_series<S: ListSource, P: Pace>(x: &Ctx<'_, S, P>) -> Ran {
    warm(x, Kind::Shows).await
}

async fn warm<S: ListSource, P: Pace>(x: &Ctx<'_, S, P>, kind: Kind) -> Ran {
    let what = kind.genre();
    let slot = x.source.slot();
    let Some(_turn) = x.turns.take(what).filter(|_| slot != NO_SLOT) else {
        return Ran::default();
    };
    let start = on_db(x.db, move |c| {
        Ok((native_source(c, slot)?, genres(c, what, None)?))
    });
    let (is_native, all) = match start.await {
        Ok(start) => start,
        Err(missed) => {
            log_missed(what, None, &missed);
            return Ran::default();
        }
    };
    let mut ran = Ran::began();
    let patience = Patience::default();
    for genre in own_genres(all, slot) {
        let done = match kind {
            Kind::Films => new_films(x, slot, is_native, &genre, &patience).await,
            Kind::Shows => new_shows(x, slot, is_native, &genre, &patience).await,
        };
        match done {
            Ok(done) => ran.note(done),
            Err(missed) => {
                log_missed(what, Some(&genre.id), &missed);
                if missed == Missed::Switched {
                    break;
                }
            }
        }
    }
    crate::log(json!({
        "event": "lists_warmed", "what": what, "changed": ran.changed.len(),
    }));
    ran
}

/// isNativeSeriesSource.
pub fn native_source(c: &Connection, slot: u64) -> Result<bool, Missed> {
    let is_native = native_series_source(c, slot)?;
    is_native.ok_or_else(|| broken("how the portal keeps its series"))
}

/// The lists that have new titles.
fn with_found(
    c: &Connection,
    known: &Known,
    found: &Found,
    category: &str,
) -> Result<Plan, Missed> {
    let mut plan = Plan::default();
    for (kind, was_there, added) in [
        (Kind::Films, known.films.is_some(), &found.films),
        (Kind::Shows, known.shows.is_some(), &found.shows),
    ] {
        if !added.is_empty() {
            let change = Change {
                kind,
                category,
                was_there,
                added,
                gone: &HashSet::new(),
                renumber: false,
            };
            plan.lists.extend(ready(c, &change)?);
        }
    }
    Ok(plan)
}

/// A list that is as it was: it lives another day. `was_there` false: it becomes an empty one, unless
/// somebody filled it meanwhile.
fn untouched(
    c: &Connection,
    kind: Kind,
    category: &str,
    was_there: bool,
) -> Result<Option<Ready>, Missed> {
    let change = Change {
        kind,
        category,
        was_there,
        added: &Batch::default(),
        gone: &HashSet::new(),
        renumber: false,
    };
    ready(c, &change)
}

async fn new_films<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    slot: u64,
    is_native: bool,
    genre: &Genre,
    patience: &Patience,
) -> Result<Ran, Missed> {
    still_there(x, genre).await?;
    let known = known_of(x, &genre.id).await?;
    let mut walk = Walk::new(x, slot, false, &genre.id);
    let mut found = until_known(&mut walk, &known.titles(is_native), is_native).await?;
    let is_new = !found.is_empty();
    let has_films = has_any(known.films.as_ref());
    // The first time: series may be deeper in the category than the first known film. An answer that
    // shows none of the stored films says nothing about series either.
    let is_first = !is_new && !is_native && known.shows.is_none();
    let is_scan = is_first && (!has_films || !walk.seen.is_empty());
    if is_scan {
        let mut scan = Walk::new(x, slot, false, &genre.id);
        found.shows = all_pages(&mut scan).await?.shows;
        if scan.seen.is_empty() && (has_films || !scan.is_answered) {
            return Err(broken("no list where there was one"));
        }
    }
    let genre = genre.clone();
    let (id, of) = (genre.id.clone(), vec![genre.clone()]);
    // Before the category's lock: a viewer who opens the category waits for that one.
    let _turn = heavy_turn::take_with("lists", patience).await;
    change(x, slot, &id, of, move |c| {
        let mut plan = with_found(c, &known, &found, &genre.id)?;
        if is_scan && found.shows.is_empty() {
            // Not to be scanned again.
            plan.lists
                .extend(untouched(c, Kind::Shows, &genre.id, false)?);
        }
        let has_shows = !is_new && !is_native && has_any(known.shows.as_ref());
        if has_shows || !found.shows.is_empty() {
            plan.shown.push((Kind::Shows, genre.clone()));
        }
        if !is_new && has_films {
            plan.lists
                .extend(untouched(c, Kind::Films, &genre.id, true)?);
        }
        Ok(plan)
    })
    .await
}

async fn new_shows<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    slot: u64,
    is_native: bool,
    genre: &Genre,
    patience: &Patience,
) -> Result<Ran, Missed> {
    still_there(x, genre).await?;
    let known = known_of(x, &genre.id).await?;
    let mut walk = Walk::new(x, slot, is_native, &genre.id);
    let found = until_known(&mut walk, &known.titles(is_native), false).await?;
    let genre = genre.clone();
    let (id, of) = (genre.id.clone(), vec![genre.clone()]);
    // Before the category's lock: a viewer who opens the category waits for that one.
    let _turn = heavy_turn::take_with("lists", patience).await;
    change(x, slot, &id, of, move |c| {
        let mut plan = with_found(c, &known, &found, &genre.id)?;
        let has_films = if found.is_empty() {
            has_any(known.films.as_ref())
        } else {
            !found.films.is_empty()
        };
        if !is_native && has_films {
            plan.shown.push((Kind::Films, genre.clone()));
        }
        if found.is_empty() && has_any(known.shows.as_ref()) {
            plan.lists
                .extend(untouched(c, Kind::Shows, &genre.id, true)?);
        }
        Ok(plan)
    })
    .await
}

// ---- a title that is gone ----

/// Takes a title (`movie_12`, `series_12`) out of these categories' lists (metaEnrichment.ts removeTitle, whose
/// other tables are Node's). The rest of a list stays as it is, its numbers too. Gives the lists that
/// changed.
pub async fn take_out<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    title: &str,
    categories: &[String],
) -> Result<Vec<String>, Missed> {
    let (kind, id) = match title.split_once('_') {
        Some(("movie", id)) => (Kind::Films, id),
        Some(("series", id)) => (Kind::Shows, id),
        _ => return Err(broken("no title's id")),
    };
    let id: i64 = id.parse().map_err(|_| broken("no title's id"))?;
    let slot = x.source.slot();
    let mut changed = Vec::new();
    for category in categories {
        let key = kind.key(category);
        let done = change(x, slot, category, Vec::new(), move |c| {
            let old = raw(c, &key)?;
            let list = stored(c, &key)?;
            let list = list.filter(|list| list.ids(kind).any(|one| one == Some(id)));
            let Some(list) = list else {
                return Ok(Plan::default());
            };
            let kept = list.items().zip(list.ids(kind));
            let kept = kept.filter(|(_, one)| *one != Some(id));
            let kept: Vec<&str> = kept.map(|(item, _)| item).collect();
            let text = format!("[{}]", kept.join(","));
            let new = new_value(old.as_ref(), Some(&list.text), &text);
            let key = key.clone();
            Ok(Plan {
                lists: vec![Ready { key, old, new }],
                ..Plan::default()
            })
        });
        changed.extend(done.await?.changed);
    }
    Ok(changed)
}

// ---- a category somebody opens ----

/// A category's list, as JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub json: Arc<str>,
    /// Older than a day: the caller starts `refresh` in a task of its own, and does not wait for it.
    pub is_stale: bool,
}

/// getOrRefreshVodStreams, getOrRefreshSeriesList: the stored list, and only without one all of its pages
/// from the provider. Equal calls at the same moment are one reading. `source`: for a person.
///
/// To be run in a task that goes on when whoever asked has gone: a reading that is dropped halfway begins
/// again the next time.
pub async fn category<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    series: bool,
    id: &str,
) -> Result<Listed, Missed> {
    let kind = if series { Kind::Shows } else { Kind::Films };
    let key = kind.key(id);
    // Before the first look, so that nobody who came while it was read asks again when it failed.
    let flight = x.turns.flight(&key);
    if let Some(listed) = listed(x, kind, id).await? {
        return Ok(listed);
    }
    let mut done = flight.0.lock().await;
    let filled = match done.as_ref() {
        Some(filled) => filled.clone(),
        None => {
            // One that ended just before this one began.
            if let Some(listed) = listed(x, kind, id).await? {
                return Ok(listed);
            }
            let filled = fill(x, kind, id).await;
            *done = Some(filled.clone());
            x.turns.landed(&key);
            filled
        }
    };
    filled.map(|json| Listed {
        json,
        is_stale: false,
    })
}

async fn listed<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    kind: Kind,
    id: &str,
) -> Result<Option<Listed>, Missed> {
    let key = kind.key(id);
    let now = x.pace.now_ms();
    on_db(x.db, move |c| {
        let list = stored_at(c, &key, now)?;
        Ok(list.map(|list| Listed {
            json: list.text.into(),
            is_stale: list.is_stale,
        }))
    })
    .await
}

/// Whether `kind` has categories of its own at this portal.
async fn has_own<S, P>(x: &Ctx<'_, S, P>, slot: u64, kind: Kind) -> Result<bool, Missed> {
    if kind == Kind::Films {
        return Ok(false);
    }
    on_db(x.db, move |c| native_source(c, slot)).await
}

async fn fill<S: ListSource, P: Pace>(x: &Ctx<'_, S, P>, kind: Kind, id: &str) -> Filled {
    let slot = x.source.slot();
    let is_native = has_own(x, slot, kind).await?;
    let of = category_rows(x, id).await?;
    let mut walk = Walk::new(x, slot, is_native, id);
    let mut found = all_pages(&mut walk).await?;
    if walk.seen.is_empty() {
        // Said, not stored: the next one asks again.
        return Ok("[]".into());
    }
    let added = match kind {
        Kind::Films => std::mem::take(&mut found.films),
        Kind::Shows => std::mem::take(&mut found.shows),
    };
    drop(found);
    let category = id.to_string();
    change(x, slot, id, of, move |c| {
        let change = Change {
            kind,
            category: &category,
            was_there: false,
            added: &added,
            gone: &HashSet::new(),
            renumber: false,
        };
        let lists = ready(c, &change)?.into_iter().collect();
        Ok(Plan {
            lists,
            ..Plan::default()
        })
    })
    .await?;
    // As it is stored: what was collected is let go by now, and somebody may have added to it.
    let listed = listed(x, kind, id).await?;
    Ok(listed.map_or("[]".into(), |listed| listed.json))
}

async fn category_rows<S, P>(x: &Ctx<'_, S, P>, id: &str) -> Result<Vec<Genre>, Missed> {
    let id = id.to_string();
    on_db(x.db, move |c| rows_of(c, &id)).await
}

/// refreshVodStreamsInBackground, refreshSeriesListInBackground: what is new in one category whose list is
/// older than a day. `source`: in the background.
pub async fn refresh<S: ListSource, P: Pace>(x: &Ctx<'_, S, P>, series: bool, id: &str) -> Ran {
    let kind = if series { Kind::Shows } else { Kind::Films };
    let slot = x.source.slot();
    let turn = x.turns.take(&kind.key(id));
    let Some(_turn) = turn.filter(|_| slot != NO_SLOT) else {
        return Ran::default();
    };
    refreshed(x, slot, kind, id).await.unwrap_or_else(|missed| {
        log_missed("refresh", Some(id), &missed);
        Ran::default()
    })
}

async fn refreshed<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    slot: u64,
    kind: Kind,
    id: &str,
) -> Result<Ran, Missed> {
    let is_native = has_own(x, slot, kind).await?;
    let of = category_rows(x, id).await?;
    let known = known_of(x, id).await?;
    let mut walk = Walk::new(x, slot, is_native, id);
    // For films too: where series are apart, their numbers are no films'.
    let is_apart = on_db(x.db, move |c| {
        Ok(native_series_source(c, slot)?.unwrap_or(false))
    })
    .await?;
    let films_apart = is_apart && kind == Kind::Films;
    let mut found = until_known(&mut walk, &known.titles(is_apart), films_apart).await?;
    // The other kind is the warm-up's, which also shows the category among those.
    match kind {
        Kind::Films => found.shows = Batch::default(),
        Kind::Shows => found.films = Batch::default(),
    }
    let category = id.to_string();
    change(x, slot, id, of, move |c| {
        let mut plan = with_found(c, &known, &found, &category)?;
        if found.is_empty() {
            plan.lists.extend(untouched(c, kind, &category, true)?);
        }
        Ok(plan)
    })
    .await
}

// ---- a series' seasons and episodes ----

/// How long a provider that is away or wants a pause is left alone before the same series is asked for again; doubled
/// each time, up to `AWAY_LONGEST_MS`.
const AWAY_FIRST_MS: u64 = 60_000;
const AWAY_LONGEST_MS: u64 = 30 * 60_000;
/// So often in a row at most (about an hour), and so long in one run.
const AWAY_RESTS: u32 = 6;
const AWAY_ALTOGETHER_MS: u64 = 2 * 60 * 60_000;
/// How often one series is asked for: one that never answers must not keep the others from their turn.
const SERIES_TRIES: u32 = 3;
/// So many series in a row without an answer: the rest is for the next day.
const AWAY_SERIES: u32 = 20;

/// warmSeriesInfoCache: the seasons and episodes of every listed series that has none stored. Gives how many
/// were read. Unlike Node, which goes on to the next series at once and so passes over all of them while the provider
/// is away.
pub async fn warm_info<S: ListSource, P: Pace>(x: &Ctx<'_, S, P>) -> usize {
    let slot = x.source.slot();
    let turn = x.turns.take("series_info");
    let Some(_turn) = turn.filter(|_| slot != NO_SLOT) else {
        return 0;
    };
    let all = on_db(x.db, |c| Ok(genres(c, Kind::Shows.genre(), None)?)).await;
    let all = all.unwrap_or_else(|missed| {
        log_missed("series_info", None, &missed);
        Vec::new()
    });
    let mut done = HashSet::new();
    let mut count = 0;
    // In a row: pauses made, series passed over. And how long this run has paused.
    let (mut rests, mut passed, mut rested) = (0, 0, 0);
    for genre in own_genres(all, slot) {
        let ids = without_info(x, &genre.id).await.unwrap_or_else(|missed| {
            log_missed("series_info", Some(&genre.id), &missed);
            Vec::new()
        });
        for id in ids {
            if !done.insert(id) {
                continue;
            }
            // The ones before it can take hours: somebody may have opened this one.
            let mut tries = 0;
            while !has_info(x, id).await {
                x.pace.wait(SERIES_GAP_MS).await;
                // Its id is another series in another profile.
                if x.source.slot() != slot {
                    return count;
                }
                let Err(missed) = series_info(x, id).await else {
                    count += 1;
                    (rests, passed) = (0, 0);
                    break;
                };
                log_missed("series_info", Some(&genre.id), &missed);
                match missed {
                    Missed::Switched => return count,
                    Missed::Down | Missed::Paused | Missed::Failed(Some(429)) => {}
                    _ => {
                        (rests, passed) = (0, 0);
                        break;
                    }
                }
                tries += 1;
                let may_rest = rests < AWAY_RESTS && rested < AWAY_ALTOGETHER_MS;
                if tries == SERIES_TRIES || !may_rest {
                    passed += 1;
                    if passed == AWAY_SERIES {
                        return count;
                    }
                    break;
                }
                let pause = (AWAY_FIRST_MS << rests).min(AWAY_LONGEST_MS);
                rests += 1;
                rested += pause;
                x.pace.wait(pause).await;
            }
        }
    }
    count
}

/// The listed series without stored episodes, all looked up on one connection: there can be tens of thousands.
async fn without_info<S, P>(x: &Ctx<'_, S, P>, category: &str) -> Result<Vec<i64>, Missed> {
    let key = Kind::Shows.key(category);
    on_db(x.db, move |c| {
        let list = stored(c, &key)?;
        let ids = list.iter().flat_map(|list| list.ids(Kind::Shows));
        let ids: Vec<i64> = ids.flatten().filter(|id| *id != 0).collect();
        drop(list);
        let is_open = |id: &i64| !is_info_there(c, *id).unwrap_or(true);
        Ok(ids.into_iter().filter(is_open).collect())
    })
    .await
}

/// Whether its episodes are stored, or something that cannot be read is.
async fn has_info<S, P>(x: &Ctx<'_, S, P>, id: i64) -> bool {
    let info = on_db(x.db, move |c| Ok(is_info_there(c, id)?));
    info.await.unwrap_or(true)
}

fn is_info_there(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    let key = info_key(id);
    let Some(held) = read(c, &key)? else {
        let there = "SELECT 1 FROM xtream_cache WHERE key = ?1";
        return c.prepare_cached(there)?.exists([&key]);
    };
    let has_seasons = member(&held.json, "seasons").is_some_and(is_full);
    Ok(!is_json(&held.json) || (has_seasons && has_episodes(&held.json)))
}

fn info_key(id: i64) -> String {
    format!("series_info_{id}")
}

fn is_json(text: &str) -> bool {
    let list = format!("[{text}]");
    let list = catalog_build_json::Stored::Text(list.as_bytes());
    each_item(list, &mut |_| Ok(())) == Ok(true)
}

/// Whether there is an episode in a stored `series_info_<id>`.
pub fn has_episodes(info: &str) -> bool {
    let seasons = pairs(member(info, "episodes"));
    seasons.iter().any(|(_, list)| is_full(list))
}

fn is_full(list: &str) -> bool {
    is_list(list) && list != "[]"
}

/// fetchSeriesInfo: one series' seasons and episodes from the provider, stored as `series_info_<id>` and given
/// as JSON. The caller paces the calls. An answer without a single entry is given, but not stored.
pub async fn series_info<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    id: i64,
) -> Result<String, Missed> {
    let slot = x.source.slot();
    let mut episodes = Vec::new();
    let info = read_info(x, slot, id, &mut episodes).await;
    if x.source.slot() != slot {
        return Err(Missed::Switched);
    }
    let now = x.pace.now_ms();
    on_db(x.db, move |c| {
        // Those that came before a question failed too.
        if !episodes.is_empty() {
            remember_episodes(c, &episodes)?;
        }
        let info = info?;
        let key = info_key(id);
        for _ in 0..TRIES {
            let look = c.transaction()?;
            let (old, before) = (raw(&look, &key)?, read(&look, &key)?);
            drop(look);
            let before = before.map(|held| held.json);
            let full = before.as_deref();
            let full = full.filter(|old| is_json(old) && has_episodes(old));
            let json = info.to_json(full);
            match full {
                // Nothing but holes: what is stored is all there is.
                Some(full) if !has_episodes(&json) => return Ok(full.to_string()),
                None if info.is_empty => return Ok(json),
                _ => {}
            }
            let new = new_value(old.as_ref(), before.as_deref(), &json);
            let key = key.clone();
            if (Ready { key, old, new }).store(c, now)? {
                return Ok(json);
            }
        }
        Err(broken("a series that others kept writing"))
    })
    .await
}

struct Info {
    fields: JsObject,
    episodes: JsObject,
    /// The provider named not a single thing.
    is_empty: bool,
}

impl Info {
    /// A season that came with nothing but some of its stored episodes keeps them all: what is missing is
    /// more likely a page that did not come.
    fn to_json(&self, old: Option<&str>) -> String {
        let (mut fields, mut episodes) = (self.fields.clone(), self.episodes.clone());
        for (season, list) in pairs(old.and_then(|old| member(old, "episodes"))) {
            let new = episodes.get(&season).map(episode_ids);
            let old = episode_ids(list);
            if new.is_some_and(|new| new.len() < old.len() && new.is_subset(&old)) {
                episodes.set(&season, Some(list.to_string()));
            }
        }
        fields.set("episodes", Some(episodes.to_json()));
        fields.to_json()
    }
}

fn episode_ids(list: &str) -> HashSet<&str> {
    let episodes = entries(list, 0).into_iter().flatten();
    episodes.filter_map(|at| member(&list[at], "id")).collect()
}

fn empty_object() -> Result<JsObject, Missed> {
    JsObject::from_js("{}").ok_or_else(|| broken("an empty object"))
}

/// `value || other`, as text.
fn text_or(value: Js<'_>, other: impl Fn() -> String) -> String {
    match value {
        Some(value) if is_truthy(value) => value.to_string(),
        _ => quoted(&other()),
    }
}

/// The entries of one season, all pages.
async fn parts<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    slot: u64,
    op: &'static str,
    (series, season): (i64, &Value),
) -> Result<Vec<Page>, Missed> {
    let mut pages = Vec::new();
    let mut seen = HashSet::new();
    loop {
        let args = json!({
            "category": "*", "page": pages.len() + 1, "movieId": series, "seasonId": season,
        });
        let page = ask(x, slot, op, args).await?;
        let before = seen.len();
        for item in page.items() {
            seen.insert(member(item, "id").unwrap_or_default().to_string());
        }
        if seen.len() == before {
            return Ok(pages);
        }
        pages.push(page);
    }
}

/// `episodes`: those read, with their series and number, also when it ends in an error.
async fn read_info<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    slot: u64,
    id: i64,
    remembered: &mut Vec<(i64, i64, i64)>,
) -> Result<Info, Missed> {
    let args = json!({ "category": "*", "page": 1, "movieId": id });
    let answer = ask(x, slot, "movies", args).await?;
    if !answer.is_answer {
        return Err(broken("no list where a series' seasons were asked for"));
    }
    let all: Vec<&str> = answer.items().collect();
    let has = |item: &str, name: &str| is_true(member(item, name));
    let said = all.iter().copied().filter(|item| has(item, "is_season"));
    let mut seasons: Vec<&str> = said.collect();
    if seasons.is_empty() {
        // Some portals don't say which are seasons.
        let likely = all.iter().copied().filter(|item| {
            let is_named = has(item, "season_number") || has(item, "season_name");
            is_named && has(item, "id") && !has(item, "is_episode")
        });
        seasons = likely.collect();
    }
    let series = all.iter().find(|item| has(item, x.series_flag));
    let series = series.or(all.first()).copied();

    let mut episodes = empty_object()?;
    for season in &seasons {
        x.pace.wait(SEASON_GAP_MS).await;
        let number = template(or(member(season, "season_number"), Some("\"1\"")))?;
        let season_id = id_of(member(season, "id")).map_or(Value::Null, Value::from);
        let mut pages = parts(x, slot, "movies", (id, &season_id)).await?;
        if pages.is_empty() {
            // Some have their episodes among the series.
            pages = parts(x, slot, "series", (id, &season_id)).await?;
        }
        let items: Vec<&str> = pages.iter().flat_map(Page::items).collect();
        let said = items.iter().copied().filter(|item| has(item, "is_episode"));
        let said: Vec<&str> = said.collect();
        let items = if said.is_empty() { items } else { said };
        let in_season = parse_int(Some(&quoted(&number)), false);
        let mut list = Vec::with_capacity(items.len());
        for (i, item) in items.into_iter().enumerate() {
            let place = (i + 1).to_string();
            let n = parse_int(or(member(item, "series_number"), Some(&place)), false);
            let episode = as_number(member(item, "id"));
            if episode.fract() == 0.0 && episode.abs() < EXACT {
                let n = if n.is_finite() { n as i64 } else { 0 };
                remembered.push((episode as i64, id, n));
            }
            list.push(episode_row(item, n, in_season));
        }
        episodes.set(&number, Some(format!("[{}]", list.join(","))));
    }

    let of = |name: &str| maybe(series, name);
    let cover = icon(of("screenshot_uri"), x.icon_base)?;
    let info = Object::new()
        .put("name", or_none(of("name")))
        .put("cover", Some(&cover))
        .put("plot", or_none(of("description")))
        .put("cast", or_none(of("actors")))
        .put("director", or_none(of("director")))
        .put("genre", or_none(of("genres_str")))
        .put("releaseDate", or_none(of("year")))
        .put("rating", or(of("rating_imdb"), Some("0")))
        .put("backdrop_path", Some("[]"))
        .text("youtube_trailer", "")
        .text("episode_run_time", "")
        .put("category_id", or(of("category_id"), Some("\"0\"")))
        .end();
    let seasons: Result<Vec<String>, Missed> = seasons.iter().map(|s| season_row(s)).collect();
    let mut fields = empty_object()?;
    fields.set("info", Some(info));
    // Its place only.
    fields.set("episodes", None);
    fields.set("seasons", Some(format!("[{}]", seasons?.join(","))));
    Ok(Info {
        fields,
        episodes,
        is_empty: all.is_empty(),
    })
}

fn episode_row(item: &str, n: f64, season: f64) -> String {
    let title = text_or(member(item, "name"), || {
        format!("Episode {}", number_text(n))
    });
    let info = Object::new()
        .number("season", season)
        .text("plot", "")
        .number("duration_secs", 0.0)
        .number("rating", 0.0)
        .text("movie_image", "")
        .put("releasedate", or_none(member(item, "date_add")))
        .end();
    Object::new()
        .put("id", member(item, "id"))
        .number("episode_num", n)
        .put("title", Some(&title))
        .text("container_extension", "m3u8")
        .put("info", Some(&info))
        .text("direct_source", "")
        .end()
}

fn season_row(s: &str) -> Result<String, Missed> {
    let of = |name: &str| member(s, name);
    let number = template(of("season_number"))?;
    let name = text_or(of("season_name"), || format!("Season {number}"));
    let count = parse_int(or(of("season_series"), Some("0")), false);
    let in_order = parse_int(or(of("season_number"), Some("1")), false);
    let row = Object::new()
        .put("air_date", or_none(of("date_add")))
        .number("episode_count", count)
        .number("id", parse_int(of("id"), false))
        .put("name", Some(&name))
        .text("overview", "")
        .number("season_number", in_order)
        .text("cover", "")
        .text("cover_big", "");
    Ok(row.end())
}

#[cfg(test)]
#[path = "list_warm_tests.rs"]
pub mod tests;
