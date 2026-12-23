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
//! - **Much of a list goes only when it was missing twice** (Node has the same rule and record, listDoubts.ts): more
//!   than half of the films or of the series, more than 20 titles and a tenth, or more than 200. Those go that a
//!   second scan misses again, 20 hours to 3 days later, and only those; what is newly missing then waits for
//!   its own second time. A provider that is being repaired gives short lists that look whole. A total of 0 proves
//!   nothing, however often it is said. The day's sweep looks at such a list again, beside its own few; any scan
//!   in between that says otherwise, or proves nothing, ends the doubt.
//! - A title that a list holds twice counts once: else it hides one that was missed.
//! - A title whose removal failed elsewhere stays in the list until the next turn.
//! - The list is read again before it is written: what an open took out meanwhile does not come back.
//! - A scan that got no answer at all because the provider was away did not run: the turn is repeated.
//! - Where the portal keeps its series apart, a list of series says nothing about the films of a category with
//!   the same number: those stay (Node takes them off, and never fills them again).
//! - A category of series whose list was never made stays, whatever its films (Node: it goes off, also when
//!   its series could not be read yet). So does one whose list is there but cannot be read.

#![allow(dead_code)] // wired by the lead

use crate::heavy_turn::{self, Patience};
use crate::list_source::{ListSource, NO_SLOT, Pace};
use crate::list_store::{Genre, drop_genre, genres, read};
use crate::list_warm::{
    Change, Ctx, Found, Id, Key, Kind, Known, Missed, Plan, Ran, Walk, change, has_episodes,
    is_as_it_was, known_of, log_missed, native_source, on_db, own_genres, ready, still_there,
    stored,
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
/// Lists that shrank too much to believe it at once: `{"vod_streams_12": {"at": milliseconds, "films": [501, 3],
/// "shows": []}}`, when that was first seen and which titles were missing (501 and 504: each id is written as what it
/// is more than the one before, 3 to 4 bytes each). src/services/listDoubts.ts reads and writes the same.
const DOUBTS: &str = "content_sweep_doubts";
/// So many may go at once.
const FEW: usize = 20;
/// More are doubted, however small a part of the list they are.
const MANY: usize = 200;
/// So many films and as many series are noted for a list; the rest waits for the next time.
const NOTED: usize = 10_000;
const HOUR_MS: u64 = 60 * 60 * 1000;
const DOUBTED_FOR_MS: u64 = 20 * HOUR_MS;
const DOUBT_ENDS_MS: u64 = 72 * HOUR_MS;
/// So many doubted categories are looked at again in one turn.
const DOUBTED_PER_TURN: usize = 20;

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
    /// Compared with a whole answer.
    compared: Vec<String>,
    /// Those that were not, as films or as series.
    unsure: HashSet<String>,
    /// The category was taken off or stored anew meanwhile.
    edited: usize,
    /// The provider could not be asked.
    away: usize,
    /// Titles that are in a stored list more than once.
    repeated: usize,
}

/// catchupScan. `only`: these categories; None: all. `gap_ms`: after each. `ran` is false when another scan is
/// under way, the provider was away all the time, or the profile was switched or edited before the end.
pub async fn catch_up<S: ListSource, P: Pace, G: Gone>(
    x: &Ctx<'_, S, P>,
    only: Option<&[String]>,
    gap_ms: u64,
    gone: &G,
) -> Ran {
    scan(x, only, gap_ms, gone).await.0
}

