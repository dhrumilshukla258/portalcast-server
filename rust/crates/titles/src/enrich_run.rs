#![allow(dead_code)] // wired by the lead
//! Enrichment: titles the provider or the library has are matched to TMDB and stored, and filled in from
//! the other sources (src/content/metaEnrichment.ts resolveMeta, enrichMovies, enrichSeries,
//! enrichLocalTitle, backfillPortalCategoryIds, backfillBackdrops, sweepHiddenProgress, enrichContentMeta;
//! tmdb.ts fetchMeta, lookupByTmdbId; imdbIndex.ts tmdbMetaViaImdb; providerDates.ts; episodeWatch.ts).
//! OMDb, TVmaze and IMDb's ratings are in enrich_sources.rs, the storing in title_store.rs.
//! rust/tests/cases/enrich-run.json is recorded from Node: the same questions, in order and at the same
//! time, and the same rows.
//!
//! **Three answers, never two.** Found and none are kept (`tmdb_*` in `xtream_cache`) and stored; no answer
//! changes nothing: a title that is there stays as it is, a new one is listed from the provider's data
//! without `enrichedAt`, and is asked for in the next pass. `Asks` ends a pass whose source is away.
//!
//! **Run it on a thread of its own** (`spawn_blocking` with the runtime's `block_on`): it reads and writes
//! the database as it goes, and `choose_shown` pauses. One pass at a time; that is the caller's to see to.
//! One category's list is in memory at a time.
//!
//! Not as Node, on purpose:
//! - What the rules do not read exactly (`Trouble::Odd`) is never stored. A new title with such an answer is
//!   listed open, and TMDB is asked for it again a day later at the earliest (`odd_key`).
//! - A success without the fields an answer has (`{"success": false}`, `null`) is no answer. Node takes it
//!   for "there is none".
//! - A title with a pinned id is never searched by name, also when its kept answer is of an older shape or
//!   gone (a title that was hidden and is back). Node searches by name then.
//! - After a title without an answer a pass waits, longer each time (`Asks::missed`), and what a stopped pass left is
//!   asked for again an hour later (`open_titles`). Node goes on at once, and passes over what is left for a day.
//! - Series that could not be read come after the others in the next run (`new_episodes`).
//! - The backdrops of a pass stop when TMDB is away. Node asks on for each title.
//! - Hidden titles: an empty answer must be of the title's own profile and say itself that it counts
//!   none (`total_items` 0), and the title is looked for again in the moment its progress ends.

use crate::enrich_sources::{self, Filled, Web};
use crate::heavy_turn;
use crate::imdb_match::{ImdbIndex, PortalPeople, parse_year, portal_people_hashes};
use crate::js_json::{JsObject, restringify, value_of};
use crate::kind::Kind;
use crate::list_source::{ListSource, NO_SLOT, Reply};
use crate::list_store;
use crate::local_time::{Local, Zone};
use crate::match_rules::{
    KeyInput, extract_year, get, list, natural_group_key, odd, pick_result, portal_plot,
    search_path, split_list, text_or_none, title_year_of, tmdb_queries, to_number, truthy,
    truthy_text,
};
use crate::provider_json::{entries, is_list, member, members, plain_text, quoted};
use crate::settings::js_trim;
use crate::time::{is_within, parse_sequelize_date, sequelize_date};
use crate::title_clean::{Rules, exact};
use crate::title_store::{self, Merges, Title, Was};
use crate::tmdb_http::Said;
use crate::tmdb_meta::{self, Details, Meta, Person, Resolved, build_meta};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Between two titles TMDB is asked for (metaEnrichment.ts THROTTLE_MS).
pub const THROTTLE_MS: u64 = 350;
/// Titles in a row without an answer, after which a pass asks no more.
pub const NO_ANSWER_LIMIT: u32 = 10;
/// The longest pause after a title without an answer. All of them before the limit are half a minute: the pass has the
/// turn for heavy work meanwhile, and what it leaves is asked for again an hour later.
const LONGEST_REST_MS: u64 = 5_000;
/// What is kept for a title a source does not know.
pub const NOT_FOUND: &str = "{\"_not_found\":true}";
/// The category of every library title.
pub const LOCAL_CATEGORY: &str = "local";
/// Rows written in one transaction, and the pause for others to write in between.
const AT_ONCE: usize = 500;
/// Where the answers for library titles are kept.
const LOCAL_KEPT: &str = "tmdb_local_";
const PAUSE: Duration = Duration::from_millis(20);

// ── what a pass works with ─────────────────────────────────────────────────────

/// Why a title was not dealt with. Nothing of it was stored.
#[derive(Debug)]
pub enum Trouble {
    /// A value the rules do not read exactly: skip and count it, trying again gives the same.
    Odd,
    /// TMDB gave no answer, for a title that stays as it is without one.
    NoAnswer,
    Database(rusqlite::Error),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trouble::Odd => f.write_str("a value this server cannot read exactly"),
            Trouble::NoAnswer => {
                f.write_str("TMDB does not answer; the title is unchanged, try again later")
            }
            Trouble::Database(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Trouble {}

impl From<rusqlite::Error> for Trouble {
    fn from(e: rusqlite::Error) -> Trouble {
        use rusqlite::Error::{FromSqlConversionFailure, InvalidColumnType};
        let is_value = matches!(e, FromSqlConversionFailure(..) | InvalidColumnType(..));
        if is_value || title_store::is_odd(&e) {
            Trouble::Odd
        } else {
            Trouble::Database(e)
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a pass works with.
pub struct Run<'a, W> {
    pub web: &'a W,
    /// The pass's own connection (db.rs `open`). Never held while something is asked.
    pub db: &'a Mutex<Connection>,
    pub rules: &'a Rules,
    /// None: matching by IMDb is off, or its index was never built. Opened anew for each pass.
    pub imdb: Option<&'a Mutex<ImdbIndex>>,
    /// The settings tvmazeEnabled and omdbDailyLimit.
    pub is_tvmaze_on: bool,
    pub omdb_a_key: u64,
}

impl<W> Run<'_, W> {
    pub fn with_db<T>(
        &self,
        work: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Result<T, Trouble> {
        Ok(work(&mut locked(self.db))?)
    }
}

/// metaEnrichment.ts AskState: the titles in a row TMDB gave no answer for in one pass. An answer, found
/// or none, starts the count again.
#[derive(Debug)]
pub struct Asks {
    pass: &'static str,
    misses: u32,
    /// TMDB answers, only not for the last titles.
    is_there: bool,
    is_stopped: bool,
}

impl Asks {
    pub fn new(pass: &'static str) -> Asks {
        Asks {
            pass,
            misses: 0,
            is_there: false,
            is_stopped: false,
        }
    }

    /// The pass asks no more: what is open waits for the next one.
    pub fn is_stopped(&self) -> bool {
        self.is_stopped
    }

    pub fn answered(&mut self) {
        self.misses = 0;
        self.is_there = false;
    }

    /// One more without an answer. At the limit TMDB is asked whether it answers at all: if so, these titles
    /// were refused one by one, and the count starts again. Until then each pause is longer than the last, so that
    /// a moment without TMDB does not end the pass.
    pub async fn missed<W: Web>(&mut self, web: &W) {
        self.misses += 1;
        if self.is_stopped {
            return;
        }
        if self.misses < NO_ANSWER_LIMIT {
            let longer = (THROTTLE_MS << (self.misses - 1)).min(LONGEST_REST_MS);
            if web.has_tmdb_key() {
                web.rest(if self.is_there { THROTTLE_MS } else { longer })
                    .await;
            }
            return;
        }
        // A proxy that says 404 to everything is not TMDB.
        if matches!(web.tmdb("/configuration").await, Said::Json(_)) {
            self.misses = 0;
            self.is_there = true;
            web.rest(THROTTLE_MS).await;
            return;
        }
        self.is_stopped = true;
        crate::log(json!({
            "event": "enrich_pass_stopped", "run": self.pass, "titles_without_answer": NO_ANSWER_LIMIT
        }));
    }
}

// ── stored values ──────────────────────────────────────────────────────────────

pub(crate) fn get_config(c: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    let value = c
        .prepare_cached("SELECT CAST(value AS TEXT) FROM system_config WHERE key = ?1")?
        .query_row([key], |r| r.get::<_, Option<String>>(0))
        .optional()?;
    Ok(value.flatten())
}

pub(crate) fn set_config(c: &Connection, key: &str, json: &str, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
        params![key, json, sequelize_date(now)],
    )?;
    Ok(())
}

fn word(kind: Kind) -> &'static str {
    match kind {
        Kind::Movie => "movie",
        Kind::Series => "series",
    }
}

/// A kind's lists in `xtream_cache`, and where an entry has its id.
fn list_words(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Movie => ("vod_streams_", "stream_id"),
        Kind::Series => ("series_list_", "series_id"),
    }
}

/// The key TMDB's answer for a provider's title is kept under; `id` without "movie_" or "series_".
pub fn kept_key(kind: Kind, id: &str) -> String {
    match kind {
        Kind::Movie => format!("tmdb_movie_{id}"),
        Kind::Series => format!("tmdb_tv_{id}"),
    }
}

/// The categories of a kind that have a list, of every profile, as stored ("*" is the provider's "all").
pub(crate) fn categories(c: &Connection, kind: Kind) -> rusqlite::Result<Vec<String>> {
    let all = list_store::genres(c, word(kind), None)?.into_iter();
    Ok(all
        .map(|g| g.id)
        .filter(|id| !id.is_empty() && id != "*")
        .collect())
}

/// A category's list as its text; None when there is none.
pub(crate) fn list_of(
    c: &Connection,
    kind: Kind,
    category: &str,
) -> rusqlite::Result<Option<String>> {
    let held = list_store::read(c, &format!("{}{category}", list_words(kind).0))?;
    Ok(held.map(|h| h.json).filter(|text| is_list(text)))
}

/// `String(item.stream_id)` or `series_id`; None when it has none.
pub(crate) fn id_in(item: &str, kind: Kind) -> Option<String> {
    let id = member(item, list_words(kind).1).filter(|id| *id != "null")?;
    plain_text(id).filter(|id| !id.is_empty())
}

// ── what is kept of TMDB ───────────────────────────────────────────────────────

/// What is kept for a title.
pub(crate) enum Kept {
    Nothing,
    /// TMDB has none.
    None,
    /// From before ratings, IMDb ids or details were kept: asked for again.
    Older,
    /// Without details when they were kept as null.
    Found(Box<Meta>, bool),
}

fn texts(v: &Value) -> Option<Vec<String>> {
    let one = |t: &Value| t.as_str().map(String::from).or_else(odd);
    list(v)?.iter().map(one).collect()
}

fn whole(v: &Value) -> Option<Option<i64>> {
    match v {
        Value::Null => Some(None),
        _ => v.as_i64().map(Some).or_else(odd),
    }
}

fn real(v: &Value) -> Option<Option<f64>> {
    match v {
        Value::Null => Some(None),
        _ => v.as_f64().map(Some).or_else(odd),
    }
}

fn field(v: &Value, key: &str) -> Option<Option<String>> {
    Some(text_or_none(get(v, key))?.map(String::from))
}

fn person_of(v: &Value) -> Option<Person> {
    let kinds = ["cast", "director", "writer", "creator"];
    Some(Person {
        kind: kinds.into_iter().find(|k| v["kind"] == *k).or_else(odd)?,
        name: field(v, "name")?.or_else(odd)?,
        role: field(v, "role")?,
        order: whole(get(v, "order"))?.or_else(odd)?,
        tmdb_person_id: whole(get(v, "tmdbPersonId"))?,
        photo: field(v, "photo")?,
        gender: whole(get(v, "gender"))?,
    })
}

fn details_of(v: &Value) -> Option<Details> {
    let people = list(get(v, "people"))?.iter();
    Some(Details {
        tagline: field(v, "tagline")?,
        age_rating: field(v, "ageRating")?,
        runtime: real(get(v, "runtime"))?,
        studios: texts(get(v, "studios"))?,
        collection: field(v, "collection")?,
        original_title: field(v, "originalTitle")?,
        premiered: field(v, "premiered")?,
        logo: field(v, "logo")?,
        people: people.map(person_of).collect::<Option<_>>()?,
    })
}

/// None: a value Node did not write.
fn read_kept(text: &str) -> Option<Kept> {
    // Node's own reader gives "nothing kept" for a text that is no JSON.
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Some(Kept::Nothing);
    };
    if !truthy(&v) {
        return Some(Kept::Nothing);
    }
    let Some(fields) = v.as_object() else {
        return odd();
    };
    if fields.contains_key("_not_found") {
        return Some(Kept::None);
    }
    let today = [
        "originalLanguage",
        "releaseYear",
        "rating",
        "imdbId",
        "details",
    ];
    if today.iter().any(|key| !fields.contains_key(*key)) {
        return Some(Kept::Older);
    }
    // What a title would lose if it were read as "none".
    let needed = [
        "cast",
        "director",
        "overview",
        "genres",
        "countries",
        "keywordIds",
    ];
    if needed.iter().any(|key| !fields.contains_key(*key)) {
        return odd();
    }
    let details = get(&v, "details");
    let numbers = list(get(&v, "keywordIds"))?.iter();
    let meta = Meta {
        poster: field(&v, "poster")?,
        backdrop: field(&v, "backdrop")?,
        backdrop_hd: field(&v, "backdropHd")?,
        overview: field(&v, "overview")?,
        cast: field(&v, "cast")?,
        director: field(&v, "director")?,
        trailer_key: field(&v, "trailerKey")?,
        tmdb_id: whole(get(&v, "tmdbId"))?.or_else(odd)?,
        genres: texts(get(&v, "genres"))?,
        original_language: field(&v, "originalLanguage")?,
        countries: texts(get(&v, "countries"))?,
        keyword_ids: numbers
            .map(|n| n.as_i64().or_else(odd))
            .collect::<Option<_>>()?,
        release_year: field(&v, "releaseYear")?,
        rating: real(get(&v, "rating"))?,
        rating_count: whole(get(&v, "ratingCount"))?,
        imdb_id: field(&v, "imdbId")?,
        details: details_of(details)?,
    };
    Some(Kept::Found(Box::new(meta), truthy(details)))
}

fn text_json(v: &Option<String>) -> String {
    v.as_deref().map_or_else(|| "null".to_string(), quoted)
}

fn number_json<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or_else(|| "null".to_string(), |n| n.to_string())
}

fn texts_json(v: &[String]) -> String {
    let all: Vec<String> = v.iter().map(|t| quoted(t)).collect();
    format!("[{}]", all.join(","))
}

/// `JSON.stringify` of tmdb.ts TmdbMeta: its fields in their order (`Meta::to_json` sorts them).
fn kept_text(m: &Meta) -> String {
    let d = &m.details;
    let person = |p: &Person| {
        format!(
            "{{\"kind\":\"{}\",\"name\":{},\"role\":{},\"order\":{},\"tmdbPersonId\":{},\"photo\":{},\"gender\":{}}}",
            p.kind,
            quoted(&p.name),
            text_json(&p.role),
            p.order,
            number_json(p.tmdb_person_id),
            text_json(&p.photo),
            number_json(p.gender)
        )
    };
    let people: Vec<String> = d.people.iter().map(person).collect();
    let details = format!(
        "{{\"tagline\":{},\"ageRating\":{},\"runtime\":{},\"studios\":{},\"collection\":{},\"originalTitle\":{},\"premiered\":{},\"logo\":{},\"people\":[{}]}}",
        text_json(&d.tagline),
        text_json(&d.age_rating),
        number_json(d.runtime),
        texts_json(&d.studios),
        text_json(&d.collection),
        text_json(&d.original_title),
        text_json(&d.premiered),
        text_json(&d.logo),
        people.join(",")
    );
    let keywords: Vec<String> = m.keyword_ids.iter().map(i64::to_string).collect();
    format!(
        "{{\"poster\":{},\"backdrop\":{},\"backdropHd\":{},\"overview\":{},\"rating\":{},\"ratingCount\":{},\"imdbId\":{},\"cast\":{},\"director\":{},\"trailerKey\":{},\"tmdbId\":{},\"genres\":{},\"originalLanguage\":{},\"countries\":{},\"keywordIds\":[{}],\"releaseYear\":{},\"details\":{details}}}",
        text_json(&m.poster),
        text_json(&m.backdrop),
        text_json(&m.backdrop_hd),
        text_json(&m.overview),
        number_json(m.rating),
        number_json(m.rating_count),
        text_json(&m.imdb_id),
        text_json(&m.cast),
        text_json(&m.director),
        text_json(&m.trailer_key),
        m.tmdb_id,
        texts_json(&m.genres),
        text_json(&m.original_language),
        texts_json(&m.countries),
        keywords.join(","),
        text_json(&m.release_year),
    )
}

