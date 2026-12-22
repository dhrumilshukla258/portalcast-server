//! What the provider no longer has (src/services/xtreamCache.ts catchupScan, cleanupGenres;
//! src/content/metaEnrichment.ts sweepStaleContent): a category's list compared with the provider's, a few
//! categories a day in turn, and categories that hold nothing taken off.
//!
//! **A title leaves a list only when the provider was read to the end without it**: every page answered, and as
//! many different titles came as the provider says there are. Then `Gone` is told of it, and only if that
//! succeeds is it taken out. What viewers have of it is not touched here (content-lifecycle).
//!
//! Differences from Node, on purpose:
//! - Node counts entries: with pages that overlap it reaches the total although a title was missed, and
//!   removes that one. Here different titles count. (It follows that nothing can be gone while the provider
//!   has more than the list: as many new ones as the difference come first. So that way only adds.)
//! - A total that is no number, or below one, compares nothing (Node: removes what page 1 does not show).
//! - A list that would lose more than half of its titles, and more than 50, loses them only when a second scan
//!   at least 20 hours later says so again: a provider that is being repaired gives short lists that look whole.
//! - A title whose removal failed elsewhere stays in the list until the next turn.
//! - The list is read again before it is written: what an open took out meanwhile does not come back.
//! - A scan that got no answer at all because the provider was away did not run: the turn is repeated.
//! - A category of series whose list was never made stays, whatever its films (Node: it goes off, also when
//!   its series could not be read yet). So does one whose list is there but cannot be read.

#![allow(dead_code)] // wired by the lead

use crate::list_source::{ListSource, NO_SLOT, Pace};
use crate::list_store::{Genre, drop_genre, genres, read};
use crate::list_warm::{
    Change, Ctx, Found, Id, Key, Kind, Known, Missed, Ran, Walk, change, has_episodes, known_of,
    log_missed, native_source, on_db, own_genres, put, stored,
};
use crate::time::sequelize_date;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::future::Future;

/// metaEnrichment.ts SWEEP_CATEGORIES_PER_RUN, THROTTLE_MS, SWEEP_CURSOR_KEY.
const PER_TURN: usize = 5;
const TURN_GAP_MS: u64 = 350;
const CURSOR: &str = "content_sweep_cursor";
/// Lists that shrank too much to believe it at once: `{"vod_streams_12": milliseconds}`.
const DOUBTS: &str = "content_sweep_doubts";
const MANY: usize = 50;
const DOUBTED_FOR_MS: u64 = 20 * 60 * 60 * 1000;

/// Told of every title the provider no longer has, before it leaves its list. No lock is held meanwhile.
pub trait Gone: Send + Sync {
    /// `id`: `movie_12` or `series_12`. An error: it stays in the list.
    fn gone(&self, id: String, category: String)
    -> impl Future<Output = Result<(), String>> + Send;
}

/// For the scan an admin starts by hand: only the lists change.
pub struct NobodyIsTold;

impl Gone for NobodyIsTold {
    async fn gone(&self, _id: String, _category: String) -> Result<(), String> {
        Ok(())
    }
}

/// How the scan's categories ended.
#[derive(Default)]
struct Tally {
    answered: usize,
    /// The provider could not be asked.
    away: usize,
    /// Titles that are in a stored list more than once: each can hide one that was missed, for the
    /// numbers then agree.
    repeated: usize,
}