/// Also gives the categories that were compared with a whole answer.
async fn scan<S: ListSource, P: Pace, G: Gone>(
    x: &Ctx<'_, S, P>,
    only: Option<&[String]>,
    gap_ms: u64,
    gone: &G,
) -> (Ran, Vec<String>) {
    let slot = x.source.slot();
    let turn = x.turns.take("catch_up");
    let Some(_turn) = turn.filter(|_| slot != NO_SLOT) else {
        return Default::default();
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
            return Default::default();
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
    let patience = Patience::default();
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
            patience: &patience,
        };
        match one.compare(gone, &mut ran, &mut tally).await {
            Ok(end) => {
                tally.answered += 1;
                if end == End::Compared {
                    tally.compared.push(genre.id.clone());
                } else {
                    tally.unsure.insert(genre.id.clone());
                }
            }
            Err(missed) => {
                log_missed("catch_up", Some(&genre.id), &missed);
                tally.unsure.insert(genre.id.clone());
                match missed {
                    Missed::Switched => {
                        ran.ran = false;
                        return (ran, Vec::new());
                    }
                    Missed::Edited => {
                        // The next categories were too, most likely: no question for them.
                        tally.edited += 1;
                        continue;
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
    ran.ran = tally.edited == 0 && (tally.answered > 0 || tally.away == 0);
    crate::log(json!({
        "event": "lists_compared", "categories": tally.answered, "away": tally.away,
        "changed": ran.changed.len(), "repeated": tally.repeated,
    }));
    let mut compared = tally.compared;
    compared.retain(|id| !tally.unsure.contains(id));
    compared.dedup();
    (ran, compared)
}

/// How a comparison with an answer ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// The list is what the provider has.
    Compared,
    /// The answer proves nothing.
    Unproven,
    /// Much is missing, and it was not said twice or not all of it could be taken out.
    Doubted,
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
    /// What the scan still waits for its turns.
    patience: &'a Patience,
}

impl<S: ListSource, P: Pace> Category<'_, S, P> {
    async fn compare<G: Gone>(
        &self,
        gone: &G,
        ran: &mut Ran,
        tally: &mut Tally,
    ) -> Result<End, Missed> {
        still_there(self.x, self.genre).await?;
        let mut is_read = false;
        let end = self.compared(gone, ran, tally, &mut is_read).await;
        let is_confirmed = match &end {
            Ok(end) => *end == End::Doubted,
            // While titles were taken out, or for a reason that is not the provider's.
            Err(Missed::Switched | Missed::Edited) => true,
            Err(_) => is_read,
        };
        if !is_confirmed {
            self.forget_doubt(end == Ok(End::Compared)).await?;
        }
        end
    }

    /// reconcileMovieGenre, reconcileSeriesGenre.
    async fn compared<G: Gone>(
        &self,
        gone: &G,
        ran: &mut Ran,
        tally: &mut Tally,
        is_read: &mut bool,
    ) -> Result<End, Missed> {
        let id = self.genre.id.as_str();
        let mut walk = Walk::new(self.x, self.slot, self.is_native, id);
        let Some(first) = walk.next().await? else {
            return Ok(End::Unproven);
        };
        let total = first.page.total;
        if total.is_nan() || total < 1.0 {
            return Ok(End::Unproven);
        }
        let mut known = known_of(self.x, id).await?;
        if !self.has_films {
            known.films = None;
        }
        if !self.has_shows {
            known.shows = None;
        }
        let count = |list: &Option<Vec<Id>>| list.as_ref().map_or(0, Vec::len);
        let lists = Lists::of(&known);
        let different = lists.films.len() + lists.shows.len();
        tally.repeated += count(&known.films) + count(&known.shows) - different;
        let local = different as f64;
        if total == local {
            return Ok(End::Compared);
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
                    walk.keep(&mut found, key, item)?;
                }
                balance += 1.0;
                if total > local && balance >= total - local {
                    break 'pages;
                }
            }
            page = walk.next().await?;
        }
        if total > local {
            let is_whole = balance >= total - local || walk.seen.len() as f64 >= total;
            let _turn = heavy_turn::take_with("lists", self.patience).await;
            self.write(known, found, Removed::default(), ran).await?;
            return Ok(if is_whole {
                End::Compared
            } else {
                End::Unproven
            });
        }

        // The provider has fewer: whatever did not come is gone, if all came that there is.
        if (walk.seen.len() as f64) < total {
            crate::log(json!({
                "event": "lists_incomplete", "category": id, "read": walk.seen.len(), "of": total,
            }));
            return Ok(End::Unproven);
        }
        *is_read = true;
        let missing = Removed {
            films: not_seen(&known.films, false, &walk.seen),
            shows: not_seen(&known.shows, true, &walk.seen),
            is_whole: true,
            is_partial: false,
        };
        // Before anything is hidden: until the list is written the title is in it, and would be taken for new.
        let _turn = heavy_turn::take_with("lists", self.patience).await;
        let removed = self
            .tell(missing, (lists.films.len(), lists.shows.len()), gone)
            .await?;
        let end = if removed.is_whole && !removed.is_partial {
            End::Compared
        } else {
            End::Doubted
        };
        self.write(known, found, removed, ran).await?;
        Ok(end)
    }

    /// Those of `missing` that may leave their lists: it is believed, and `gone` has taken it in. `films`, `shows`:
    /// how many titles the lists have.
    async fn tell<G: Gone>(
        &self,
        missing: Removed,
        (films, shows): (usize, usize),
        gone: &G,
    ) -> Result<Removed, Missed> {
        let mut removed = Removed {
            is_whole: missing.is_whole,
            ..Removed::default()
        };
        let count = missing.films.len() + missing.shows.len();
        let is_much = is_much((missing.films.len(), films), (missing.shows.len(), shows));
        let missing = [missing.films, missing.shows];
        let key = self.kind.key(&self.genre.id);
        let now = self.x.pace.now_ms();
        let of = [self.genre.clone()];
        let believed = on_db(self.x.db, move |c| {
            // Written again since: these pages may be of two portals.
            if !is_as_it_was(c, &of)? {
                return Err(Missed::Edited);
            }
            if !is_much {
                return Ok(missing);
            }
            Ok(missing_twice(c, &key, missing, now)?)
        });
        let [gone_films, gone_shows] = believed.await?;
        let sure = gone_films.len() + gone_shows.len();
        if sure < count {
            crate::log(json!({
                "event": "lists_doubted", "category": self.genre.id, "missing": count - sure,
                "of": films + shows,
            }));
            if sure == 0 {
                return Ok(Removed::default());
            }
            removed.is_partial = true;
        }
        for (name, ids, left) in [
            ("movie", gone_films, &mut removed.films),
            ("series", gone_shows, &mut removed.shows),
        ] {
            for id in ids {
                if self.x.source.slot() != self.slot {
                    return Err(Missed::Switched);
                }
                let told = gone.gone(format!("{name}_{id}"), self.genre.id.clone());
                match told.await {
                    Ok(()) => left.push(id),
                    Err(why) => {
                        removed.is_partial = true;
                        crate::log(json!({
                            "event": "lists_not_removed", "title": format!("{name}_{id}"), "why": why,
                        }));
                    }
                }
            }
        }
        Ok(removed)
    }

    /// Called in a turn, taken before the category's lock: a viewer who opens the category waits for that.
    async fn write(
        &self,
        known: Known,
        found: Found,
        removed: Removed,
        ran: &mut Ran,
    ) -> Result<(), Missed> {
        let of = vec![self.genre.clone()];
        let id = self.genre.id.clone();
        let is_native = self.is_native;
        let (has_films, has_shows) = (self.has_films, self.has_shows);
        let is_whole = removed.is_whole;
        let films: HashSet<i64> = removed.films.into_iter().collect();
        let shows: HashSet<i64> = removed.shows.into_iter().collect();
        let done = change(self.x, self.slot, &self.genre.id, of, move |c| {
            let mut plan = Plan::default();
            for (kind, is_meant, list, added, gone) in [
                (Kind::Films, has_films, &known.films, &found.films, &films),
                (Kind::Shows, has_shows, &known.shows, &found.shows, &shows),
            ] {
                // Read to the end, or a list of the series alone: numbered again in any case.
                if !is_meant || (added.is_empty() && !is_whole && !is_native) {
                    continue;
                }
                let change = Change {
                    kind,
                    category: &id,
                    was_there: list.is_some(),
                    added,
                    gone,
                    renumber: true,
                };
                plan.lists.extend(ready(c, &change)?);
            }
            Ok(plan)
        });
        ran.note(done.await?);
        Ok(())
    }

    /// What was missing has left the lists, or this scan did not say it again.
    async fn forget_doubt(&self, is_compared: bool) -> Result<(), Missed> {
        let key = self.kind.key(&self.genre.id);
        let now = self.x.pace.now_ms();
        on_db(self.x.db, move |c| {
            let mut doubts = doubts(c, now)?;
            if doubts.remove(&key).is_some() {
                set_config(c, DOUBTS, &Value::Object(doubts), now)?;
                let why = if is_compared {
                    "the list is what the provider has"
                } else {
                    "the next scan proves nothing"
                };
                log_doubt("ended", &key, why);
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
    /// Some could not be taken out, or were missing for the first time.
    is_partial: bool,
}

/// Each once. An entry without an id cannot be compared, and stays.
fn not_seen(list: &Option<Vec<Id>>, is_show: bool, seen: &HashSet<Key>) -> Vec<i64> {
    let mut once = HashSet::new();
    let ids = list.iter().flatten().copied().flatten();
    ids.filter(|id| !seen.contains(&(is_show, Some(*id))) && once.insert(*id))
        .collect()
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

/// Those that still count.
fn doubts(c: &Connection, now: u64) -> rusqlite::Result<Map<String, Value>> {
    let Value::Object(mut doubts) = config(c, DOUBTS)? else {
        return Ok(Map::new());
    };
    doubts.retain(|_, doubt| {
        let at = doubt["at"].as_u64();
        at.is_some_and(|at| at <= now && now - at <= DOUBT_ENDS_MS)
    });
    Ok(doubts)
}

/// Whether so many of the films and of the series are missing that one answer is not enough: `(missing, listed)`.
fn is_much(films: (usize, usize), shows: (usize, usize)) -> bool {
    let (count, local) = (films.0 + shows.0, films.1 + shows.1);
    let is_most = |(missing, listed): (usize, usize)| missing * 2 > listed;
    count > MANY || (count > FEW && count * 10 > local) || is_most(films) || is_most(shows)
}

/// Those of the films and series `missing` now that a scan long enough ago missed too; none, if there was no such
/// scan. The doubt stays until the titles have left (`forget_doubt`); with others missing for the first time, it
/// begins anew, for all.
fn missing_twice(
    c: &Connection,
    key: &str,
    missing: [Vec<i64>; 2],
    now: u64,
) -> rusqlite::Result<[Vec<i64>; 2]> {
    let mut all = doubts(c, now)?;
    let before = all.get(key).map(noted);
    let mut keep = |at: u64, [films, shows]: &[Vec<i64>; 2]| {
        let doubt = json!({ "at": at, "films": steps(films), "shows": steps(shows) });
        all.insert(key.to_string(), doubt);
        set_config(c, DOUBTS, &Value::Object(all.clone()), now)
    };
    let count = |[films, shows]: &[Vec<i64>; 2]| films.len() + shows.len();
    if let Some((at, before)) = before {
        let mut again = missing.clone();
        for (ids, before) in again.iter_mut().zip(&before) {
            ids.retain(|id| before.contains(id));
        }
        if count(&again) > 0 {
            if now - at < DOUBTED_FOR_MS {
                keep(at, &again)?;
                return Ok(Default::default());
            }
            if count(&again) < count(&missing) {
                keep(now, &missing)?;
            }
            return Ok(again);
        }
    }
    keep(now, &missing)?;
    log_doubt("began", key, "much of the list is missing");
    Ok(Default::default())
}

/// A doubt: since when, and the films and the series it is about.
fn noted(doubt: &Value) -> (u64, [HashSet<i64>; 2]) {
    let ids = |name: &str| {
        let mut last = 0_i64;
        let steps = doubt[name].as_array().into_iter().flatten();
        let ids = steps.filter_map(Value::as_i64).map(|step| {
            last = last.saturating_add(step);
            last
        });
        ids.collect()
    };
    let at = doubt["at"].as_u64().unwrap_or(0);
    (at, [ids("films"), ids("shows")])
}

/// The ids in their order, each as what it is more than the one before.
fn steps(ids: &[i64]) -> Vec<i64> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.truncate(NOTED);
    let mut last = 0;
    for id in &mut ids {
        (last, *id) = (*id, *id - last);
    }
    ids
}

fn log_doubt(what: &str, key: &str, why: &str) {
    crate::log(json!({
        "event": format!("lists_doubt_{what}"), "list": key, "why": why,
    }));
}

// ---- a few categories a day ----

/// What `sweep` compared, for the progress of hidden titles (metaEnrichment.ts sweepHiddenProgress).
#[derive(Debug, PartialEq)]
pub struct Swept {
    /// This profile's categories that a whole answer came for; the others say nothing about a title's end.
    pub compared: Vec<String>,
    /// All categories there are.
    pub categories: Vec<String>,
    pub changed: Vec<String>,
}

/// sweepStaleContent, without sweepHiddenProgress: the next few categories, and those in doubt. None: nothing was compared, and the
/// next run begins with the same ones.
pub async fn sweep<S: ListSource, P: Pace, G: Gone>(x: &Ctx<'_, S, P>, gone: &G) -> Option<Swept> {
    let now = x.pace.now_ms();
    let turn = on_db(x.db, move |c| Ok(next_turn(c, now)?)).await;
    let turn = turn.unwrap_or_else(|missed| {
        log_missed("sweep", None, &missed);
        None
    })?;
    let (ran, compared) = scan(x, Some(&turn.asked), TURN_GAP_MS, gone).await;
    if !ran.ran {
        return None;
    }
    let (next, now) = (turn.next, x.pace.now_ms());
    let kept = on_db(x.db, move |c| Ok(set_config(c, CURSOR, &json!(next), now)?));
    if let Err(missed) = kept.await {
        log_missed("sweep", None, &missed);
    }
    Some(Swept {
        compared,
        categories: turn.categories,
        changed: ran.changed,
    })
}

struct NextTurn {
    asked: Vec<String>,
    categories: Vec<String>,
    next: usize,
}

fn next_turn(c: &Connection, now: u64) -> rusqlite::Result<Option<NextTurn>> {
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
    let few = all.iter().cycle().skip(start).take(count);
    let mut asked: Vec<String> = few.cloned().collect();
    let doubts = doubts(c, now)?;
    let doubted = all.iter().filter(|id| {
        let is_doubted = |kind: Kind| doubts.contains_key(&kind.key(id));
        !asked.contains(id) && (is_doubted(Kind::Films) || is_doubted(Kind::Shows))
    });
    let doubted: Vec<String> = doubted.take(DOUBTED_PER_TURN).cloned().collect();
    asked.extend(doubted);
    Ok(Some(NextTurn {
        asked,
        next: (start + count) % all.len(),
        categories: all,
    }))
}

// ---- categories that hold nothing ----

/// cleanupGenres: takes a category off the films or the series when its list there is an empty one, and off the
/// series when none of its series has an episode. A category read for the first time that holds only series gets
/// no list of films: with one of series, that proves it too, but where the portal keeps its series apart. Those
/// of other profiles stay. Gives how many.
pub fn clean_genres(c: &mut Connection, slot: u64) -> rusqlite::Result<usize> {
    let mut count = 0;
    // When it is not known, nothing is concluded from it.
    let is_native = native_source(c, slot).unwrap_or(true);
    let films = genres(c, Kind::Films.genre(), None)?;
    let shows = genres(c, Kind::Shows.genre(), None)?;
    for (kind, all) in [(Kind::Films, films), (Kind::Shows, shows)] {
        for genre in own_genres(all, slot) {
            let is_empty = match holds(c, kind, &genre.id)? {
                Holds::Nothing => true,
                Holds::NoList => {
                    kind == Kind::Films
                        && !is_native
                        && holds(c, Kind::Shows, &genre.id)? == Holds::Titles
                }
                Holds::Titles => kind == Kind::Shows && !has_an_episode(c, &genre.id)?,
                Holds::Unreadable => false,
            };
            if is_empty && drop_genre(c, kind.genre(), &genre)? {
                count += 1;
                crate::log(json!({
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
        Ok(Some(list)) if list.is_empty() => Holds::Nothing,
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