impl<W: Web> Run<'_, W> {
    pub(crate) fn kept(&self, key: &str) -> Result<Kept, Trouble> {
        // One that cannot be read is asked for again.
        match self.with_db(|c| list_store::read(c, key)) {
            Ok(None) => Ok(Kept::Nothing),
            Ok(Some(held)) => Ok(read_kept(&held.json).unwrap_or(Kept::Older)),
            Err(Trouble::Odd) => Ok(Kept::Older),
            Err(other) => Err(other),
        }
    }

    /// Keeps an answer, unless an admin gave the title another TMDB id, or took one away, while it was
    /// asked for: what "Fix match" keeps is not written over. Whether the answer still counts.
    pub(crate) fn keep(&self, ask: &TitleFacts<'_>, answer: &Match) -> Result<bool, Trouble> {
        let its_id = match answer {
            Match::Found(meta) => Some(meta.tmdb_id),
            Match::None | Match::NoAnswer => None,
        };
        let text = match answer {
            Match::Found(meta) => kept_text(meta),
            Match::None => NOT_FOUND.to_string(),
            Match::NoAnswer => return Ok(false),
        };
        let now = self.web.now_ms();
        self.with_db(|c| {
            let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // A library title's pin is in the key.
            if !ask.is_local() {
                let pin = pin_of(&t, ask.id)?.filter(|id| *id != 0);
                if pin != ask.pin() && (pin.is_none() || pin != its_id) {
                    return Ok(false);
                }
            }
            list_store::write(&t, ask.kept_as, &text, now)?;
            t.commit()?;
            Ok(true)
        })
    }

    /// Stores what was found (title_store.rs `store`). `choose_shown` has to run at the end of the pass.
    /// False: the admin has chosen another match meanwhile, which stays; what was found is not kept either. Or
    /// the title was hidden after `read_at`, when the pass read it (title_store.rs `store_listed`).
    pub fn store(&self, title: &Title<'_>, read_at: u64) -> Result<bool, Trouble> {
        let now = self.web.now_ms();
        self.with_db(|c| {
            // Read each time: a pass takes hours, and the admin may merge titles meanwhile.
            let merges = Merges::read(c)?;
            let is_stored =
                title_store::store_listed(c, self.rules, &merges, title, (read_at, now))?;
            if !is_stored && title.category != LOCAL_CATEGORY {
                forget_other(c, title)?;
            }
            Ok(is_stored)
        })
    }

    /// Lists a new title nobody answered for with what is kept for its name (title_store.rs `store_old_listed`).
    fn store_old(&self, title: &Title<'_>, read_at: u64) -> Result<bool, Trouble> {
        let now = self.web.now_ms();
        self.with_db(|c| {
            let merges = Merges::read(c)?;
            title_store::store_old_listed(c, self.rules, &merges, title, (read_at, now))
        })
    }

    /// Lists a new title nobody answered for (title_store.rs `store_open`). Whether anything was stored.
    pub fn store_open(&self, title: &Title<'_>, read_at: u64) -> Result<bool, Trouble> {
        let now = self.web.now_ms();
        self.with_db(|c| {
            let merges = Merges::read(c)?;
            title_store::store_open_listed(c, self.rules, &merges, title, (read_at, now))
        })
    }
}

// ── asking TMDB ────────────────────────────────────────────────────────────────

/// What was found for a title.
#[derive(Clone, Debug, PartialEq)]
pub enum Match {
    Found(Box<Meta>),
    /// TMDB has none.
    None,
    /// Says nothing about the title.
    NoAnswer,
}

/// tmdb.ts lookupByTmdbId: the title TMDB has under this id.
pub async fn by_id<W: Web>(x: &Run<'_, W>, kind: Kind, id: i64) -> Result<Match, Trouble> {
    let (word, extra) = match kind {
        Kind::Movie => ("movie", "release_dates"),
        Kind::Series => ("tv", "content_ratings,aggregate_credits"),
    };
    let path = format!(
        "/{word}/{id}?append_to_response=credits,videos,keywords,images,external_ids,{extra}&include_image_language=null,en"
    );
    match x.web.tmdb(&path).await {
        Said::Json(detail) if detail.get("id").is_some() => {
            let meta = build_meta(&detail, kind == Kind::Movie).ok_or(Trouble::Odd)?;
            Ok(Match::Found(Box::new(meta)))
        }
        Said::Json(_) | Said::NoAnswer => Ok(Match::NoAnswer),
        Said::Missing => Ok(Match::None),
    }
}

/// tmdb.ts fetchMeta: the name's searches in turn, until one gives a title that fits.
pub async fn by_name<W: Web>(
    x: &Run<'_, W>,
    kind: Kind,
    name: &str,
    year: &str,
) -> Result<Match, Trouble> {
    let is_movie = kind == Kind::Movie;
    let title_year = title_year_of(x.rules, name).ok_or(Trouble::Odd)?;
    let cleaned = x.rules.strip_release_noise(name);
    for q in tmdb_queries(x.rules, name, Some(year)).ok_or(Trouble::Odd)? {
        let path = search_path(is_movie, &q.query, q.year.as_deref());
        let answer = match x.web.tmdb(&path).await {
            Said::Json(answer) => answer,
            // A search that finds nothing is an empty list: a 404 is not TMDB's word on the title. And a
            // later search might have found it: not "none".
            Said::Missing | Said::NoAnswer => return Ok(Match::NoAnswer),
        };
        let Some(results) = answer["results"].as_array() else {
            return Ok(Match::NoAnswer);
        };
        let picked = pick_result(results, &q, is_movie, title_year, Some(&cleaned));
        if let Some(at) = picked.ok_or(Trouble::Odd)? {
            let id = results[at]["id"].as_i64().ok_or(Trouble::Odd)?;
            return by_id(x, kind, id).await;
        }
    }
    Ok(Match::None)
}

/// imdbIndex.ts tmdbMetaViaImdb: the IMDb title at the start of the name, then TMDB's title of that IMDb
/// id. None: matching is off, or it found nothing; the name is searched as before.
pub async fn via_imdb<W: Web>(
    x: &Run<'_, W>,
    kind: Kind,
    name: &str,
    year: &str,
    people: Option<&PortalPeople>,
) -> Result<Option<Match>, Trouble> {
    let Some(index) = x.imdb else {
        return Ok(None);
    };
    let year = parse_year(year).ok_or(Trouble::Odd)?;
    let is_read = exact(name)
        && portal_people_hashes(people).is_some()
        && people.is_none_or(|p| to_number(&p.imdb_rating).is_some());
    if !is_read {
        return Err(Trouble::Odd);
    }
    // What is left of its Nones is an index that cannot be read: as in Node, TMDB's search decides.
    let found = locked(index)
        .match_imdb(x.rules, name, kind == Kind::Series, year, people)
        .flatten();
    let Some(found) = found else {
        return Ok(None);
    };
    let path = format!("/find/{}?external_source=imdb_id", found.imdb_id);
    let answer = match x.web.tmdb(&path).await {
        Said::Json(answer) => answer,
        // An id TMDB does not have gives empty lists.
        Said::Missing | Said::NoAnswer => return Ok(Some(Match::NoAnswer)),
    };
    let titles = match kind {
        Kind::Movie => &answer["movie_results"],
        Kind::Series => &answer["tv_results"],
    };
    let Some(id) = titles[0]["id"].as_i64().filter(|id| *id != 0) else {
        return Ok(None);
    };
    Ok(match by_id(x, kind, id).await? {
        Match::Found(mut meta) => {
            if meta.imdb_id.is_none() {
                meta.imdb_id = Some(found.imdb_id);
            }
            Some(Match::Found(meta))
        }
        Match::None => None,
        Match::NoAnswer => Some(Match::NoAnswer),
    })
}

/// A title to be matched, with what its list says of it.
pub struct TitleFacts<'a> {
    /// "movie_5"
    pub id: &'a str,
    pub kind: Kind,
    /// Where the answer is kept (`kept_key`).
    pub kept_as: &'a str,
    pub name: &'a str,
    /// "" for none.
    pub year: &'a str,
    pub genres: &'a [String],
    pub countries: &'a [String],
    pub poster: Option<&'a str>,
    pub overview: Option<&'a str>,
    /// Evidence for the match by IMDb.
    pub people: Option<&'a PortalPeople>,
    /// The TMDB id an admin, an NFO or the folder's name gave it: asked for by that, never searched by name.
    pub pinned: Option<i64>,
}

impl TitleFacts<'_> {
    fn pin(&self) -> Option<i64> {
        self.pinned.filter(|id| *id != 0)
    }

    fn is_local(&self) -> bool {
        self.kept_as.starts_with(LOCAL_KEPT)
    }

    /// Whether a kept answer is one for the pinned id, if there is one.
    fn is_for_pin(&self, kept: &Kept) -> bool {
        match (self.pin(), kept) {
            (None, _) => true,
            (Some(pin), Kept::Found(meta, _)) => meta.tmdb_id == pin,
            // From a search by name, before the pin; a library title's is kept under the pin itself.
            (Some(_), _) => self.is_local(),
        }
    }

    fn with(&self, meta: Option<&Meta>) -> Resolved {
        tmdb_meta::resolve(
            meta,
            self.year,
            self.genres,
            self.countries,
            self.poster,
            self.overview,
        )
    }

    /// The title from the provider's data alone: when TMDB has none, and for `store_open`.
    pub fn unmatched(&self) -> Resolved {
        self.with(None)
    }
}

/// Where it is kept, for a day, that TMDB's answer could not be read. Not in the answer's own place: Node
/// and the titles' pages read that.
fn odd_key(kept_as: &str) -> String {
    format!("tmdb_odd:{kept_as}")
}

/// The title from TMDB: by its pinned id, else through IMDb, else by its name.
async fn look_up<W: Web>(x: &Run<'_, W>, ask: &TitleFacts<'_>) -> Result<Match, Trouble> {
    if let Some(id) = ask.pin() {
        return match by_id(x, ask.kind, id).await? {
            // The admin's id stays, so "none" cannot be stored: asked again in a day.
            Match::None if !ask.is_local() => Err(Trouble::Odd),
            answer => Ok(answer),
        };
    }
    match via_imdb(x, ask.kind, ask.name, ask.year, ask.people).await? {
        Some(answer) => Ok(answer),
        None => by_name(x, ask.kind, ask.name, ask.year).await,
    }
}

/// metaEnrichment.ts resolveMeta: what is stored for a title, from the kept answer or else from TMDB,
/// whose answer is then kept. None: no answer; nothing may be stored but a new title (`store_open`).
/// `asks`: the pass this belongs to; one that is stopped asks nothing.
pub async fn resolve<W: Web>(
    x: &Run<'_, W>,
    ask: &TitleFacts<'_>,
    asks: Option<&mut Asks>,
) -> Result<Option<Resolved>, Trouble> {
    let kept = x.kept(ask.kept_as)?;
    let kept = if ask.is_for_pin(&kept) {
        kept
    } else {
        Kept::Nothing
    };
    resolve_with(x, ask, asks, kept).await
}

/// `resolve`, with `kept` for what is kept.
async fn resolve_with<W: Web>(
    x: &Run<'_, W>,
    ask: &TitleFacts<'_>,
    asks: Option<&mut Asks>,
    kept: Kept,
) -> Result<Option<Resolved>, Trouble> {
    match kept {
        Kept::Found(meta, has_details) => {
            let mut found = ask.with(Some(&meta));
            if !has_details {
                found.details = None;
            }
            return Ok(Some(found));
        }
        Kept::None => return Ok(Some(ask.unmatched())),
        Kept::Nothing | Kept::Older => {}
    }
    if asks.as_ref().is_some_and(|a| a.is_stopped) {
        return Ok(None);
    }
    // Nothing was asked for such a name, and nothing would be.
    if !exact(ask.name) {
        return Err(Trouble::Odd);
    }
    let odd_key = odd_key(ask.kept_as);
    let now = x.web.now_ms();
    let odd = x.with_db(|c| list_store::read_at(c, &odd_key, now))?;
    if odd.is_some_and(|held| !held.stale) {
        return Err(Trouble::Odd);
    }
    let answer = match look_up(x, ask).await {
        Err(Trouble::Odd) => {
            if let Some(asks) = asks {
                asks.answered();
            }
            let now = x.web.now_ms();
            x.with_db(|c| list_store::write(c, &odd_key, "true", now).map(|_| ()))?;
            x.web.wait(THROTTLE_MS).await;
            return Err(Trouble::Odd);
        }
        answer => answer?,
    };
    if answer == Match::NoAnswer {
        if let Some(asks) = asks {
            asks.missed(x.web).await;
        }
        return Ok(None);
    }
    if let Some(asks) = asks {
        asks.answered();
    }
    let counts = x.keep(ask, &answer)?;
    x.web.wait(THROTTLE_MS).await;
    if !counts {
        return Ok(None);
    }
    Ok(Some(match &answer {
        Match::Found(meta) => ask.with(Some(meta)),
        Match::None | Match::NoAnswer => ask.unmatched(),
    }))
}

// ── new titles ─────────────────────────────────────────────────────────────────

/// What a pass over the lists did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    /// Titles that were new or open.
    pub looked: usize,
    pub stored: usize,
    /// Without an answer: asked for in the next pass.
    pub open: usize,
    /// An answer or a value the rules do not read exactly (`Trouble::Odd`): open too, but for a name that
    /// cannot be stored.
    pub odd: usize,
    /// Not written, most often because the database was busy.
    pub failed: usize,
    /// TMDB was away.
    pub is_stopped: bool,
}

/// A title as its list has it.
struct Listed {
    name: String,
    year: String,
    /// Only what the list says is its year, not when it was added.
    own_year: String,
    genres: Vec<String>,
    countries: Vec<String>,
    poster: Option<String>,
    plot: Option<String>,
    people: PortalPeople,
}

/// None: a value the provider does not send.
fn listed(item: &str, kind: Kind, id: &str) -> Option<Listed> {
    let item: Value = serde_json::from_str(item).ok().or_else(odd)?;
    let first = |keys: &[&str]| -> Option<Option<String>> {
        for key in keys {
            if let Some(text) = truthy_text(get(&item, key))? {
                return Some(Some(text));
            }
        }
        Some(None)
    };
    let (fallback, years, genres, poster): (_, &[&str], _, _) = match kind {
        Kind::Movie => ("Movie", &["year", "added"][..], "genres_str", "stream_icon"),
        Kind::Series => ("Series", &["releaseDate"][..], "genre", "cover"),
    };
    let actors = get(&item, "actors");
    let cast = get(&item, "cast");
    Some(Listed {
        name: first(&["name"])?.unwrap_or_else(|| format!("{fallback}_{id}")),
        year: extract_year(&first(years)?.unwrap_or_default()),
        own_year: extract_year(&first(&years[..1])?.unwrap_or_default()),
        genres: split_list(&first(&[genres])?.unwrap_or_default()),
        countries: split_list(&first(&["country"])?.unwrap_or_default()),
        poster: first(&[poster])?,
        plot: portal_plot(&item)?,
        people: PortalPeople {
            directors: get(&item, "director").clone(),
            cast: if kind == Kind::Series && truthy(cast) {
                cast.clone()
            } else {
                actors.clone()
            },
            imdb_rating: get(&item, "rating_imdb").clone(),
        },
    })
}

/// Whether the title is there, and if so whether it was ever answered for.
fn is_answered(c: &Connection, id: &str) -> rusqlite::Result<Option<bool>> {
    c.prepare_cached("SELECT enrichedAt IS NOT NULL FROM content_meta WHERE id = ?1")?
        .query_row([id], |r| r.get(0))
        .optional()
}

/// The TMDB id an admin gave the title: on its row, or kept aside while it was hidden (customArt.ts
/// keepTitle; title_store.rs puts it back).
fn pin_of(c: &Connection, id: &str) -> rusqlite::Result<Option<i64>> {
    let row: Option<Option<i64>> = c
        .prepare_cached("SELECT tmdbIdLocked FROM content_meta WHERE id = ?1")?
        .query_row([id], |r| r.get(0))
        .optional()?;
    if let Some(pin) = row {
        return Ok(pin);
    }
    let kept = get_config(c, &format!("kept_title:{id}"))?;
    let kept = kept.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    Ok(kept.and_then(|v| v["tmdbIdLocked"].as_i64()))
}