/// catchupScan. `only`: these categories; None: all. `gap_ms`: after each. `ran` is false when another scan is
/// under way, the provider was away all the time, or the profile was switched before the end.
pub async fn catch_up<S: ListSource, P: Pace, G: Gone>(
    x: &Ctx<'_, S, P>,
    only: Option<&[String]>,
    gap_ms: u64,
    gone: &G,
) -> Ran {
    let slot = x.source.slot();
    let turn = x.turns.take("catch_up");
    let Some(_turn) = turn.filter(|_| slot != NO_SLOT) else {
        return Ran::default();
    };
    let start = on_db(x.db, move |c| {
        let films = genres(c, Kind::Films.genre(), None)?;
        let shows = genres(c, Kind::Shows.genre(), None)?;
        Ok((native_source(c, slot)?, films, shows))
    });
    let (is_native, films, mut shows) = match start.await {
        Ok(start) => start,
        Err(missed) => {
            log_missed("catch_up", None, &missed);
            return Ran::default();
        }
    };
    if !is_native {
        // Where series are among the films, a category in both is read once.
        let done: HashSet<&str> = films.iter().map(|genre| genre.id.as_str()).collect();
        shows.retain(|genre| !done.contains(genre.id.as_str()));
    }
    let films = own_genres(films, slot).map(|genre| (Kind::Films, genre));
    let shows = own_genres(shows, slot).map(|genre| (Kind::Shows, genre));

    let mut ran = Ran::began();
    let mut tally = Tally::default();
    for (kind, genre) in films.chain(shows) {
        if only.is_some_and(|only| !only.contains(&genre.id)) {
            continue;
        }
        let one = Category {
            x,
            slot,
            has_shows: !is_native || kind == Kind::Shows,
            has_films: !is_native || kind == Kind::Films,
            is_native: is_native && kind == Kind::Shows,
            kind,
            genre: &genre,
        };
        match one.compare(gone, &mut ran, &mut tally).await {
            Ok(()) => tally.answered += 1,
            Err(missed) => {
                log_missed("catch_up", Some(&genre.id), &missed);
                match missed {
                    Missed::Switched => {
                        ran.ran = false;
                        return ran;
                    }
                    Missed::Down | Missed::Paused => tally.away += 1,
                    _ => tally.answered += 1,
                }
            }
        }
        if gap_ms > 0 {
            x.pace.wait(gap_ms).await;
        }
    }
    ran.ran = tally.answered > 0 || tally.away == 0;
    crate::front::log(json!({
        "event": "lists_compared", "categories": tally.answered, "away": tally.away,
        "changed": ran.changed.len(), "repeated": tally.repeated,
    }));
    ran
}

struct Category<'a, S, P> {
    x: &'a Ctx<'a, S, P>,
    slot: u64,
    /// Which of the category's two lists this comparison is about.
    has_films: bool,
    has_shows: bool,
    /// Asked for as series; else as films, with series among them unless the portal keeps them apart.
    is_native: bool,
    /// The kind it is listed under.
    kind: Kind,
    genre: &'a Genre,
}

impl<S: ListSource, P: Pace> Category<'_, S, P> {
    /// reconcileMovieGenre, reconcileSeriesGenre.
    async fn compare<G: Gone>(
        &self,
        gone: &G,
        ran: &mut Ran,
        tally: &mut Tally,
    ) -> Result<(), Missed> {
        let id = self.genre.id.as_str();
        let mut walk = Walk::new(self.x, self.slot, self.is_native, id);
        let Some(first) = walk.next().await? else {
            return Ok(());
        };
        let total = first.page.total;
        if total.is_nan() || total < 1.0 {
            return Ok(());
        }
        let mut known = known_of(self.x, id).await?;
        if !self.has_films {
            known.films = None;
        }
        if !self.has_shows {
            known.shows = None;
        }
        let count = |list: &Option<Vec<Id>>| list.as_ref().map_or(0, Vec::len);
        let local = (count(&known.films) + count(&known.shows)) as f64;
        let lists = Lists::of(&known);
        tally.repeated += local as usize - lists.films.len() - lists.shows.len();
        if total >= local {
            self.believed().await?;
        }
        if total == local {
            return Ok(());
        }

        let mut found = Found::default();
        let mut balance = 0.0;
        let mut page = Some(first);
        'pages: while let Some(titles) = page {
            for (key, item) in titles.iter() {
                if lists.have(key) {
                    continue;
                }
                // Among a portal's films that has its series apart, one marked as a series is counted only.
                if self.has_shows || !key.0 {
                    found.add(key.0, walk.fresh(key, item)?);
                }
                balance += 1.0;
                if total > local && balance >= total - local {
                    break 'pages;
                }
            }
            page = walk.next().await?;
        }
        if total > local {
            return self.write(known, found, Removed::default(), ran).await;
        }

        // The provider has fewer: whatever did not come is gone, if all came that there is.
        if (walk.seen.len() as f64) < total {
            crate::front::log(json!({
                "event": "lists_incomplete", "category": id, "read": walk.seen.len(), "of": total,
            }));
            return Ok(());
        }
        let missing = Removed {
            films: not_seen(&known.films, false, &walk.seen),
            shows: not_seen(&known.shows, true, &walk.seen),
            is_whole: true,
        };
        let removed = self.tell(missing, local, gone).await?;
        self.write(known, found, removed, ran).await
    }

    /// Those of `missing` that may leave their lists: it is believed, and `gone` has taken it in.
    async fn tell<G: Gone>(
        &self,
        missing: Removed,
        local: f64,
        gone: &G,
    ) -> Result<Removed, Missed> {
        let mut removed = Removed {
            is_whole: missing.is_whole,
            ..Removed::default()
        };
        let count = missing.films.len() + missing.shows.len();
        let is_most = count > MANY && (count * 2) as f64 > local;
        if !is_most {
            self.believed().await?;
        }
        let key = self.kind.key(&self.genre.id);
        let now = self.x.pace.now_ms();
        let (kind, genre) = (self.kind, self.genre.clone());
        let is_sure = on_db(self.x.db, move |c| {
            // Written again since: the profile was edited, and these pages may be of two portals.
            if !is_as_it_was(c, kind, &genre)? {
                return Err(Missed::Switched);
            }
            Ok(!is_most || is_said_twice(c, &key, now)?)
        });
        if !is_sure.await? {
            crate::front::log(json!({
                "event": "lists_doubted", "category": self.genre.id, "missing": count, "of": local,
            }));
            return Ok(Removed::default());
        }
        for (name, ids, left) in [
            ("movie", missing.films, &mut removed.films),
            ("series", missing.shows, &mut removed.shows),
        ] {
            for id in ids {
                if self.x.source.slot() != self.slot {
                    return Err(Missed::Switched);
                }
                let told = gone.gone(format!("{name}_{id}"), self.genre.id.clone());
                match told.await {
                    Ok(()) => left.push(id),
                    Err(why) => crate::front::log(json!({
                        "event": "lists_not_removed", "title": format!("{name}_{id}"), "why": why,
                    })),
                }
            }
        }
        Ok(removed)
    }

    async fn write(
        &self,
        known: Known,
        found: Found,
        removed: Removed,
        ran: &mut Ran,
    ) -> Result<(), Missed> {
        let genre = self.genre.clone();
        let (kind, is_native) = (self.kind, self.is_native);
        let (has_films, has_shows) = (self.has_films, self.has_shows);
        let is_whole = removed.is_whole;
        let done = change(self.x, self.slot, &self.genre.id, move |c, now| {
            let mut done = Ran::began();
            if !is_as_it_was(c, kind, &genre)? {
                return Err(Missed::Switched);
            }
            for (kind, is_meant, was_there, added, gone) in [
                (
                    Kind::Films,
                    has_films,
                    known.films.is_some(),
                    &found.films,
                    removed.films,
                ),
                (
                    Kind::Shows,
                    has_shows,
                    known.shows.is_some(),
                    &found.shows,
                    removed.shows,
                ),
            ] {
                // Read to the end, or a list of the series alone: numbered again in any case.
                if !is_meant || (added.is_empty() && !is_whole && !is_native) {
                    continue;
                }
                let gone: HashSet<i64> = gone.into_iter().collect();
                let change = Change {
                    kind,
                    category: &genre.id,
                    was_there,
                    added,
                    gone: &gone,
                    renumber: true,
                };
                if let Some(put) = put(c, &change, now)? {
                    done.wrote(kind.key(&genre.id), &put);
                }
            }
            Ok(done)
        });
        ran.note(done.await?);
        Ok(())
    }

    /// The list did not shrink much: an earlier doubt was right.
    async fn believed(&self) -> Result<(), Missed> {
        let key = self.kind.key(&self.genre.id);
        let now = self.x.pace.now_ms();
        on_db(self.x.db, move |c| {
            let mut doubts = doubts(c)?;
            if doubts.remove(&key).is_some() {
                set_config(c, DOUBTS, &Value::Object(doubts), now)?;
                log_doubt("ended", &key, "the list is whole again");
            }
            Ok(())
        })
        .await
    }
}

/// The ids of both lists.
struct Lists {
    films: HashSet<Id>,
    shows: HashSet<Id>,
}

impl Lists {
    fn of(known: &Known) -> Lists {
        let set = |list: &Option<Vec<Id>>| list.iter().flatten().copied().collect();
        Lists {
            films: set(&known.films),
            shows: set(&known.shows),
        }
    }