/// Takes away a kept answer that is not for the title's pin: "Fix match" keeps its own before it pins, and
/// a pass may have written over it in between. Without a pin the title was hidden meanwhile, and the answer is as
/// right when it is back.
fn forget_other(c: &Connection, title: &Title<'_>) -> rusqlite::Result<()> {
    let pin = pin_of(c, title.id)?.filter(|id| *id != 0);
    if pin.is_none() {
        return Ok(());
    }
    let id = title.id.split_once('_').map_or(title.id, |(_, id)| id);
    let key = kept_key(title.kind, id);
    let kept = list_store::read(c, &key)?.and_then(|held| read_kept(&held.json));
    let is_for_pin = matches!(kept, Some(Kept::Found(meta, _)) if Some(meta.tmdb_id) == pin);
    if !is_for_pin {
        list_store::remove(c, &key)?;
    }
    Ok(())
}

/// What a title of a list is to the one that went under its id.
#[derive(Clone, Copy, PartialEq)]
enum Is {
    Same,
    /// The same name by the rules, and a year more than one away: another film of the name, or a wrong year.
    AnotherYear,
    /// Another name: another title.
    Another,
}

/// `(name, year)`: as the list has it. A name that is not read exactly is taken for the same.
fn compared(rules: &Rules, kind: Kind, was: &Was, (name, year): (&str, &str)) -> Is {
    let cleaned = |name: &str| {
        let input = KeyInput {
            kind: word(kind),
            name,
            year: None,
            tmdb_id: Some(1),
            category: None,
        };
        natural_group_key(rules, &input)
    };
    if let (Some(was), Some(is)) = (cleaned(&was.name), cleaned(name))
        && was != is
    {
        return Is::Another;
    }
    let year = year.parse().ok();
    let year: Option<i64> = year.or_else(|| title_year_of(rules, name).flatten());
    let before = was
        .year
        .as_deref()
        .and_then(|year| year.parse::<i64>().ok());
    match (before, year) {
        (Some(a), Some(b)) if (a - b).abs() > 1 => Is::AnotherYear,
        _ => Is::Same,
    }
}

/// metaEnrichment.ts forgetIfAnother: the provider has given the id of a title that went to another one. What was kept
/// for the old one is not the new one's, but the admin's match stays; the log says so, with what else of the admin's
/// hangs on the id. With another name it goes at once: no details are better than another title's. With only another
/// year it goes when there is a new answer. True: that is so, ask anew.
fn forget_if_another(
    c: &Connection,
    rules: &Rules,
    facts: &TitleFacts<'_>,
    year: &str,
) -> rusqlite::Result<bool> {
    let Some(was) = title_store::was(c, facts.id)? else {
        return Ok(false);
    };
    let is = compared(rules, facts.kind, &was, (facts.name, year));
    if is == Is::Same {
        return Ok(false);
    }
    let mut is_old_kept = false;
    if facts.pin().is_none() {
        let kept = list_store::read(c, facts.kept_as)?.and_then(|held| read_kept(&held.json));
        is_old_kept = is == Is::AnotherYear && matches!(kept, Some(Kept::Found(..)));
        if !is_old_kept {
            list_store::remove(c, facts.kept_as)?;
        }
        list_store::remove(c, &odd_key(facts.kept_as))?;
        list_store::remove(c, &format!("tvmaze_series_{}", facts.id))?;
    }
    // Once: the title has a row when it is asked for again.
    if is_answered(c, facts.id)?.is_none() {
        crate::log(json!({
            "event": "title_id_reused", "id": facts.id, "was": was.name, "was_year": was.year, "is": facts.name,
            "pinned": facts.pin(), "admins": title_store::admins_on(c, facts.id)?,
        }));
    }
    Ok(is_old_kept)
}

/// One title of a list that is new or open.
async fn new_title<W: Web>(
    x: &Run<'_, W>,
    asks: &mut Asks,
    kind: Kind,
    category: &str,
    id: &str,
    (item, read_at): (&str, u64),
    count: &mut Count,
) -> Result<(), Trouble> {
    let its = listed(item, kind, id).ok_or(Trouble::Odd)?;
    let title_id = format!("{}_{id}", word(kind));
    let facts = TitleFacts {
        id: &title_id,
        kind,
        kept_as: &kept_key(kind, id),
        name: &its.name,
        year: &its.year,
        genres: &its.genres,
        countries: &its.countries,
        poster: its.poster.as_deref(),
        overview: its.plot.as_deref(),
        people: Some(&its.people),
        pinned: x.with_db(|c| pin_of(c, &title_id))?,
    };
    let is_anew = x.with_db(|c| forget_if_another(c, x.rules, &facts, &its.own_year))?;
    let found = if is_anew {
        resolve_with(x, &facts, Some(asks), Kept::Nothing).await
    } else {
        resolve(x, &facts, Some(asks)).await
    };
    let (mut found, is_odd) = match found {
        Err(Trouble::Odd) => (None, true),
        found => (found?, false),
    };
    let is_found = found.is_some();
    let is_old = is_anew && !is_found;
    if is_old {
        // What is kept, which asks nothing.
        found = resolve(x, &facts, None).await?;
    }
    let title = Title {
        id: &title_id,
        kind,
        name: &its.name,
        category,
        found: &found.unwrap_or_else(|| facts.unmatched()),
    };
    if is_found {
        if x.store(&title, read_at)? {
            count.stored += 1;
        }
    } else {
        if is_old {
            x.store_old(&title, read_at)?;
        } else {
            x.store_open(&title, read_at)?;
        }
        if is_odd {
            count.odd += 1;
        } else {
            count.open += 1;
        }
    }
    Ok(())
}

/// metaEnrichment.ts enrichMovies and enrichSeries: every title of the lists that is not in the catalog, or
/// was never answered for. `choose_shown` has to run after it.
pub async fn new_titles<W: Web>(x: &Run<'_, W>) -> Count {
    let mut asks = Asks::new("new titles");
    let mut count = Count::default();
    for kind in [Kind::Movie, Kind::Series] {
        if let Err(trouble) = new_of(x, &mut asks, kind, &mut count).await {
            count.failed += 1;
            crate::log(json!({
                "event": "enrich_lists_failed", "kind": word(kind), "error": trouble.to_string()
            }));
        }
    }
    count.is_stopped = asks.is_stopped;
    count
}

async fn new_of<W: Web>(
    x: &Run<'_, W>,
    asks: &mut Asks,
    kind: Kind,
    count: &mut Count,
) -> Result<(), Trouble> {
    // Dealt with in this pass and still open: a title of two categories is asked for once.
    let mut seen: HashSet<String> = HashSet::new();
    for category in x.with_db(|c| categories(c, kind))? {
        let _turn = heavy_turn::take("enrich").await;
        let read_at = x.web.now_ms();
        let Some(text) = x.with_db(|c| list_of(c, kind, &category))? else {
            continue;
        };
        for place in entries(&text, 0).into_iter().flatten() {
            let item = &text[place];
            let Some(id) = id_in(item, kind).filter(|id| kind == Kind::Movie || id != "0") else {
                continue;
            };
            if seen.contains(&id) {
                continue;
            }
            let title = format!("{}_{id}", word(kind));
            let known = x.with_db(|c| is_answered(c, &title))?;
            if known == Some(true) || (known == Some(false) && asks.is_stopped) {
                continue;
            }
            count.looked += 1;
            match new_title(x, asks, kind, &category, &id, (item, read_at), count).await {
                Ok(()) | Err(Trouble::NoAnswer) => {}
                Err(Trouble::Odd) => count.odd += 1,
                Err(Trouble::Database(e)) => {
                    count.failed += 1;
                    crate::log(json!({
                        "event": "enrich_title_failed", "id": title, "error": e.to_string()
                    }));
                }
            }
            seen.insert(id);
        }
    }
    Ok(())
}

// ── a library title ────────────────────────────────────────────────────────────

/// A title of the library (folders or Jellyfin).
pub struct LocalTitle<'a> {
    /// "movie_L5"
    pub id: &'a str,
    pub kind: Kind,
    pub name: &'a str,
    pub year: Option<&'a str>,
    /// Pinned: from the folder's name, an NFO or "Fix match".
    pub tmdb_id: Option<i64>,
}

fn local_row<'a>(t: &LocalTitle<'a>, found: &'a Resolved) -> Title<'a> {
    Title {
        id: t.id,
        kind: t.kind,
        name: t.name,
        category: LOCAL_CATEGORY,
        found,
    }
}

/// metaEnrichment.ts enrichLocalTitle: matches one library title and stores it in the category "local".
/// The TMDB id it matched. `Trouble::NoAnswer`: the title has a match, or was given one, and stays as it is.
pub async fn local_title<W: Web>(
    x: &Run<'_, W>,
    t: &LocalTitle<'_>,
) -> Result<Option<i64>, Trouble> {
    let is_pinned = t.tmdb_id.is_some_and(|id| id != 0);
    let key = match t.tmdb_id {
        Some(id) => format!("{LOCAL_KEPT}{}_{id}", t.id),
        None => format!("{LOCAL_KEPT}{}_search", t.id),
    };
    let read_at = x.web.now_ms();
    let stored: Option<Option<i64>> = x.with_db(|c| {
        c.query_row(
            "SELECT tmdbId FROM content_meta WHERE id = ?1",
            [t.id],
            |r| r.get(0),
        )
        .optional()
    })?;
    let facts = TitleFacts {
        id: t.id,
        kind: t.kind,
        kept_as: &key,
        name: t.name,
        year: t.year.unwrap_or(""),
        genres: &[],
        countries: &[],
        poster: None,
        overview: None,
        people: None,
        pinned: t.tmdb_id,
    };
    let found = match resolve(x, &facts, None).await {
        // A new one is listed all the same.
        Err(Trouble::Odd) if stored.is_none() => None,
        found => found?,
    };
    if let Some(found) = found {
        let is_stored = x.store(&local_row(t, &found), read_at)?;
        return Ok(if is_stored {
            found.tmdb_id
        } else {
            stored.flatten()
        });
    }
    // It must not lose its poster, genres and ratings.
    let is_matched = stored.flatten().is_some_and(|id| id != 0);
    if is_matched || (is_pinned && stored.is_some()) {
        return Err(Trouble::NoAnswer);
    }
    // New, or without a match and so with nothing to lose: its name and year are kept up to date with its
    // folder, also without a key.
    x.store_open(&local_row(t, &facts.unmatched()), read_at)?;
    Ok(None)
}

// ── the whole pass ─────────────────────────────────────────────────────────────

/// What a whole pass did. None: that part failed, and was logged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub tvmaze: Option<Filled>,
    pub imdb: Option<Filled>,
    pub omdb: Option<Filled>,
    pub titles: Count,
    /// Titles that got their category.
    pub categories: Option<usize>,
    pub backdrops: Option<Filled>,
    /// Rows whose "shown" was wrong.
    pub shown: Option<usize>,
}