    fn have(&self, (is_show, id): Key) -> bool {
        let list = if is_show { &self.shows } else { &self.films };
        list.contains(&id)
    }
}

/// Titles that leave their lists.
#[derive(Default)]
struct Removed {
    films: Vec<i64>,
    shows: Vec<i64>,
    /// The lists are what the provider has now, and are written even when nothing is new.
    is_whole: bool,
}

/// Each once. An entry without an id cannot be compared, and stays.
fn not_seen(list: &Option<Vec<Id>>, is_show: bool, seen: &HashSet<Key>) -> Vec<i64> {
    let mut once = HashSet::new();
    let ids = list.iter().flatten().copied().flatten();
    ids.filter(|id| !seen.contains(&(is_show, Some(*id))) && once.insert(*id))
        .collect()
}

/// Whether the category's row is the one the scan began with.
fn is_as_it_was(c: &Connection, kind: Kind, genre: &Genre) -> Result<bool, Missed> {
    let all = genres(c, kind.genre(), genre.profile_id)?;
    let same = |one: &Genre| one.id == genre.id && one.created_at == genre.created_at;
    Ok(all.iter().any(same))
}

// ---- what is remembered between two days ----

fn config(c: &Connection, key: &str) -> rusqlite::Result<Value> {
    let sql = "SELECT value FROM system_config WHERE key = ?1";
    let value: Option<Sql> = c.query_row(sql, [key], |row| row.get(0)).optional()?;
    // A JSON column keeps a number as one.
    Ok(match value {
        Some(Sql::Integer(n)) => n.into(),
        Some(Sql::Real(n)) => n.into(),
        Some(Sql::Text(text)) => serde_json::from_str(&text).unwrap_or_default(),
        _ => Value::Null,
    })
}

fn set_config(c: &Connection, key: &str, value: &Value, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
        params![key, value.to_string(), sequelize_date(now)],
    )?;
    Ok(())
}

fn doubts(c: &Connection) -> rusqlite::Result<Map<String, Value>> {
    Ok(match config(c, DOUBTS)? {
        Value::Object(doubts) => doubts,
        _ => Map::new(),
    })
}

/// Whether a scan long enough ago already said that most of this list is gone. If not, this one is noted.
fn is_said_twice(c: &Connection, key: &str, now: u64) -> rusqlite::Result<bool> {
    let mut doubts = doubts(c)?;
    let since = doubts.get(key).and_then(Value::as_u64);
    let since = since.filter(|since| *since <= now);
    if since.is_some_and(|since| now - since < DOUBTED_FOR_MS) {
        return Ok(false);
    }
    if since.is_some() {
        doubts.remove(key);
    } else {
        doubts.insert(key.to_string(), now.into());
    }
    set_config(c, DOUBTS, &Value::Object(doubts), now)?;
    if since.is_some() {
        log_doubt("ended", key, "said twice: the titles go");
    } else {
        log_doubt("began", key, "most of the list is missing");
    }
    Ok(since.is_some())
}

fn log_doubt(what: &str, key: &str, why: &str) {
    crate::front::log(json!({
        "event": format!("lists_doubt_{what}"), "list": key, "why": why,
    }));
}

// ---- a few categories a day ----

/// What `sweep` compared, for the progress of hidden titles (metaEnrichment.ts sweepHiddenProgress).
#[derive(Debug, PartialEq)]
pub struct Swept {
    pub compared: Vec<String>,
    /// All categories there are.
    pub categories: Vec<String>,
    pub changed: Vec<String>,
}

/// sweepStaleContent, without sweepHiddenProgress: the next few categories. None: nothing was compared, and the
/// next run begins with the same ones.
pub async fn sweep<S: ListSource, P: Pace, G: Gone>(x: &Ctx<'_, S, P>, gone: &G) -> Option<Swept> {
    let turn = on_db(x.db, |c| Ok(next_turn(c)?)).await;
    let turn = turn.unwrap_or_else(|missed| {
        log_missed("sweep", None, &missed);
        None
    })?;
    let ran = catch_up(x, Some(&turn.compared), TURN_GAP_MS, gone).await;
    if !ran.ran {
        return None;
    }
    let (next, now) = (turn.next, x.pace.now_ms());
    let kept = on_db(x.db, move |c| Ok(set_config(c, CURSOR, &json!(next), now)?));
    if let Err(missed) = kept.await {
        log_missed("sweep", None, &missed);
    }
    Some(Swept {
        compared: turn.compared,
        categories: turn.categories,
        changed: ran.changed,
    })
}

struct NextTurn {
    compared: Vec<String>,
    categories: Vec<String>,
    next: usize,
}

fn next_turn(c: &Connection) -> rusqlite::Result<Option<NextTurn>> {
    let mut ids = genres(c, Kind::Films.genre(), None)?;
    ids.extend(genres(c, Kind::Shows.genre(), None)?);
    let ids = ids.into_iter().map(|genre| genre.id);
    let mut all: Vec<String> = ids.filter(|id| !id.is_empty() && id != "*").collect();
    all.sort_by(|a, b| crate::catalog_build_json::js_order(a.as_bytes(), b.as_bytes()));
    all.dedup();
    if all.is_empty() {
        return Ok(None);
    }
    let cursor = config(c, CURSOR)?.as_u64().unwrap_or(0);
    let start = usize::try_from(cursor).unwrap_or(0) % all.len();
    let count = PER_TURN.min(all.len());
    let compared = all.iter().cycle().skip(start).take(count).cloned();
    Ok(Some(NextTurn {
        compared: compared.collect(),
        next: (start + count) % all.len(),
        categories: all,
    }))
}

// ---- categories that hold nothing ----

/// cleanupGenres: takes a category off the films or the series when its list there is an empty one, and off the
/// series when none of its series has an episode. A category read for the first time that holds only series gets
/// no list of films: with one of series, that proves it too. Gives how many.
pub fn clean_genres(c: &mut Connection) -> rusqlite::Result<usize> {
    let mut count = 0;
    let films = genres(c, Kind::Films.genre(), None)?;
    let shows = genres(c, Kind::Shows.genre(), None)?;
    for (kind, all) in [(Kind::Films, films), (Kind::Shows, shows)] {
        for genre in all {
            if genre.id.is_empty() || genre.id == "*" {
                continue;
            }
            let is_empty = match holds(c, kind, &genre.id)? {
                Holds::Nothing => true,
                Holds::NoList => {
                    kind == Kind::Films && holds(c, Kind::Shows, &genre.id)? == Holds::Titles
                }
                Holds::Titles => kind == Kind::Shows && !has_an_episode(c, &genre.id)?,
                Holds::Unreadable => false,
            };
            if is_empty && drop_genre(c, kind.genre(), &genre)? {
                count += 1;
                crate::front::log(json!({
                    "event": "category_without_titles", "what": kind.genre(), "category": genre.id,
                }));
            }
        }
    }
    Ok(count)
}

#[derive(Clone, Copy, PartialEq)]
enum Holds {
    NoList,
    Unreadable,
    Nothing,
    Titles,
}

fn holds(c: &Connection, kind: Kind, category: &str) -> rusqlite::Result<Holds> {
    let key = kind.key(category);
    Ok(match stored(c, &key) {
        Ok(Some(list)) if list.len() == 0 => Holds::Nothing,
        Ok(Some(_)) => Holds::Titles,
        Ok(None) if !is_there(c, &key)? => Holds::NoList,
        _ => Holds::Unreadable,
    })
}

fn is_there(c: &Connection, key: &str) -> rusqlite::Result<bool> {
    let sql = "SELECT 1 FROM xtream_cache WHERE key = ?1";
    c.prepare_cached(sql)?.exists([key])
}

/// Whether one of the category's series has an episode, or that is not known of all of them.
fn has_an_episode(c: &Connection, category: &str) -> rusqlite::Result<bool> {
    let Ok(Some(list)) = stored(c, &Kind::Shows.key(category)) else {
        return Ok(true);
    };
    for id in list.ids(Kind::Shows) {
        let Some(id) = id else {
            return Ok(true);
        };
        match read(c, &format!("series_info_{id}"))? {
            Some(info) if !has_episodes(&info.json) => {}
            _ => return Ok(true),
        }
    }
    Ok(false)
}

#[cfg(test)]
#[path = "list_catchup_tests.rs"]
mod tests;