/// metaEnrichment.ts backfillPortalCategoryIds: rows from before the category was stored get the first one
/// whose list has them.
fn fill_categories(c: &mut Connection, now: u64) -> rusqlite::Result<usize> {
    let mut found: Vec<(String, String)> = Vec::new();
    for kind in [Kind::Movie, Kind::Series] {
        let mut wanted: HashSet<String> = c
            .prepare("SELECT id FROM content_meta WHERE type = ?1 AND portalCategoryId IS NULL")?
            .query_map([word(kind)], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if wanted.is_empty() {
            continue;
        }
        for category in categories(c, kind)? {
            if wanted.is_empty() {
                break;
            }
            let Some(text) = list_of(c, kind, &category)? else {
                continue;
            };
            for place in entries(&text, 0).into_iter().flatten() {
                let Some(id) = id_in(&text[place], kind) else {
                    continue;
                };
                let id = format!("{}_{id}", word(kind));
                if wanted.remove(&id) {
                    found.push((id, category.clone()));
                }
            }
        }
    }
    let mut written = 0;
    in_turns(c, &found, |t, (id, category)| {
        written += t
            .prepare_cached(
                "UPDATE content_meta SET portalCategoryId = ?2, updatedAt = ?3 WHERE id = ?1 AND portalCategoryId IS NULL",
            )?
            .execute(params![id, category, sequelize_date(now)])?;
        Ok(())
    })?;
    Ok(written)
}

/// Writes `rows` some at a time, so that a viewer's save never waits long.
pub(crate) fn in_turns<T>(
    c: &mut Connection,
    rows: &[T],
    mut write: impl FnMut(&Connection, &T) -> rusqlite::Result<()>,
) -> rusqlite::Result<()> {
    for (i, some) in rows.chunks(AT_ONCE).enumerate() {
        if i > 0 {
            std::thread::sleep(PAUSE);
        }
        let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for row in some {
            write(&t, row)?;
        }
        t.commit()?;
    }
    Ok(())
}

/// metaEnrichment.ts backfillBackdrops: the high-resolution backdrop of matched titles that were never
/// looked at for one. Only when an admin asks for it.
async fn backdrops<W: Web>(x: &Run<'_, W>) -> Result<Filled, Trouble> {
    let mut done = Filled::default();
    let titles: Vec<(String, String, i64)> = x.with_db(|c| {
        c.prepare(
            "SELECT id, type, tmdbId FROM content_meta
             WHERE backdropCheckedAt IS NULL AND source = 'tmdb' AND artLocked IS NULL AND COALESCE(tmdbId, 0) <> 0",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
    })?;
    let mut asks = Asks::new("backdrops");
    for (id, kind, tmdb_id) in titles {
        if asks.is_stopped {
            done.stopped = true;
            break;
        }
        let kind = if kind == "movie" {
            Kind::Movie
        } else {
            Kind::Series
        };
        done.looked += 1;
        let answer = by_id(x, kind, tmdb_id).await;
        x.web.wait(THROTTLE_MS).await;
        let meta = match answer {
            Ok(Match::Found(meta)) => meta,
            // Asked again when an admin asks again.
            Ok(Match::None) => {
                asks.answered();
                continue;
            }
            Ok(Match::NoAnswer) => {
                asks.missed(x.web).await;
                continue;
            }
            Err(_) => {
                done.odd += 1;
                continue;
            }
        };
        asks.answered();
        done.answered += 1;
        let has_one = meta.backdrop.is_some() || meta.backdrop_hd.is_some();
        let now = sequelize_date(x.web.now_ms());
        // An image the admin chose meanwhile stays.
        x.with_db(|c| {
            c.prepare_cached(
                "UPDATE content_meta SET backdropCheckedAt = ?2, updatedAt = ?2,
                     backdrop = CASE WHEN ?3 THEN ?4 ELSE backdrop END, backdropHd = CASE WHEN ?3 THEN ?5 ELSE backdropHd END
                 WHERE id = ?1 AND artLocked IS NULL AND tmdbId = ?6",
            )?
            .execute(params![id, now, has_one, meta.backdrop, meta.backdrop_hd, tmdb_id])
        })?;
        done.filled += usize::from(has_one);
    }
    Ok(done)
}

fn told<T>(part: &'static str, done: Result<T, Trouble>) -> Option<T> {
    done.map_err(|trouble| {
        crate::log(json!({
            "event": "enrich_part_failed", "part": part, "error": trouble.to_string()
        }));
    })
    .ok()
}

/// metaEnrichment.ts enrichContentMeta, without the fix-ups (enrich_fixups.rs), which run before it. One at
/// a time. A part that fails does not stop the others.
pub async fn whole_pass<W: Web>(x: &Run<'_, W>, with_backdrops: bool) -> Summary {
    let mut done = Summary {
        tvmaze: told("tvmaze", enrich_sources::tvmaze(x).await),
        imdb: told("imdb", enrich_sources::imdb_ratings(x).await),
        omdb: told("omdb", enrich_sources::omdb(x).await),
        titles: new_titles(x).await,
        ..Summary::default()
    };
    let now = x.web.now_ms();
    done.categories = told("categories", x.with_db(|c| fill_categories(c, now)));
    if with_backdrops {
        done.backdrops = told("backdrops", backdrops(x).await);
    }
    done.shown = told("shown", x.with_db(title_store::choose_shown));
    log_done(&done.titles);
    done
}

/// What a pass left open because TMDB was away, without the other sources: OMDb has its number of questions a day.
pub async fn open_titles<W: Web>(x: &Run<'_, W>) -> Count {
    let titles = new_titles(x).await;
    told("shown", x.with_db(title_store::choose_shown));
    log_done(&titles);
    titles
}

fn log_done(titles: &Count) {
    crate::log(json!({
        "event": "enrich_pass_done", "looked": titles.looked, "stored": titles.stored,
        "open": titles.open, "odd": titles.odd, "failed": titles.failed, "stopped": titles.is_stopped
    }));
}

// ── the provider's dates ───────────────────────────────────────────────────────

/// `Date.parse` in seconds for the forms providers send: "2025-05-01" (UTC), "2025-05-01 10:00:00" (the
/// server's time) and the same with a zone. Any other form is no date here, also the few JavaScript reads.
fn date_seconds(text: &str, zone: &Zone) -> Option<i64> {
    let text = js_trim(text);
    if !text.is_ascii() {
        return None;
    }
    let number = |part: Option<&str>| -> Option<i64> {
        let part = part.filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))?;
        part.parse().ok()
    };
    let (date, time) = text.split_at_checked(10).unwrap_or((text, ""));
    let mut parts = date.split('-');
    let (y, m, d) = (parts.next(), parts.next(), parts.next());
    if y?.len() != 4 || m?.len() != 2 || d?.len() != 2 || parts.next().is_some() {
        return None;
    }
    let (year, month, day) = (number(y)?, number(m)?, number(d)?);
    let is_leap = year.rem_euclid(4) == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 => 28 + i64::from(is_leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(1..=days).contains(&day) {
        return None;
    }
    let mut at = Local {
        year,
        month,
        day,
        hour: 0,
        minute: 0,
        second: 0,
        milli: 0,
    };
    if time.is_empty() {
        return Some(Zone::utc().to_utc(at) / 1000);
    }
    let time = match time.strip_prefix('T') {
        Some(time) => time,
        None if time.starts_with(' ') => time.trim_start_matches(' '),
        None => return None,
    };
    let end = time
        .find(|c: char| !(c.is_ascii_digit() || c == ':' || c == '.'))
        .unwrap_or(time.len());
    let (clock, offset) = time.split_at(end);
    let clock = match clock.split_once('.') {
        Some((clock, fraction)) => {
            number(Some(fraction))?;
            clock
        }
        None => clock,
    };
    let mut parts = clock.split(':');
    let (hour, minute) = (number(parts.next())?, number(parts.next())?);
    let second = match parts.next() {
        Some(second) => number(Some(second))?,
        None => 0,
    };
    if hour > 23 || minute > 59 || second > 59 || parts.next().is_some() {
        return None;
    }
    (at.hour, at.minute, at.second) = (hour, minute, second);
    let offset = offset.trim_start_matches(' ');
    if offset.is_empty() {
        return Some(zone.to_utc(at).div_euclid(1000));
    }
    let utc = Zone::utc().to_utc(at) / 1000;
    if offset == "Z" {
        return Some(utc);
    }
    let (sign, rest) = match offset.split_at_checked(1)? {
        ("+", rest) => (1, rest),
        ("-", rest) => (-1, rest),
        _ => return None,
    };
    let (hours, minutes) = rest.split_once(':')?;
    if hours.len() != 2 || minutes.len() != 2 {
        return None;
    }
    let (hours, minutes) = (number(Some(hours))?, number(Some(minutes))?);
    (hours < 24 && minutes < 60).then_some(utc - sign * (hours * 3600 + minutes * 60))
}

/// providerDates.ts providerSeconds: a date of the provider's as seconds since 1970, from 2000 to tomorrow.
pub(crate) fn provider_seconds(raw: &Value, zone: &Zone, now: u64) -> Option<i64> {
    if raw.is_null() || raw == "" {
        return None;
    }
    let n = to_number(raw)?;
    let seconds = if n.is_finite() {
        // A number is a time or nothing: "0" is not the year 2000.
        let seconds = if n > 1e12 { n / 1000.0 } else { n };
        seconds.floor()
    } else {
        date_seconds(raw.as_str()?, zone)? as f64
    };
    let tomorrow = now as f64 / 1000.0 + 86_400.0;
    (seconds > 946_684_800.0 && seconds < tomorrow).then_some(seconds as i64)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dates {
    pub read: usize,
    pub changed: usize,
}

/// providerDates.ts fillProviderDates: when the provider added each film (the earliest of its categories)
/// or touched each series (the latest), into `providerAddedAt`. Home is made anew when some changed.
pub fn provider_dates(c: &mut Connection, zone: &Zone, now: u64) -> rusqlite::Result<Dates> {
    let mut done = Dates::default();
    let mut found: HashMap<String, i64> = HashMap::new();
    for kind in [Kind::Movie, Kind::Series] {
        for category in categories(c, kind)? {
            let Some(text) = list_of(c, kind, &category)? else {
                continue;
            };
            for place in entries(&text, 0).into_iter().flatten() {
                done.read += 1;
                let item = &text[place];
                let given = |name: &str| member(item, name).filter(|v| *v != "null");
                let raw = match kind {
                    Kind::Movie => given("added"),
                    Kind::Series => given("last_modified").or_else(|| given("added")),
                };
                let raw = raw.and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                let at = raw.and_then(|raw| provider_seconds(&raw, zone, now));
                let (Some(at), Some(id)) = (at, id_in(item, kind)) else {
                    continue;
                };
                found
                    .entry(format!("{}_{id}", word(kind)))
                    .and_modify(|known| {
                        *known = match kind {
                            Kind::Movie => at.min(*known),
                            Kind::Series => at.max(*known),
                        }
                    })
                    .or_insert(at);
            }
        }
    }
    let mut changes: Vec<(String, i64)> = Vec::new();
    {
        let mut titles = c.prepare("SELECT id, providerAddedAt FROM content_meta")?;
        let mut rows = titles.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let stored: Option<i64> = row.get(1)?;
            if let Some(&at) = found.get(&id)
                && stored != Some(at)
            {
                changes.push((id, at));
            }
        }
    }
    drop(found);
    in_turns(c, &changes, |t, (id, at)| {
        t.prepare_cached("UPDATE content_meta SET providerAddedAt = ?2 WHERE id = ?1")?
            .execute(params![id, at])?;
        Ok(())
    })?;
    done.changed = changes.len();
    Ok(done)
}

// ── new episodes ───────────────────────────────────────────────────────────────

const DAY_MS: u64 = 86_400_000;
const WATCH_KEY: &str = "episode_watch";
const WATCHED_WITHIN_MS: u64 = 30 * DAY_MS;
const LOOK_AGAIN_MS: u64 = 20 * 3_600_000;
const FORGET_MS: u64 = 60 * DAY_MS;
const SERIES_A_RUN: usize = 60;
/// Series in a row that could not be read, after which the run ends.
const FAILURES_IN_A_ROW: usize = 3;

/// The provider's series, read anew and stored (list_warm.rs `series_info`), in the background's line.
pub trait SeriesReader: Send + Sync {
    /// `{info, episodes: {season: [...]}, seasons}` as JSON; None when it could not be read.
    fn series_info(&self, id: i64) -> impl Future<Output = Option<String>> + Send;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watched {
    pub checked: usize,
    pub failed: usize,
    /// Series with new episodes: Home is made anew.
    pub changed: usize,
}

/// `/^(?:series_)?(\d+)$/`.
fn series_number(v: &Value) -> Option<i64> {
    let text = truthy_text(v)??;
    let digits = text.strip_prefix("series_").unwrap_or(&text);
    let is_plain = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    is_plain.then(|| digits.parse().ok()).flatten()
}

/// episodeWatch.ts seriesCandidates: the series a history row may be of, best first; none for a row that is
/// not of a series.
fn series_candidates(media_id: &str, meta: Option<&str>) -> Vec<i64> {
    let meta: Value = meta
        .and_then(|text| value_of(text).ok())
        .unwrap_or_default();
    let catalog_id = get(&meta, "catalogId");
    let of_series = match meta["type"].as_str() {
        Some("series") => true,
        Some("movie") => false,
        _ => catalog_id
            .as_str()
            .is_some_and(|id| id.starts_with("series_")),
    };
    let mut ids = Vec::new();
    if !of_series {
        return ids;
    }
    let by_catalog = catalog_id
        .as_str()
        .filter(|id| id.starts_with("series_"))
        .map(Value::from);
    let row = Value::from(media_id);
    for v in [by_catalog.as_ref(), Some(get(&meta, "mediaId")), Some(&row)] {
        if let Some(id) = v.and_then(series_number)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// episodeWatch.ts episodeSummary: how many episodes, and the newest date the provider gave (0: none).
fn episode_summary(info: &Value, zone: &Zone, now: u64) -> (i64, i64) {
    // Seasons numbered from 0 on come as a list, others by their number (Node's Object.values reads both).
    let seasons: Vec<&Value> = match &info["episodes"] {
        Value::Object(seasons) => seasons.values().collect(),
        Value::Array(seasons) => seasons.iter().collect(),
        _ => Vec::new(),
    };
    let episodes = seasons.into_iter().filter_map(Value::as_array).flatten();
    episodes.fold((0, 0), |(n, newest), e| {
        let at = provider_seconds(&e["info"]["releasedate"], zone, now);
        (n + 1, newest.max(at.unwrap_or(0)))
    })
}

/// The last look at a series: its episodes then, and when.
#[derive(Clone, Copy)]
struct Look {
    n: i64,
    at: u64,
}

fn look_of(raw: &str) -> Option<Look> {
    let v: Value = serde_json::from_str(raw).ok()?;
    Some(Look {
        n: v["n"].as_i64()?,
        at: v["at"].as_u64()?,
    })
}

/// episodeWatch.ts newEpisodesAt: the date to store, or None to leave it. A series is never new because
/// this server had not looked before.
fn new_episodes_at(before: Option<Look>, n: i64, newest: i64, now: u64) -> Option<i64> {
    let now_seconds = (now / 1000) as i64;
    let grown_since = before.filter(|b| n > b.n).map(|b| b.at);
    if newest == 0 {
        return grown_since.map(|_| now_seconds);
    }
    // A portal that dates every episode with its season's date: the time of this look.
    let is_stale = grown_since
        .is_some_and(|at| newest * 1000 < i64::try_from(at).unwrap_or(0) - DAY_MS as i64);
    Some(if is_stale { now_seconds } else { newest })
}

/// episodeWatch.ts checkWatchedSeries: the series watched in the last 30 days are read again, at most once
/// a day each and 60 a run; one with new episodes gets its `providerEpisodeAt`. `failed`: the series that could not
/// be read in the runs before, and when. They come last, the longest ago first: a few that never answer would
/// else end every run before the others.
pub async fn new_episodes<W: Web, S: SeriesReader>(
    x: &Run<'_, W>,
    series: &S,
    zone: &Zone,
    failed: &Mutex<HashMap<i64, u64>>,
) -> Result<Watched, Trouble> {
    let mut done = Watched::default();
    let now = x.web.now_ms();
    let since = sequelize_date(now.saturating_sub(WATCHED_WITHIN_MS));
    // Each row with the series it may be of, and when it was watched.
    let recent: Vec<(u64, Vec<i64>)> = x.with_db(|c| {
        let mut rows = Vec::new();
        let mut query = c.prepare(
            "SELECT mediaId, meta, updatedAt FROM user_progress WHERE updatedAt >= ?1 ORDER BY rowid",
        )?;
        let mut found = query.query([since])?;
        while let Some(r) = found.next()? {
            let (media_id, meta, at): (String, Option<String>, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?);
            let ids = series_candidates(&media_id, meta.as_deref());
            if let Some(at) = parse_sequelize_date(&at).filter(|_| !ids.is_empty()) {
                rows.push((at, ids));
            }
        }
        Ok(rows)
    })?;
    if recent.is_empty() {
        return Ok(done);
    }

    // Which of them the lists have: a removed series or an episode's file is not one.
    let wanted: HashSet<i64> = recent.iter().flat_map(|(_, ids)| ids).copied().collect();
    let mut listed: HashSet<i64> = HashSet::new();
    for category in x.with_db(|c| categories(c, Kind::Series))? {
        let Some(text) = x.with_db(|c| list_of(c, Kind::Series, &category))? else {
            continue;
        };
        for place in entries(&text, 0).into_iter().flatten() {
            let id: Option<i64> = id_in(&text[place], Kind::Series).and_then(|id| id.parse().ok());
            listed.extend(id.filter(|id| wanted.contains(id)));
        }
    }
    let mut last: Vec<(i64, u64)> = Vec::new();
    for (at, ids) in recent {
        let Some(id) = ids.into_iter().find(|id| listed.contains(id)) else {
            continue;
        };
        match last.iter_mut().find(|(known, _)| *known == id) {
            Some((_, known)) => *known = at.max(*known),
            None => last.push((id, at)),
        }
    }

    let stored = x.with_db(|c| get_config(c, WATCH_KEY))?;
    let stored = stored.as_deref().and_then(restringify).unwrap_or_default();
    let empty = || JsObject::from_js("{}");
    let mut state = JsObject::from_js(&stored)
        .or_else(empty)
        .ok_or(Trouble::Odd)?;
    let look = |state: &JsObject, id: &str| state.get(id).and_then(look_of);
    last.retain(|(id, _)| {
        look(&state, &id.to_string()).is_none_or(|l| !is_within(now, l.at, LOOK_AGAIN_MS))
    });
    {
        let mut failed = locked(failed);
        failed.retain(|id, _| last.iter().any(|(known, _)| known == id));
        last.sort_by_key(|(id, at)| (failed.get(id).copied(), Reverse(*at)));
    }
    last.truncate(SERIES_A_RUN);

    let mut dates: Vec<(i64, i64)> = Vec::new();
    let mut in_a_row = 0;
    for (id, _) in last {
        if in_a_row >= FAILURES_IN_A_ROW {
            break;
        }
        let info = series.series_info(id).await;
        let info = info.and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let Some(info) = info else {
            done.failed += 1;
            in_a_row += 1;
            locked(failed).insert(id, now);
            continue;
        };
        locked(failed).remove(&id);
        let (n, newest) = episode_summary(&info, zone, now);
        if n == 0 {
            continue; // nothing read: the last count stays
        }
        let key = id.to_string();
        if let Some(at) = new_episodes_at(look(&state, &key), n, newest, now) {
            dates.push((id, at));
        }
        state.set(&key, Some(format!("{{\"n\":{n},\"at\":{now}}}")));
        done.checked += 1;
        in_a_row = 0;
    }
    let all = state.to_json();
    for (key, value) in members(&all, 0).into_iter().flatten() {
        let is_old = look_of(&all[value]).is_some_and(|l| now.saturating_sub(l.at) > FORGET_MS);
        if let Some(key) = plain_text(&all[key]).filter(|_| is_old) {
            state.remove(&key);
        }
    }
    let text = state.to_json();
    let at = x.web.now_ms();
    done.changed = x.with_db(|c| {
        // Together: a series that was looked at and not dated would never be called new.
        let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if text != stored {
            set_config(&t, WATCH_KEY, &text, at)?;
        }
        let mut changed = 0;
        for (id, seconds) in &dates {
            changed += t.execute(
                "UPDATE content_meta SET providerEpisodeAt = ?2 WHERE id = ?1 AND COALESCE(providerEpisodeAt, 0) < ?2",
                params![format!("series_{id}"), seconds],
            )?;
        }
        t.commit()?;
        Ok(changed)
    })?;
    Ok(done)
}

// ── hidden titles' progress ────────────────────────────────────────────────────

const HIDDEN_KEY: &str = "hidden_titles";
/// How long a hidden title keeps what viewers have of it, whatever the provider says meanwhile.
const KEEP_HIDDEN_MS: u64 = 7 * DAY_MS;
/// A note further ahead than this was made while the clock was wrong.
const HIDDEN_AHEAD_MS: u64 = 60_000;

pub struct HiddenCtx<'a, S> {
    /// In the background's line.
    pub source: &'a S,
    pub db: &'a Mutex<Connection>,
    pub now: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hidden {
    /// Titles that are listed again.
    pub back: usize,
    /// Titles whose progress ended, and how many rows that was.
    pub ended: usize,
    pub rows: usize,
}

/// A hidden title as title_store.rs `hide` noted it.
struct Note {
    id: String,
    raw: String,
    category: String,
    at: u64,
}

impl Note {
    fn kind(&self) -> Kind {
        if self.id.starts_with("movie_") {
            Kind::Movie
        } else {
            Kind::Series
        }
    }

    /// The provider's id.
    fn provider_id(&self) -> &str {
        let id = self.id.as_str();
        ["movie_", "series_"]
            .iter()
            .find_map(|p| id.strip_prefix(p))
            .unwrap_or(id)
    }

    /// In its category's list, or in the catalog.
    fn is_back(&self, c: &Connection) -> rusqlite::Result<bool> {
        let text = list_of(c, self.kind(), &self.category)?.unwrap_or_default();
        let mut items = entries(&text, 0).into_iter().flatten();
        if items.any(|at| id_in(&text[at], self.kind()).as_deref() == Some(self.provider_id())) {
            return Ok(true);
        }
        c.query_row(
            "SELECT EXISTS (SELECT 1 FROM content_meta WHERE id = ?1)",
            [&self.id],
            |r| r.get(0),
        )
    }
}

/// None: not as `hide` writes it; left as it is.
fn note_of(key: &str, raw: &str) -> Option<Note> {
    let v: Value = serde_json::from_str(raw).ok()?;
    Some(Note {
        id: plain_text(key)?,
        raw: raw.to_string(),
        category: v["category"].as_str()?.to_string(),
        at: v["at"].as_u64()?,
    })
}

/// profileIds.ts ofOtherProfile: an id in the range (2^48 each) of another profile.
fn of_other_profile(id: &str, slot: u64) -> bool {
    let is_plain = (1..=16).contains(&id.len())
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit());
    let Ok(n) = id.parse::<u64>() else {
        return false;
    };
    let its_slot = if n < (1 << 53) { n >> 48 } else { 0 };
    is_plain && its_slot != slot
}

/// The record of hidden titles while `note` is in it as it was read; None when somebody else dealt with it meanwhile.
fn hidden_with(t: &Connection, note: &Note) -> rusqlite::Result<Option<JsObject>> {
    let text = get_config(t, HIDDEN_KEY)?;
    let hidden = text.as_deref().and_then(restringify);
    let hidden = hidden.as_deref().and_then(JsObject::from_js);
    Ok(hidden.filter(|hidden| hidden.get(&note.id) == Some(note.raw.as_str())))
}

/// The title's week begins now: nobody knows how long ago it went.
fn begin_week(c: &mut Connection, note: &Note, now: u64) -> rusqlite::Result<()> {
    let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(mut hidden) = hidden_with(&t, note)? else {
        return Ok(());
    };
    let begun = format!("{{\"category\":{},\"at\":{now}}}", quoted(&note.category));
    hidden.set(&note.id, Some(begun));
    set_config(&t, HIDDEN_KEY, &hidden.to_json(), now)?;
    t.commit()
}

/// Takes the note away, and the progress with it unless the title is there after all. Rows of progress
/// that ended; None when somebody else dealt with the note meanwhile.
fn settle(
    c: &mut Connection,
    note: &Note,
    is_there: bool,
    now: u64,
) -> rusqlite::Result<Option<(bool, usize)>> {
    let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(mut hidden) = hidden_with(&t, note)? else {
        return Ok(None);
    };
    let is_there = is_there || note.is_back(&t)?;
    let mut rows = 0;
    if !is_there {
        rows = t.execute("DELETE FROM user_progress WHERE mediaId = ?1", [&note.id])?;
    }
    hidden.remove(&note.id);
    set_config(&t, HIDDEN_KEY, &hidden.to_json(), now)?;
    t.commit()?;
    Ok(Some((is_there, rows)))
}

/// 0 or "0"; not a value that is missing or empty, which JavaScript's Number also makes 0.
fn is_zero(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => !js_trim(s).is_empty() && to_number(v) == Some(0.0),
        _ => false,
    }
}

/// What the provider lists for the title's id over every category: Some(whether it has any). None: no
/// answer, or one that does not say it for certain.
async fn is_listed<S: ListSource>(
    source: &S,
    note: &Note,
    slot: u64,
    native: bool,
) -> Option<bool> {
    let op = if native && note.kind() == Kind::Series {
        "series"
    } else {
        "movies"
    };
    let args = json!({ "category": "*", "page": 1, "movieId": note.provider_id() });
    let Reply::Ok(given) = source.ask(op, args).await else {
        return None;
    };
    // The profile may have been switched: another provider knows nothing of this title.
    let of_profile = given.slot.and_then(|s| u64::try_from(s).ok());
    if of_profile != Some(slot) || source.slot() != slot {
        return None;
    }
    let answer: Value = serde_json::from_str(&given.json).ok()?;
    let is_empty = answer["js"]["data"].as_array()?.is_empty();
    // An empty list alone is not enough: the provider must count none too.
    if is_empty && !is_zero(&answer["js"]["total_items"]) {
        return None;
    }
    Some(!is_empty)
}

/// metaEnrichment.ts sweepHiddenProgress: the titles an open or the scan has hidden, in the categories just
/// `compared` (of `all`). One that is listed again keeps its progress. For one hidden for 7 days the
/// provider is asked once more, over every category: only an empty list ends its progress. Without an
/// answer it waits for its category's next turn.
pub async fn end_hidden<S: ListSource>(
    x: &HiddenCtx<'_, S>,
    compared: &HashSet<String>,
    all: &HashSet<String>,
) -> Result<Hidden, Trouble> {
    let mut done = Hidden::default();
    let Some(text) = get_config(&locked(x.db), HIDDEN_KEY)? else {
        return Ok(done);
    };
    let text = restringify(&text).ok_or(Trouble::Odd)?;
    for (key, value) in members(&text, 0).into_iter().flatten() {
        let slot = x.source.slot();
        if slot == NO_SLOT {
            break;
        }
        let Some(note) = note_of(&text[key], &text[value]) else {
            continue;
        };
        if of_other_profile(note.provider_id(), slot) {
            continue;
        }
        // One whose category is not known, or is no more, is looked at every time.
        if all.contains(&note.category) && !compared.contains(&note.category) {
            continue;
        }
        let mut is_there = note.is_back(&locked(x.db))?;
        if !is_there {
            if note.at > x.now.saturating_add(HIDDEN_AHEAD_MS) {
                begin_week(&mut locked(x.db), &note, x.now)?;
                continue;
            }
            if x.now.saturating_sub(note.at) < KEEP_HIDDEN_MS {
                continue;
            }
            // Not known which of its two questions the provider's series answer to: not asked.
            let native = list_store::native_series_source(&locked(x.db), slot)?;
            let Some(native) = native.or((note.kind() == Kind::Movie).then_some(false)) else {
                continue;
            };
            let Some(listed) = is_listed(x.source, &note, slot, native).await else {
                continue;
            };
            is_there = listed;
        }
        match settle(&mut locked(x.db), &note, is_there, x.now)? {
            None => {}
            Some((true, _)) => done.back += 1,
            Some((false, rows)) => {
                done.ended += 1;
                done.rows += rows;
                crate::log(json!({
                    "event": "hidden_title_ended", "id": note.id, "progress_rows": rows
                }));
            }
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrich_sources::{Got, Take};
    use crate::list_source::Pace;
    use crate::provider_door::Given;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use portalcast_base::testing::fill;
    use rusqlite::types::ValueRef;
    use serde_json::Map;
    use std::collections::{BTreeMap, VecDeque};
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    const NOW: u64 = 1_798_000_000_000;

    // ── what is outside ────────────────────────────────────────────────────────

    /// The internet of a test: what was recorded for a question, else `other`; nothing recorded and no
    /// `other` is a question Node did not ask.
    struct Stand {
        now: AtomicU64,
        begun: u64,
        answers: Mutex<HashMap<String, VecDeque<Value>>>,
        other: Option<Value>,
        asked: Mutex<Vec<(u64, String)>>,
        /// The pauses Node does not make.
        rested: Mutex<Vec<u64>>,
        omdb_keys: usize,
    }

    impl Stand {
        fn new(now: u64, asks: &[Value], other: Option<Value>) -> Stand {
            let mut answers: HashMap<String, VecDeque<Value>> = HashMap::new();
            for a in asks {
                answers.entry(question(a)).or_default().push_back(a.clone());
            }
            Stand {
                now: now.into(),
                begun: now,
                answers: answers.into(),
                other,
                asked: Mutex::default(),
                rested: Mutex::default(),
                omdb_keys: 0,
            }
        }

        fn away(now: u64) -> Stand {
            Stand::new(now, &[], Some(json!({ "away": true })))
        }

        fn answer(&self, to: &str, ask: &str) -> Value {
            let question = format!("{to} {ask}");
            let at = self.now_ms() - self.begun;
            locked(&self.asked).push((at, question.clone()));
            let recorded = locked(&self.answers)
                .get_mut(&question)
                .and_then(VecDeque::pop_front);
            recorded
                .or_else(|| self.other.clone())
                .unwrap_or_else(|| panic!("Node did not ask {question}"))
        }

        fn got(&self, to: &str, ask: &str) -> Got {
            let answer = self.answer(to, ask);
            if answer["away"] == true {
                return Got::NoAnswer;
            }
            if answer["unreadable"] == true {
                return Got::Unreadable;
            }
            match answer["status"].as_u64() {
                Some(status) => Got::Refused(status as u16),
                None => Got::Json(answer["json"].clone()),
            }
        }

        fn asked(&self) -> Vec<String> {
            let asked = locked(&self.asked);
            asked.iter().map(|(_, question)| question.clone()).collect()
        }
    }

    fn question(a: &Value) -> String {
        let word = |key: &str| a[key].as_str().unwrap();
        format!("{} {}", word("to"), word("ask"))
    }

    impl Pace for Stand {
        fn now_ms(&self) -> u64 {
            self.now.load(Ordering::SeqCst)
        }

        async fn wait(&self, ms: u64) {
            self.now.fetch_add(ms, Ordering::SeqCst);
        }

        async fn rest(&self, ms: u64) {
            locked(&self.rested).push(ms);
        }
    }

    impl Web for Stand {
        async fn tmdb(&self, path: &str) -> Said {
            match self.got("tmdb", path) {
                Got::Json(json) => Said::Json(json),
                Got::Refused(404) => Said::Missing,
                Got::Refused(_) | Got::Unreadable | Got::NoAnswer => Said::NoAnswer,
            }
        }

        fn omdb_keys(&self) -> usize {
            self.omdb_keys
        }

        async fn omdb(&self, key: usize, imdb_id: &str) -> Got {
            self.got("omdb", &format!("key {} {imdb_id}", key + 1))
        }

        async fn tvmaze(&self, path: &str) -> Got {
            self.got("tvmaze", path)
        }

        async fn ratings_file(&self, take: Take<'_>) -> Result<(), String> {
            let Got::Json(text) = self.got("ratings", "file") else {
                return Err("away".into());
            };
            let mut gz = GzEncoder::new(Vec::new(), Compression::default());
            gz.write_all(text.as_str().unwrap().as_bytes()).unwrap();
            take(&gz.finish().unwrap())
        }
    }

    /// What a provider says of a hidden title.
    #[derive(Clone)]
    enum Says {
        Ok(Value, Option<i64>),
        Down,
        Failed,
        Paused,
        /// An empty list, and the profile is another one afterwards.
        Switches,
    }

    type Speak = dyn Fn(&str, &Value) -> Says + Send + Sync;

    struct Provider {
        says: Box<Speak>,
        asked: Mutex<Vec<(String, Value)>>,
        slot: AtomicU64,
    }

    impl Provider {
        fn new(says: impl Fn(&str, &Value) -> Says + Send + Sync + 'static) -> Provider {
            Provider {
                says: Box::new(says),
                asked: Mutex::default(),
                slot: 0.into(),
            }
        }
    }

    fn given(data: Value) -> Says {
        let total = data.as_array().map_or(0, Vec::len);
        Says::Ok(
            json!({ "js": { "total_items": total, "data": data } }),
            Some(0),
        )
    }

    impl ListSource for Provider {
        async fn ask(&self, op: &'static str, args: Value) -> Reply {
            let says = (self.says)(op, &args);
            locked(&self.asked).push((op.to_string(), args));
            let (json, slot) = match says {
                Says::Ok(json, slot) => (json, slot),
                Says::Down => return Reply::Down,
                Says::Failed => return Reply::Failed(Some(500)),
                Says::Paused => return Reply::Paused,
                Says::Switches => {
                    self.slot.store(1, Ordering::SeqCst);
                    (json!({ "js": { "total_items": 0, "data": [] } }), Some(0))
                }
            };
            Reply::Ok(Given {
                json: json.to_string(),
                slot,
            })
        }

        fn slot(&self) -> u64 {
            self.slot.load(Ordering::SeqCst)
        }
    }

    /// The series a provider reads, by id; null: it could not.
    struct Shows {
        infos: Value,
        asked: Mutex<Vec<String>>,
    }

    impl SeriesReader for Shows {
        async fn series_info(&self, id: i64) -> Option<String> {
            let id = id.to_string();
            locked(&self.asked).push(id.clone());
            let info = self.infos.get(&id);
            let info = info.unwrap_or_else(|| panic!("Node did not ask for series {id}"));
            (!info.is_null()).then(|| info.to_string())
        }
    }

    // ── a small database ───────────────────────────────────────────────────────

    type Row = Map<String, Value>;
    type Tables = BTreeMap<String, Vec<Row>>;

    const TABLES: [(&str, &str); 8] = [
        ("content_meta", "id"),
        ("content_genres", "contentId, id"),
        ("content_countries", "contentId, id"),
        ("content_themes", "contentId, id"),
        ("people", "id"),
        ("title_people", "titleKey, rowid"),
        ("system_config", "key"),
        ("user_progress", "userId, mediaId"),
    ];

    fn database(tables: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        assert!(crate::schema::prepare(&conn).failures.is_empty());
        let mut tables = tables.clone();
        if let Some(kept) = tables.as_object_mut().unwrap().remove("kept") {
            tables["xtream_cache"] = kept;
        }
        fill(&conn, &tables);
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        conn
    }

    fn put_lists(conn: &Connection, lists: &Value) {
        for (key, list) in lists.as_object().unwrap() {
            list_store::write(conn, key, &list.to_string(), NOW).unwrap();
        }
    }

    fn rows_of(conn: &Connection, table: &str, order: &str) -> Vec<Row> {
        let mut read = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
            .unwrap();
        let names: Vec<String> = read.column_names().map(|c| c.to_string()).collect();
        let is_tag = table.starts_with("content_") && table != "content_meta";
        read.query_map([], |r| {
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
                if !(is_tag && name == "id") {
                    row.insert(name.clone(), value);
                }
            }
            Ok(row)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// Every row as SQLite holds it, without what is NULL and the ids of tags; `kept` is the cache without
    /// the lists.
    fn dump(conn: &Connection) -> Tables {
        let mut out: Tables = TABLES
            .iter()
            .map(|(table, order)| (table.to_string(), rows_of(conn, table, order)))
            .collect();
        let mut keys = conn
            .prepare("SELECT key, expiresAt FROM xtream_cache ORDER BY key")
            .unwrap();
        let keys: Vec<(String, String)> = keys
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let lists = ["vod_streams", "series_list", "series_info", "portal_series"];
        let mut kept = Vec::new();
        for (key, expires) in keys {
            if lists.iter().any(|l| key.starts_with(l)) {
                continue;
            }
            let value = list_store::read(conn, &key).unwrap().unwrap().json;
            let row = json!({ "key": key, "value": value, "expiresAt": expires });
            kept.push(row.as_object().unwrap().clone());
        }
        out.insert("kept".into(), kept);
        out
    }

    fn tables_of(v: &Value) -> Tables {
        let rows = |v: &Value| -> Vec<Row> {
            let list = v.as_array().unwrap().iter();
            list.map(|r| r.as_object().unwrap().clone()).collect()
        };
        let all = v.as_object().unwrap().iter();
        all.map(|(t, r)| (t.clone(), rows(r))).collect()
    }

    fn compare(label: &str, node: &Tables, ours: &Tables) {
        for (table, want) in node {
            let mut got = ours[table].clone();
            let mut want = want.clone();
            if table == "system_config" {
                // Node writes the state of the watched series again when nothing of it changed.
                for row in got.iter_mut().chain(&mut want) {
                    row.remove("updatedAt");
                }
            }
            assert_eq!(got.len(), want.len(), "{label}: {table}\n{got:?}");
            for (got, want) in got.iter().zip(&want) {
                assert_eq!(got, want, "{label}: {table}");
            }
        }
    }

    fn run<'a>(web: &'a Stand, db: &'a Mutex<Connection>, rules: &'a Rules) -> Run<'a, Stand> {
        Run {
            web,
            db,
            rules,
            imdb: None,
            is_tvmaze_on: true,
            omdb_a_key: 900,
        }
    }

    fn set_of(v: &Value) -> HashSet<String> {
        let all = v.as_array().unwrap().iter();
        all.map(|t| t.as_str().unwrap().to_string()).collect()
    }

    // ── the recorded passes ────────────────────────────────────────────────────

    /// An index of recorded statements in a file of its own, gone at the end.
    struct Index(std::path::PathBuf);

    impl Index {
        fn new(sql: &str) -> Index {
            let name = format!("pc-enrich-imdb-{}.db", std::process::id());
            let path = crate::db::test_folder().join(name);
            let _ = std::fs::remove_file(&path);
            let conn = crate::db::for_tests(&path);
            conn.execute_batch(sql).unwrap();
            Index(path)
        }
    }

    impl Drop for Index {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    async fn take_local(x: &Run<'_, Stand>, step: &Value) -> Result<Value, Trouble> {
        let text = |key: &str| step[key].as_str().unwrap_or_default();
        let title = LocalTitle {
            id: text("id"),
            kind: if text("kind") == "series" {
                Kind::Series
            } else {
                Kind::Movie
            },
            name: text("name"),
            year: step["year"].as_str(),
            tmdb_id: step["tmdb"].as_i64(),
        };
        match local_title(x, &title).await {
            Ok(id) => Ok(json!({ "matched": id })),
            Err(Trouble::NoAnswer) => Ok(json!({ "refused": true })),
            Err(other) => Err(other),
        }
    }

    async fn take_episodes(
        x: &Run<'_, Stand>,
        zone: &Zone,
        step: &Value,
    ) -> Result<Value, Trouble> {
        let shows = Shows {
            infos: step["infos"].clone(),
            asked: Mutex::default(),
        };
        let done = new_episodes(x, &shows, zone, &Mutex::default()).await?;
        let asks = step["asks"].as_array().unwrap().iter();
        let want: Vec<&str> = asks.map(|a| a["ask"].as_str().unwrap()).collect();
        assert_eq!(*locked(&shows.asked), want);
        let failed = match done.failed {
            0 => String::new(),
            n => format!(", {n} not read"),
        };
        Ok(json!(format!(
            "{} series checked{failed}, {} with new episodes",
            done.checked, done.changed
        )))
    }

    async fn take_hidden(x: &Run<'_, Stand>, step: &Value) -> Result<(), Trouble> {
        const NATIVE: &str = "portal_series_source";
        let now = x.web.now_ms();
        x.with_db(|c| {
            if step["native"] == true {
                list_store::write(c, NATIVE, "\"native\"", now)?;
            } else {
                list_store::remove(c, NATIVE)?;
            }
            Ok(())
        })?;
        let mut known: Vec<((String, Value), Value)> = Vec::new();
        for a in step["asks"].as_array().unwrap() {
            let (op, args) = a["ask"].as_str().unwrap().split_once(' ').unwrap();
            let args = serde_json::from_str(args).unwrap();
            known.push(((op.to_string(), args), a.clone()));
        }
        let questions: Vec<(String, Value)> = known.iter().map(|(q, _)| q.clone()).collect();
        let provider = Provider::new(move |op, args| {
            let answer = known.iter().find(|((o, a), _)| o == op && a == args);
            let answer = &answer.expect("Node did not ask this").1;
            if answer["away"] == true {
                return Says::Down;
            }
            Says::Ok(answer["json"].clone(), Some(0))
        });
        let hidden = HiddenCtx {
            source: &provider,
            db: x.db,
            now,
        };
        end_hidden(&hidden, &set_of(&step["compared"]), &set_of(&step["all"])).await?;
        assert_eq!(*locked(&provider.asked), questions);
        Ok(())
    }

    /// One recorded step, and what it answers.
    async fn take(x: &Run<'_, Stand>, zone: &Zone, step: &Value) -> Result<Option<Value>, Trouble> {
        match step["do"].as_str().unwrap() {
            "new_titles" => {
                let count = new_titles(x).await;
                assert_eq!((count.odd, count.failed), (0, 0), "{count:?}");
            }
            "pass" => {
                let done = whole_pass(x, step["backdrops"] == true).await;
                assert_eq!(done.titles.odd, 0);
                assert!(done.shown.is_some() && done.categories.is_some());
            }
            "local" => return take_local(x, step).await.map(Some),
            "dates" => {
                let now = x.web.now_ms();
                let done = x.with_db(|c| provider_dates(c, zone, now))?;
                let told = format!("{} titles read, {} dates changed", done.read, done.changed);
                return Ok(Some(json!(told)));
            }
            "episodes" => return take_episodes(x, zone, step).await.map(Some),
            "hidden" => take_hidden(x, step).await?,
            "restart" | "wait" => {}
            other => panic!("{other}"),
        }
        Ok(None)
    }

    #[tokio::test]
    async fn passes_ask_and_store_what_node_does() {
        let data =
            std::fs::read_to_string(portalcast_base::testing::cases().join("enrich-run.json"))
                .unwrap();
        let data: Value = serde_json::from_str(&data).unwrap();
        let rules = Rules::new(None);
        let zone = Zone::from_changes(19_800, &[]);
        let (mut steps, mut questions) = (0, 0);
        for scenario in data["scenarios"].as_array().unwrap() {
            let conn = database(&scenario["before"]);
            fill(&conn, &json!({ "genres": scenario["genres"] }));
            put_lists(&conn, &scenario["lists"]);
            let db = Mutex::new(conn);
            let file = scenario["imdb"].as_str().map(Index::new);
            let index = file
                .as_ref()
                .map(|f| Mutex::new(ImdbIndex::open(&f.0).unwrap().unwrap()));
            let settings = &scenario["settings"];
            let mut node = tables_of(&scenario["before"]);
            for (i, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
                let label = format!("{}, step {i} ({})", scenario["name"], step["do"]);
                let all = step["asks"].as_array().unwrap().iter();
                let outside: Vec<Value> = all.filter(|a| a["at"].is_u64()).cloned().collect();
                // Without a key Node asks nothing, and neither side has an answer.
                let other = (settings["key"] == false).then(|| json!({ "away": true }));
                let mut web = Stand::new(step["now"].as_u64().unwrap(), &outside, other);
                web.omdb_keys = settings["omdb"].as_u64().unwrap() as usize;
                let x = Run {
                    imdb: index.as_ref(),
                    is_tvmaze_on: settings["tvmaze"] == true,
                    omdb_a_key: settings["omdbLimit"].as_u64().unwrap(),
                    ..run(&web, &db, &rules)
                };
                let answer = take(&x, &zone, step).await;
                let answer = answer.unwrap_or_else(|e| panic!("{label}: {e}"));
                assert_eq!(answer.as_ref(), step.get("answer"), "{label}");
                if settings["key"] == true {
                    let want: Vec<(u64, String)> = outside
                        .iter()
                        .map(|a| (a["at"].as_u64().unwrap(), question(a)))
                        .collect();
                    assert_eq!(*locked(&web.asked), want, "{label}");
                }
                node.extend(tables_of(&step["after"]));
                compare(&label, &node, &dump(&locked(&db)));
                steps += 1;
                questions += outside.len();
            }
        }
        assert!(steps >= 39 && questions >= 120, "{steps}, {questions}");
    }

    // ── nobody answers ─────────────────────────────────────────────────────────

    fn title(id: &str, more: Value) -> Value {
        let kind = id.split('_').next().unwrap();
        let mut row = json!({
            "id": id, "type": kind, "name": id, "year": "2019", "source": "none", "groupKey": format!("g:{id}"),
            "trimmedName": id, "portalCategoryId": "1", "isRepresentative": 1, "enrichedAt": sequelize_date(NOW - DAY_MS),
        });
        let more = more.as_object().unwrap().clone();
        row.as_object_mut().unwrap().extend(more);
        row
    }

    fn catalog() -> Connection {
        let matched = json!({ "tmdbId": 5, "source": "tmdb", "poster": "p", "overview": "o", "imdbId": "tt5", "imdbRating": 7, "imdbVotes": 9 });
        let open = json!({ "enrichedAt": null, "overview": "The portal's." });
        let open_again = json!({ "enrichedAt": null, "tmdbId": 6, "source": "tmdb" });
        let conn = database(&json!({
            "genres": [{ "id": "1_movie_1", "type": "movie", "profileId": 1 }, { "id": "1_series_1", "type": "series", "profileId": 1 }],
            "content_meta": [title("movie_1", matched), title("movie_2", open), title("series_3", json!({})), title("series_4", open_again)],
        }));
        put_lists(
            &conn,
            &json!({
                "vod_streams_1": [{ "stream_id": 1, "name": "One" }, { "stream_id": 2, "name": "Two" }],
                "series_list_1": [{ "series_id": 3, "name": "Three" }, { "series_id": 4, "name": "Four" }],
            }),
        );
        conn
    }

    #[tokio::test]
    async fn with_every_source_away_no_row_changes() {
        let rules = Rules::new(None);
        let db = Mutex::new(catalog());
        let before = dump(&locked(&db));
        let ratings = [json!({ "to": "ratings", "ask": "file", "away": true })];
        for (omdb_keys, other) in [
            (2, json!({ "away": true })),
            (2, json!({ "status": 401 })),
            (2, json!({ "status": 429 })),
            (2, json!({ "status": 500 })),
            // Successes that say nothing.
            (2, json!({ "json": null })),
            (2, json!({ "json": { "success": false } })),
        ] {
            let mut web = Stand::new(NOW, &ratings, Some(other.clone()));
            web.omdb_keys = omdb_keys;
            whole_pass(&run(&web, &db, &rules), true).await;
            assert_eq!(dump(&locked(&db)), before, "{other}");
        }
    }

    #[tokio::test]
    async fn a_category_is_enriched_in_its_turn() {
        let rules = Rules::new(None);
        let db = Mutex::new(catalog());
        let web = Stand::new(NOW, &[], Some(json!({ "status": 404 })));
        let x = run(&web, &db, &rules);
        let has_begun = || !web.asked().is_empty();
        // The database is free for whoever reads it.
        let viewer = async { assert!(db.try_lock().is_ok()) };
        heavy_turn::waits_its_turn(new_titles(&x), has_begun, viewer).await;
    }

    #[tokio::test]
    async fn a_pass_with_nothing_new_changes_nothing() {
        let rules = Rules::new(None);
        let db = Mutex::new(catalog());
        let nobody_knows = Some(json!({ "status": 404 }));
        // A search that finds nothing is an empty list.
        let nothing = json!({ "results": [] });
        let searches = ["movie?query=Two", "tv?query=Four"].map(|q| {
            json!({ "to": "tmdb", "ask": format!("/search/{q}&language=en-US"), "json": nothing })
        });
        // The second pass asks TVmaze for what TMDB did not know in the first.
        for (day, stored) in [(0, 2), (1, 0)] {
            let web = Stand::new(NOW + day * DAY_MS, &searches, nobody_knows.clone());
            let done = whole_pass(&run(&web, &db, &rules), false).await;
            assert_eq!(done.titles.stored, stored);
        }
        let before = dump(&locked(&db));
        let web = Stand::new(NOW + 2 * DAY_MS, &[], nobody_knows);
        let done = whole_pass(&run(&web, &db, &rules), false).await;
        assert_eq!(dump(&locked(&db)), before);
        assert_eq!((done.titles.looked, done.shown), (0, Some(0)));
        assert_eq!(web.asked(), ["ratings file"]);
    }

    #[tokio::test]
    async fn ratings_read_with_a_clock_that_was_ahead_are_read_again() {
        let rules = Rules::new(None);
        for (read_at, is_due) in [(NOW + 90 * DAY_MS, true), (NOW - 3_600_000, false)] {
            let conn = catalog();
            let at = read_at.to_string();
            set_config(&conn, "imdb_ratings_synced_at", &at, read_at).unwrap();
            let db = Mutex::new(conn);
            let web = Stand::new(NOW, &[], Some(json!({ "status": 404 })));
            whole_pass(&run(&web, &db, &rules), false).await;
            let asked = web.asked().iter().any(|asked| asked == "ratings file");
            assert_eq!(asked, is_due, "{read_at}");
        }
    }

    #[tokio::test]
    async fn tvmaze_away_is_not_a_series_it_does_not_know() {
        let rules = Rules::new(None);
        let bay = |n: u32| {
            let name = format!("Zorblat Bay {n}x");
            title(&format!("series_{n}"), json!({ "name": name }))
        };
        let many: Vec<Value> = (1..=14).map(bay).collect();
        let db = Mutex::new(database(&json!({ "content_meta": many })));
        let before = dump(&locked(&db));
        let web = Stand::away(NOW);
        let done = enrich_sources::tvmaze(&run(&web, &db, &rules)).await;
        assert!(done.unwrap().stopped);
        assert_eq!(web.asked().len(), NO_ANSWER_LIMIT as usize);
        assert_eq!(dump(&locked(&db)), before);
        // The show is there, but not its cast: asked again next time.
        let show = json!([{ "show": { "id": 7, "name": "Zorblat Bay 1x", "summary": "S" } }]);
        let found =
            [json!({ "to": "tvmaze", "ask": "/search/shows?q=Zorblat%20Bay%201x", "json": show })];
        let web = Stand::new(NOW, &found, Some(json!({ "status": 500 })));
        let done = enrich_sources::tvmaze(&run(&web, &db, &rules)).await;
        assert!(done.is_ok());
        assert_eq!(dump(&locked(&db)), before);
    }

    #[tokio::test]
    async fn a_stopped_pass_asks_nothing_and_an_answer_starts_the_count_again() {
        let web = Stand::away(NOW);
        let mut asks = Asks::new("test");
        for _ in 1..NO_ANSWER_LIMIT {
            asks.missed(&web).await;
        }
        asks.answered();
        for _ in 1..NO_ANSWER_LIMIT {
            asks.missed(&web).await;
        }
        assert!(!asks.is_stopped() && web.asked().is_empty());
        asks.missed(&web).await;
        asks.missed(&web).await;
        assert!(asks.is_stopped());
        assert_eq!(web.asked(), ["tmdb /configuration"]);
        // TMDB answers: these titles alone were refused. A 404 here is not TMDB's.
        for (answer, stopped) in [
            (json!({ "json": {} }), false),
            (json!({ "status": 404 }), true),
        ] {
            let web = Stand::new(NOW, &[], Some(answer));
            let mut asks = Asks::new("test");
            for _ in 0..NO_ANSWER_LIMIT {
                asks.missed(&web).await;
            }
            assert_eq!(asks.is_stopped(), stopped);
        }
    }

    #[tokio::test]
    async fn the_pauses_without_an_answer_grow_until_it_is_known_that_tmdb_is_there() {
        let web = Stand::away(NOW);
        let mut asks = Asks::new("test");
        for _ in 0..NO_ANSWER_LIMIT {
            asks.missed(&web).await;
        }
        let rested = std::mem::take(&mut *locked(&web.rested));
        assert_eq!(rested[..4], [350, 700, 1400, 2800]);
        assert_eq!(rested.last(), Some(&LONGEST_REST_MS));
        assert!(
            (25_000..35_000).contains(&rested.iter().sum::<u64>()),
            "{rested:?}"
        );
        // Refused one by one: many of them do not take hours.
        let web = Stand::new(NOW, &[], Some(json!({ "json": {} })));
        let mut asks = Asks::new("test");
        for _ in 0..2 * NO_ANSWER_LIMIT {
            asks.missed(&web).await;
        }
        let rested = locked(&web.rested).split_off(NO_ANSWER_LIMIT as usize - 1);
        assert_eq!(rested, [THROTTLE_MS; NO_ANSWER_LIMIT as usize + 1]);
    }

    #[tokio::test]
    async fn what_a_pass_left_open_is_asked_for_again_without_the_other_sources() {
        let rules = Rules::new(None);
        let db = Mutex::new(catalog());
        let mut web = Stand::away(NOW);
        web.omdb_keys = 1;
        let count = open_titles(&run(&web, &db, &rules)).await;
        assert_eq!((count.open, count.is_stopped), (2, false));
        assert_eq!(*locked(&web.rested), [350, 700]);
        assert!(
            web.asked()
                .iter()
                .all(|asked| asked.starts_with("tmdb /search/"))
        );
        let nothing = json!({ "json": { "results": [] } });
        let web = Stand::new(NOW, &[], Some(nothing));
        let count = open_titles(&run(&web, &db, &rules)).await;
        assert_eq!((count.stored, count.open), (2, 0));
    }

    #[test]
    fn episodes_in_a_list_of_seasons_are_counted_as_those_by_number() {
        let episodes = json!([{ "id": "1" }, { "id": "2" }]);
        for info in [
            json!({ "episodes": [episodes, episodes] }),
            json!({ "episodes": { "0": episodes, "1": episodes } }),
        ] {
            assert_eq!(episode_summary(&info, &Zone::utc(), NOW), (4, 0), "{info}");
        }
        assert_eq!(episode_summary(&json!({}), &Zone::utc(), NOW), (0, 0));
    }

    #[tokio::test]
    async fn series_that_never_answer_do_not_keep_the_others_from_being_read() {
        let rules = Rules::new(None);
        let watched = |n: u64| {
            let at = sequelize_date(NOW - n * 60_000);
            json!({
                "userId": 1, "profileId": 1, "mediaId": format!("series_{n}"), "progress": 1, "meta": "{\"type\":\"series\"}",
                "createdAt": at, "updatedAt": at,
            })
        };
        let conn = database(&json!({
            "genres": [{ "id": "1_series_1", "type": "series", "profileId": 1 }],
            "user_progress": (1..=6).map(watched).collect::<Vec<_>>(),
        }));
        let list: Vec<Value> = (1..=6)
            .map(|n| json!({ "series_id": n, "name": format!("Show {n}") }))
            .collect();
        put_lists(&conn, &json!({ "series_list_1": list }));
        let db = Mutex::new(conn);
        let info = json!({ "episodes": { "1": [{ "id": "1" }] } });
        // The four watched last cannot be read.
        let shows = Shows {
            infos: json!({ "1": null, "2": null, "3": null, "4": null, "5": info, "6": info }),
            asked: Mutex::default(),
        };
        let failed = Mutex::default();
        for (run_no, asked, checked) in [
            (0, vec!["1", "2", "3"], 0),
            (1, vec!["4", "5", "6", "1", "2", "3"], 2),
            // Those that were read wait for their day.
            (2, vec!["1", "2", "3"], 0),
            // The one that failed longest ago is first.
            (3, vec!["4", "1", "2"], 0),
        ] {
            let web = Stand::new(NOW + run_no * 6 * 3_600_000, &[], None);
            let x = run(&web, &db, &rules);
            let done = new_episodes(&x, &shows, &Zone::utc(), &failed).await;
            assert_eq!(done.unwrap().checked, checked, "{run_no}");
            assert_eq!(
                std::mem::take(&mut *locked(&shows.asked)),
                asked,
                "{run_no}"
            );
        }
        // The clock was ahead: what was looked at then is due.
        let web = Stand::new(NOW - DAY_MS, &[], None);
        let done = new_episodes(&run(&web, &db, &rules), &shows, &Zone::utc(), &failed).await;
        assert_eq!(done.unwrap().checked, 2);
    }

    // ── library titles ─────────────────────────────────────────────────────────

    fn local(name: &str, tmdb_id: Option<i64>) -> LocalTitle<'_> {
        LocalTitle {
            id: "movie_L1",
            kind: Kind::Movie,
            name,
            year: None,
            tmdb_id,
        }
    }

    #[tokio::test]
    async fn a_pinned_id_is_never_searched_by_name() {
        let rules = Rules::new(None);
        // Kept from before details were: Node would search by name here.
        let older = json!({ "tmdbId": 5, "imdbId": null, "genres": [] }).to_string();
        for other in [json!({ "away": true }), json!({ "status": 404 })] {
            let kept = json!([{ "key": "tmdb_local_movie_L1_5", "value": older, "expiresAt": sequelize_date(NOW) }]);
            let db = Mutex::new(database(&json!({ "kept": kept })));
            let web = Stand::new(NOW, &[], Some(other));
            let done = local_title(&run(&web, &db, &rules), &local("Glass Orchard", Some(5))).await;
            assert!(matches!(done, Ok(None)), "{done:?}");
            let asked = web.asked();
            assert!(asked.len() == 1 && asked[0].starts_with("tmdb /movie/5?"));
        }
    }

    /// One film on the list, "Glass Orchard".
    fn one_film(tables: Value) -> Connection {
        let conn = database(&tables);
        let genres = json!([{ "id": "1_movie_1", "type": "movie", "profileId": 1 }]);
        fill(&conn, &json!({ "genres": genres }));
        let list = json!({ "vod_streams_1": [{ "stream_id": 5, "name": "Glass Orchard" }] });
        put_lists(&conn, &list);
        conn
    }

    fn kept_row(value: &str) -> Value {
        json!([{ "key": "tmdb_movie_5", "value": value, "expiresAt": sequelize_date(NOW) }])
    }

    #[tokio::test]
    async fn a_404_on_a_search_is_no_answer_and_on_the_admins_id_waits_a_day() {
        let rules = Rules::new(None);
        // (open, odd), and what a second pass asks
        for (pin, counted, again) in [(None, (1, 0), 1), (Some(77), (0, 1), 0)] {
            let row = title(
                "movie_5",
                json!({ "enrichedAt": null, "tmdbIdLocked": pin }),
            );
            let db = Mutex::new(one_film(json!({ "content_meta": [row] })));
            let web = Stand::new(NOW, &[], Some(json!({ "status": 404 })));
            let count = new_titles(&run(&web, &db, &rules)).await;
            assert_eq!((count.open, count.odd), counted, "{count:?}");
            let after = dump(&locked(&db));
            assert!(after["kept"].iter().all(|k| k["key"] != "tmdb_movie_5"));
            assert!(!after["content_meta"][0].contains_key("enrichedAt"));
            let web = Stand::new(NOW, &[], Some(json!({ "status": 404 })));
            new_titles(&run(&web, &db, &rules)).await;
            assert_eq!(web.asked().len(), again);
        }
    }

    #[tokio::test]
    async fn an_unreadable_kept_answer_is_asked_for_again() {
        let rules = Rules::new(None);
        let unread = json!({ "originalLanguage": 5, "releaseYear": 5, "rating": 5, "imdbId": 5, "details": 5 });
        for text in ["5", "\"x\"", &unread.to_string()] {
            let db = Mutex::new(one_film(json!({ "kept": kept_row(text) })));
            let web = Stand::new(NOW, &[], Some(json!({ "json": { "results": [] } })));
            let count = new_titles(&run(&web, &db, &rules)).await;
            assert_eq!((count.stored, web.asked().len()), (1, 1), "{text}");
            assert_eq!(dump(&locked(&db))["kept"][0]["value"], NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn a_kept_answer_for_another_id_than_the_pin_is_none() {
        let rules = Rules::new(None);
        let other = json!({
            "poster": null, "overview": null, "rating": null, "imdbId": null, "cast": null, "director": null, "tmdbId": 5,
            "genres": [], "originalLanguage": null, "countries": [], "keywordIds": [], "releaseYear": null, "details": null,
        });
        for text in [other.to_string(), NOT_FOUND.to_string()] {
            for (pin, asked) in [(5, usize::from(text == NOT_FOUND)), (77, 1)] {
                let row = title(
                    "movie_5",
                    json!({ "enrichedAt": null, "tmdbIdLocked": pin }),
                );
                let tables = json!({ "content_meta": [row], "kept": kept_row(&text) });
                let db = Mutex::new(one_film(tables));
                let web = Stand::away(NOW);
                new_titles(&run(&web, &db, &rules)).await;
                assert_eq!(web.asked().len(), asked, "{pin}: {text}");
                assert_eq!(dump(&locked(&db))["kept"][0]["value"], text.as_str());
            }
        }
    }

    #[test]
    fn an_answer_is_not_kept_over_a_pin_made_meanwhile() {
        let rules = Rules::new(None);
        for (asked_with, now_pinned, counts) in [
            (None, None, true),
            (None, Some(77), false),
            (Some(77), Some(77), true),
            (Some(77), Some(78), false),
            (Some(77), None, false),
        ] {
            let row = title(
                "movie_5",
                json!({ "enrichedAt": null, "tmdbIdLocked": now_pinned }),
            );
            let tables = json!({ "content_meta": [row], "kept": kept_row("\"the admin's\"") });
            let db = Mutex::new(one_film(tables));
            let web = Stand::away(NOW);
            let x = run(&web, &db, &rules);
            let facts = TitleFacts {
                id: "movie_5",
                kind: Kind::Movie,
                kept_as: "tmdb_movie_5",
                name: "Glass Orchard",
                year: "",
                genres: &[],
                countries: &[],
                poster: None,
                overview: None,
                people: None,
                pinned: asked_with,
            };
            let label = format!("{asked_with:?}, {now_pinned:?}");
            assert_eq!(x.keep(&facts, &Match::None).unwrap(), counts, "{label}");
            let kept = &dump(&locked(&db))["kept"][0]["value"];
            assert_eq!(kept == NOT_FOUND, counts, "{label}");
        }
    }

    #[test]
    fn a_title_pinned_before_it_is_stored_keeps_the_admins_match() {
        let rules = Rules::new(None);
        let answer = |id: i64| {
            json!({
                "poster": null, "overview": null, "rating": null, "imdbId": null, "cast": null, "director": null, "tmdbId": id,
                "genres": [], "originalLanguage": null, "countries": [], "keywordIds": [], "releaseYear": null, "details": null,
            })
            .to_string()
        };
        // Kept: the pass's own answer (5), written over the admin's (77), or the admin's still.
        for (kept_id, left) in [(5, 0), (77, 1)] {
            let row = title(
                "movie_5",
                json!({ "tmdbId": 77, "tmdbIdLocked": 77, "source": "tmdb" }),
            );
            let tables = json!({ "content_meta": [row], "kept": kept_row(&answer(kept_id)) });
            let db = Mutex::new(one_film(tables));
            let before = dump(&locked(&db));
            let web = Stand::away(NOW);
            let Some(Kept::Found(meta, _)) = read_kept(&answer(5)) else {
                panic!("not read");
            };
            let found = tmdb_meta::resolve(Some(&meta), "", &[], &[], None, None);
            let title = Title {
                id: "movie_5",
                kind: Kind::Movie,
                name: "Glass Orchard",
                category: "1",
                found: &found,
            };
            assert!(!run(&web, &db, &rules).store(&title, 0).unwrap());
            let after = dump(&locked(&db));
            assert_eq!(after["content_meta"], before["content_meta"]);
            assert_eq!(after["kept"].len(), left, "{kept_id}");
        }
    }

    /// The daily comparison hides titles while a pass runs.
    #[test]
    fn what_was_found_for_a_title_hidden_meanwhile_is_not_asked_for_again() {
        let rules = Rules::new(None);
        let answer = json!({
            "poster": null, "overview": null, "rating": null, "imdbId": null, "cast": null, "director": null, "tmdbId": 5,
            "genres": [], "originalLanguage": null, "countries": [], "keywordIds": [], "releaseYear": null, "details": null,
        })
        .to_string();
        // Hidden with another match of the admin's, the answer is not the title's.
        for (pin, left) in [(None, 1), (Some(77), 0)] {
            let mut config =
                vec![json!({ "key": "hidden_at:movie_5", "value": (NOW + 1).to_string() })];
            if let Some(pin) = pin {
                let work = json!({ "artLocked": null, "tmdbIdLocked": pin, "poster": null, "backdrop": null, "backdropHd": null, "logo": null });
                config.push(json!({ "key": "kept_title:movie_5", "value": work.to_string() }));
            }
            let tables = json!({ "system_config": config, "kept": kept_row(&answer) });
            let db = Mutex::new(one_film(tables));
            let web = Stand::away(NOW);
            let Some(Kept::Found(meta, _)) = read_kept(&answer) else {
                panic!("not read");
            };
            let found = tmdb_meta::resolve(Some(&meta), "", &[], &[], None, None);
            let title = Title {
                id: "movie_5",
                kind: Kind::Movie,
                name: "Glass Orchard",
                category: "1",
                found: &found,
            };
            assert!(!run(&web, &db, &rules).store(&title, NOW).unwrap());
            let after = dump(&locked(&db));
            assert!(after["content_meta"].is_empty(), "{pin:?}: it stays hidden");
            assert_eq!(after["kept"].len(), left, "{pin:?}");
        }
    }

    #[tokio::test]
    async fn only_an_answer_about_the_title_counts_for_omdb() {
        let rules = Rules::new(None);
        let film = |n: u32| {
            let about = json!({ "imdbId": format!("tt{n}"), "year": format!("{}", 2030 - n) });
            title(&format!("movie_{n}"), about)
        };
        let films: Vec<Value> = (1..=12).map(film).collect();
        let says = |id: &str, json: Value| json!({ "to": "omdb", "ask": format!("key 1 {id}"), "json": json });
        let no = |error: &str| json!({ "Response": "False", "Error": error });
        let good = json!({ "Response": "True", "Metascore": "50" });
        let checked = |db: &Mutex<Connection>| -> Vec<String> {
            let sql =
                "SELECT imdbId FROM content_meta WHERE omdbCheckedAt IS NOT NULL ORDER BY imdbId";
            let c = locked(db);
            let mut read = c.prepare(sql).unwrap();
            let ids = read.query_map([], |r| r.get(0)).unwrap();
            ids.collect::<Result<_, _>>().unwrap()
        };
        let trouble = || json!({ "json": no("Error getting data.") });
        // What OMDb does not have is an answer. Ten without one, and OMDb is asked for a title it has.
        let db = Mutex::new(database(&json!({ "content_meta": films })));
        let known = says("tt0111161", good.clone());
        let last = says("tt12", good);
        let first = says("tt1", no("Movie not found!"));
        let mut web = Stand::new(NOW, &[first, known, last], Some(trouble()));
        web.omdb_keys = 1;
        let done = enrich_sources::omdb(&run(&web, &db, &rules)).await.unwrap();
        assert_eq!((done.looked, done.answered, done.stopped), (12, 2, false));
        assert_eq!(checked(&db), ["tt1", "tt12"]);
        // OMDb is out of order, whatever it sends: the pass ends, and nothing is marked.
        for text in [
            trouble(),
            json!({ "unreadable": true }),
            json!({ "json": [] }),
            json!({ "json": {} }),
        ] {
            let db = Mutex::new(database(&json!({ "content_meta": films })));
            let mut web = Stand::new(NOW, &[], Some(text.clone()));
            web.omdb_keys = 1;
            let done = enrich_sources::omdb(&run(&web, &db, &rules)).await.unwrap();
            assert!(done.stopped, "{text}");
            assert_eq!(web.asked().len(), 11, "{text}");
            assert!(checked(&db).is_empty(), "{text}");
        }
        // Nobody there.
        let db = Mutex::new(database(&json!({ "content_meta": films })));
        let mut web = Stand::away(NOW);
        web.omdb_keys = 1;
        let done = enrich_sources::omdb(&run(&web, &db, &rules)).await.unwrap();
        assert!(done.stopped && web.asked().len() == 5 && checked(&db).is_empty());
        // Gone for a moment: the rest of the day's titles are asked for all the same.
        let gone = |n: u32| json!({ "to": "omdb", "ask": format!("key 1 tt{n}"), "away": true });
        let has = json!({ "json": { "Response": "True", "Metascore": "50" } });
        let mut web = Stand::new(NOW, &[1, 2, 3, 4, 6].map(gone), Some(has));
        web.omdb_keys = 1;
        let done = enrich_sources::omdb(&run(&web, &db, &rules)).await.unwrap();
        assert_eq!((done.answered, done.stopped), (7, false));
        assert_eq!(*locked(&web.rested), [800, 3200, 12_800, 51_200, 800]);
    }

    /// The provider gives the number of a film that went to another one.
    #[tokio::test]
    async fn another_title_under_an_old_id_does_not_get_the_old_answer() {
        let rules = Rules::new(None);
        let answer = json!({
            "poster": null, "overview": null, "rating": null, "imdbId": null, "cast": null, "director": null, "tmdbId": 5,
            "genres": [], "originalLanguage": null, "countries": [], "keywordIds": [], "releaseYear": "2001", "details": null,
        });
        // (what the film that went was called, its year, the admin's match, whether TMDB is asked by name)
        for (was, year, pin, is_asked) in [
            ("Glass Orchard 4K", "2001", None, false),
            ("Glass Orchard", "2002", None, false),
            ("Copper Moon", "2001", None, true),
            ("Glass Orchard", "1975", None, true),
            ("Copper Moon", "2001", Some(5), false),
        ] {
            let row = title(
                "movie_5",
                json!({ "name": was, "year": year, "tmdbId": 5, "tmdbIdLocked": pin, "source": "tmdb" }),
            );
            let tables = json!({ "content_meta": [row], "kept": kept_row(&answer.to_string()) });
            let mut conn = one_film(tables);
            let list = json!({ "vod_streams_1": [{ "stream_id": 5, "name": "Glass Orchard", "year": "2001" }] });
            put_lists(&conn, &list);
            title_store::hide(&mut conn, "movie_5", None, 0, NOW - 1).unwrap();
            let db = Mutex::new(conn);
            let web = Stand::new(NOW, &[], Some(json!({ "json": { "results": [] } })));
            new_titles(&run(&web, &db, &rules)).await;
            let label = format!("{was} {year} {pin:?}");
            assert_eq!(!web.asked().is_empty(), is_asked, "{label}");
            let after = dump(&locked(&db));
            let its = after["content_meta"][0]
                .get("tmdbId")
                .and_then(Value::as_i64);
            assert_eq!(its, (!is_asked).then_some(5), "{label}");
            let notes = after["system_config"].iter();
            assert!(
                notes
                    .clone()
                    .all(|r| !r["key"].as_str().unwrap().starts_with("title_was:")),
                "{label}"
            );
        }
    }

    #[tokio::test]
    async fn with_tmdb_away_only_the_same_name_keeps_the_old_details() {
        let rules = Rules::new(None);
        let answer = json!({
            "poster": null, "overview": "Old.", "rating": null, "imdbId": null, "cast": null, "director": null, "tmdbId": 5,
            "genres": [], "originalLanguage": null, "countries": [], "keywordIds": [], "releaseYear": "1975", "details": null,
        });
        for (was, is_kept) in [("Glass Orchard", true), ("Copper Moon", false)] {
            let row = title(
                "movie_5",
                json!({ "name": was, "year": "1975", "tmdbId": 5, "source": "tmdb" }),
            );
            let tables = json!({ "content_meta": [row], "kept": kept_row(&answer.to_string()) });
            let mut conn = one_film(tables);
            let list = json!({ "vod_streams_1": [{ "stream_id": 5, "name": "Glass Orchard", "year": "2001" }] });
            put_lists(&conn, &list);
            title_store::hide(&mut conn, "movie_5", None, 0, NOW - 1).unwrap();
            let db = Mutex::new(conn);
            // Two days without an answer: open, and asked for on both.
            for _ in 0..2 {
                let web = Stand::away(NOW);
                new_titles(&run(&web, &db, &rules)).await;
                assert_eq!(web.asked().len(), 1, "{was}");
                let after = dump(&locked(&db));
                let row = &after["content_meta"][0];
                assert_eq!(row.get("overview").is_some(), is_kept, "{was}");
                assert_eq!(row.get("tmdbId").is_some(), is_kept, "{was}");
                assert!(!row.contains_key("enrichedAt"), "{was}");
                assert_eq!(after["kept"].len(), usize::from(is_kept), "{was}");
                assert_eq!(after["system_config"].len(), usize::from(is_kept), "{was}");
            }
            let web = Stand::new(NOW, &[], Some(json!({ "json": { "results": [] } })));
            new_titles(&run(&web, &db, &rules)).await;
            let after = dump(&locked(&db));
            let row = &after["content_meta"][0];
            assert!(
                row.contains_key("enrichedAt") && !row.contains_key("overview"),
                "{was}"
            );
            assert_eq!(after["kept"][0]["value"], NOT_FOUND, "{was}");
            assert!(after["system_config"].is_empty(), "{was}");
        }
    }

    #[tokio::test]
    async fn a_title_with_an_odd_answer_is_listed_and_asked_for_once_a_day() {
        let rules = Rules::new(None);
        let conn = database(&json!({
            "genres": [{ "id": "1_movie_1", "type": "movie", "profileId": 1 }],
        }));
        let list = json!({ "vod_streams_1": [{ "stream_id": 5, "name": "Glass Orchard" }] });
        put_lists(&conn, &list);
        let db = Mutex::new(conn);
        // A title that is a list: nothing TMDB sends.
        let odd = json!({ "json": { "results": [{ "id": 7, "title": ["Glass Orchard"] }] } });
        for (at, asked) in [(0, 1), (3_600_000, 0), (DAY_MS + THROTTLE_MS, 1)] {
            let web = Stand::new(NOW + at, &[], Some(odd.clone()));
            let count = new_titles(&run(&web, &db, &rules)).await;
            assert_eq!((count.odd, count.stored, count.failed), (1, 0, 0), "{at}");
            assert_eq!(web.asked().len(), asked, "{at}");
            let titles = dump(&locked(&db));
            let row = &titles["content_meta"][0];
            assert_eq!(row["name"], "Glass Orchard");
            assert!(!row.contains_key("enrichedAt"), "still open");
        }
        let web = Stand::new(NOW, &[], Some(odd));
        let x = run(&web, &db, &rules);
        let done = local_title(&x, &local("Copper Moon", None)).await;
        assert!(matches!(done, Ok(None)), "{done:?}");
        assert_eq!(dump(&locked(&db))["content_meta"].len(), 2);
    }

    #[tokio::test]
    async fn a_title_that_is_back_is_asked_for_by_the_admins_id() {
        let rules = Rules::new(None);
        for is_open in [true, false] {
            let row = title("movie_5", json!({ "enrichedAt": null, "tmdbIdLocked": 77 }));
            let kept = json!({ "artLocked": null, "tmdbIdLocked": 77, "poster": null, "backdrop": null, "backdropHd": null, "logo": null });
            let conn = database(&if is_open {
                json!({ "content_meta": [row] })
            } else {
                json!({ "system_config": [{ "key": "kept_title:movie_5", "value": kept.to_string() }] })
            });
            fill(
                &conn,
                &json!({ "genres": [{ "id": "1_movie_1", "type": "movie", "profileId": 1 }] }),
            );
            let list = json!({ "vod_streams_1": [{ "stream_id": 5, "name": "Glass Orchard" }] });
            put_lists(&conn, &list);
            let db = Mutex::new(conn);
            let web = Stand::away(NOW);
            let count = new_titles(&run(&web, &db, &rules)).await;
            assert_eq!((count.open, count.failed), (1, 0));
            let asked = web.asked();
            assert!(asked.len() == 1 && asked[0].starts_with("tmdb /movie/77?"));
            let after = dump(&locked(&db));
            assert_eq!(after["content_meta"][0]["tmdbIdLocked"], 77);
            assert!(!after["content_meta"][0].contains_key("enrichedAt"));
        }
    }

    #[tokio::test]
    async fn without_a_key_a_library_title_is_still_renamed() {
        let rules = Rules::new(None);
        let row = title(
            "movie_L1",
            json!({ "name": "Old Name", "trimmedName": "Old Name", "portalCategoryId": "local", "poster": "p", "overview": "o" }),
        );
        let db = Mutex::new(database(&json!({ "content_meta": [row] })));
        let web = Stand::away(NOW);
        let x = run(&web, &db, &rules);
        let done = local_title(&x, &local("Glass Orchard", None)).await;
        assert!(matches!(done, Ok(None)), "{done:?}");
        let after = dump(&locked(&db));
        for (column, want) in [
            ("name", "Glass Orchard"),
            ("trimmedName", "Glass Orchard"),
            ("groupKey", "movie:glass orchard:"),
        ] {
            assert_eq!(after["content_meta"][0][column], want, "{column}");
        }
        let done = local_title(&x, &local("Glass Orchard", None)).await;
        assert!(matches!(done, Ok(None)), "{done:?}");
        assert_eq!(dump(&locked(&db)), after);
        // With a match it is left whole.
        locked(&db)
            .execute("UPDATE content_meta SET tmdbId = 5", [])
            .unwrap();
        let done = local_title(&x, &local("Another", None)).await;
        assert!(matches!(done, Err(Trouble::NoAnswer)), "{done:?}");
    }

    // ── kept answers ───────────────────────────────────────────────────────────

    fn age_of(text: &str) -> &'static str {
        match read_kept(text) {
            None => "odd",
            Some(Kept::Nothing) => "nothing",
            Some(Kept::None) => "none",
            Some(Kept::Older) => "older",
            Some(Kept::Found(_, true)) => "found",
            Some(Kept::Found(_, false)) => "found without details",
        }
    }

    #[test]
    fn kept_answers_of_every_age_are_read() {
        for (text, want) in [
            ("", "nothing"),
            ("null", "nothing"),
            ("{", "nothing"),
            ("5", "odd"),
            (NOT_FOUND, "none"),
            ("{\"tmdbId\":5}", "older"),
        ] {
            assert_eq!(age_of(text), want, "{text}");
        }
        let mut meta = json!({
            "poster": null, "backdrop": null, "backdropHd": null, "overview": null, "rating": 7.4, "ratingCount": 8, "imdbId": null,
            "cast": null, "director": "D \"Q\"", "trailerKey": null, "tmdbId": 5, "genres": ["Drama"], "originalLanguage": null,
            "countries": [], "keywordIds": [1, 2], "releaseYear": "2019", "details": null,
        });
        assert_eq!(age_of(&meta.to_string()), "found without details");
        meta["details"] = json!({ "runtime": 61.5, "studios": [], "people": [{ "kind": "cast", "name": "A", "order": 0 }] });
        let Some(Kept::Found(read, true)) = read_kept(&meta.to_string()) else {
            panic!("not read");
        };
        let Some(Kept::Found(again, true)) = read_kept(&kept_text(&read)) else {
            panic!("not read again");
        };
        assert_eq!(read, again);
        meta["genres"] = json!([5]);
        assert_eq!(age_of(&meta.to_string()), "odd");
        meta["genres"] = json!([]);
        meta.as_object_mut().unwrap().remove("cast");
        assert_eq!(age_of(&meta.to_string()), "odd");
    }

    // ── dates and episodes ─────────────────────────────────────────────────────

    #[test]
    fn a_date_is_read_in_the_servers_time_or_not_at_all() {
        let zone = Zone::from_changes(19_800, &[]);
        let day = 1_746_057_600; // 2025-05-01 in UTC
        for (text, want) in [
            ("2025-05-01", Some(day)),
            ("2025-05-01 10:00:00", Some(day + 36_000 - 19_800)),
            ("2025-05-01T10:00", Some(day + 36_000 - 19_800)),
            ("2025-05-01 10:00:00Z", Some(day + 36_000)),
            ("2025-05-01T10:00:00.000000Z", Some(day + 36_000)),
            ("2025-05-01 10:00:00 +00:00", Some(day + 36_000)),
            ("2025-05-01T10:00:00-02:30", Some(day + 36_000 + 9_000)),
            ("1746057600", Some(day)),
            ("1746057600000", Some(day)),
            ("0", None),
            ("0000-00-00 00:00:00", None),
            ("2025-13-01", None),
            ("2025-02-30", None),
            ("2025-05-01 24:00:00", None),
            ("2025-05-01 10", None),
            ("2025-05-01x10:00", None),
            ("1999-12-31", None),
            ("2099-01-01", None),
            ("soon", None),
            ("", None),
        ] {
            assert_eq!(provider_seconds(&json!(text), &zone, NOW), want, "{text}");
        }
        assert_eq!(provider_seconds(&json!([5]), &zone, NOW), None);
    }

    #[test]
    fn a_series_is_new_only_when_it_grew() {
        let seconds = |ms: u64| (ms / 1000) as i64;
        let before = Some(Look {
            n: 10,
            at: NOW - DAY_MS,
        });
        let recent = seconds(NOW - DAY_MS / 4);
        let old = seconds(NOW - 200 * DAY_MS);
        for (before, n, newest, want) in [
            (None, 10, 0, None),
            (None, 10, old, Some(old)),
            (before, 10, 0, None),
            (before, 11, 0, Some(seconds(NOW))),
            (before, 11, recent, Some(recent)),
            // Every episode has its season's date.
            (before, 11, old, Some(seconds(NOW))),
        ] {
            assert_eq!(
                new_episodes_at(before, n, newest, NOW),
                want,
                "{n}, {newest}"
            );
        }
    }

    #[test]
    fn a_history_row_names_its_series() {
        for (media_id, meta, want) in [
            (
                "3206331",
                r#"{"type":"series","mediaId":"569231"}"#,
                vec![569_231, 3_206_331],
            ),
            (
                "567747",
                r#"{"type":"series","mediaId":"567747","catalogId":"series_100"}"#,
                vec![100, 567_747],
            ),
            (
                "77",
                r#"{"type":"series","catalogId":"series_L18"}"#,
                vec![77],
            ),
            ("abc", r#"{"type":"series"}"#, vec![]),
            ("5", r#"{"type":"movie","catalogId":"series_5"}"#, vec![]),
            ("5", "null", vec![]),
        ] {
            assert_eq!(series_candidates(media_id, Some(meta)), want, "{meta}");
        }
    }

    // ── progress of hidden titles ──────────────────────────────────────────────

    fn hidden_title(days: u64) -> Mutex<Connection> {
        hidden_title_at(NOW - days * DAY_MS)
    }

    fn hidden_title_at(at: u64) -> Mutex<Connection> {
        let note = json!({ "movie_5": { "category": "1", "at": at } });
        let row = |user: u64| json!({ "userId": user, "profileId": 1, "mediaId": "movie_5", "progress": 0.5 });
        Mutex::new(database(&json!({
            "system_config": [{ "key": HIDDEN_KEY, "value": note.to_string() }],
            "user_progress": [row(1), row(2)],
        })))
    }

    fn progress_rows(db: &Mutex<Connection>) -> i64 {
        locked(db)
            .query_row("SELECT COUNT(*) FROM user_progress", [], |r| r.get(0))
            .unwrap()
    }

    async fn sweep(db: &Mutex<Connection>, provider: &Provider) -> Hidden {
        sweep_at(db, provider, NOW).await
    }

    async fn sweep_at(db: &Mutex<Connection>, provider: &Provider, now: u64) -> Hidden {
        let x = HiddenCtx {
            source: provider,
            db,
            now,
        };
        let one = HashSet::from(["1".to_string()]);
        end_hidden(&x, &one, &one).await.unwrap()
    }

    #[tokio::test]
    async fn progress_ends_only_on_a_clear_empty_answer_of_the_same_profile() {
        let empty = json!({ "js": { "data": [], "total_items": 0 } });
        let total = |n: Value| Says::Ok(json!({ "js": { "data": [], "total_items": n } }), Some(0));
        let no_total = Says::Ok(json!({ "js": { "data": [] } }), Some(0));
        for (case, says) in [
            ("down", Says::Down),
            ("failed", Says::Failed),
            ("paused", Says::Paused),
            ("switched meanwhile", Says::Switches),
            ("another profile", Says::Ok(empty.clone(), Some(1))),
            ("no profile named", Says::Ok(empty, None)),
            ("no list", given(Value::Null)),
            ("nothing", Says::Ok(Value::Null, Some(0))),
            ("titles counted, none shown", total(json!("3"))),
            ("no total", no_total),
            ("total null", total(Value::Null)),
            ("total empty", total(json!(""))),
            ("total false", total(json!(false))),
        ] {
            let db = hidden_title(8);
            let before = dump(&locked(&db));
            let provider = Provider::new(move |_, _| says.clone());
            assert_eq!(sweep(&db, &provider).await, Hidden::default(), "{case}");
            assert_eq!(locked(&provider.asked).len(), 1, "{case}");
            assert_eq!(dump(&locked(&db)), before, "{case}");
        }
        let provider = Provider::new(|_, _| given(json!([])));
        // Not yet 7 days: not even asked.
        let db = hidden_title(6);
        assert_eq!(sweep(&db, &provider).await, Hidden::default());
        // No profile at all.
        let db = hidden_title(8);
        provider.slot.store(NO_SLOT, Ordering::SeqCst);
        assert_eq!(sweep(&db, &provider).await, Hidden::default());
        assert!(locked(&provider.asked).is_empty());
        assert_eq!(progress_rows(&db), 2);
        // A clear answer.
        provider.slot.store(0, Ordering::SeqCst);
        let ended = Hidden {
            back: 0,
            ended: 1,
            rows: 2,
        };
        assert_eq!(sweep(&db, &provider).await, ended);
        assert_eq!(progress_rows(&db), 0);
    }

    /// Hidden while the clock was ahead: its week begins when that is seen, and is a whole one.
    #[tokio::test]
    async fn progress_of_a_title_hidden_with_a_clock_ahead_stays_a_week() {
        let db = hidden_title_at(NOW + DAY_MS);
        let provider = Provider::new(|_, _| given(json!([])));
        let noted_at = || {
            let text = get_config(&locked(&db), HIDDEN_KEY).unwrap().unwrap();
            let hidden: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(hidden["movie_5"]["category"], "1");
            hidden["movie_5"]["at"].as_u64().unwrap()
        };
        for now in [NOW, NOW + 7 * DAY_MS - 1] {
            assert_eq!(sweep_at(&db, &provider, now).await, Hidden::default());
            assert_eq!((noted_at(), progress_rows(&db)), (NOW, 2), "{now}");
        }
        assert!(locked(&provider.asked).is_empty());
        let done = sweep_at(&db, &provider, NOW + 7 * DAY_MS).await;
        assert_eq!((done.ended, done.rows), (1, 2));
        assert_eq!(progress_rows(&db), 0);
    }

    #[tokio::test]
    async fn a_title_back_while_the_provider_is_asked_keeps_its_progress() {
        let db = Arc::new(hidden_title(8));
        let shared = db.clone();
        let provider = Provider::new(move |_, _| {
            let list = r#"[{"stream_id":"5"}]"#;
            list_store::write(&locked(&shared), "vod_streams_1", list, NOW).unwrap();
            given(json!([]))
        });
        let back = Hidden {
            back: 1,
            ended: 0,
            rows: 0,
        };
        assert_eq!(sweep(&db, &provider).await, back);
        assert_eq!(progress_rows(&db), 2);
    }
}
