#![allow(dead_code)] // wired by the lead
//! A title in the catalog that gets another match: by the admin ("Fix match"), or because IMDb knows better
//! (src/content/metaEnrichment.ts fixPortalMatch, applyMatch, portalListItem, imdbRetryUnmatched,
//! imdbCorrectMatches). enrich_fixups.rs uses the same steps: ask, then `put`.
//! rust/tests/cases/enrich-fixups.json is recorded from Node.
//!
//! **Nothing goes before what replaces it is there.** TMDB's kept answer is replaced by the new one and never
//! taken away to be asked for again; without an answer the title and its kept answer stay as they are.
//!
//! **What the admin chose stays.** `put` looks again whether the title is still the one that was read and has no
//! pinned id (`FREE`), and title_store.rs `store` once more in its transaction: a pass takes hours, and an admin
//! may pin a title meanwhile. Only "Fix match" itself writes a pinned title (`store_by_hand`). Locked pictures
//! are title_store.rs's to keep.
//!
//! Not as Node, on purpose:
//! - "Fix match" asks for every version of the title first and then writes them all. Node writes them one by
//!   one, and says "unchanged" when some are not.
//! - A pinned title without a match is left alone (Node searches it by name), also one of My Library whose
//!   id is in `local_items`.
//! - The jobs of the IMDb index end when TMDB is away, and their cursor stays before the first title that got no
//!   answer or could not be stored, for `HELD_RUNS` run at most. Node's passes such titles, which then wait for the
//!   next index. The runs are counted beside what Node reads of the cursor (`held`).
//! - After titles were matched, which copy is shown is chosen at once.

use crate::enrich_run::{
    Asks, Match, Run, THROTTLE_MS, TitleFacts, Trouble, by_id, by_name, categories, get_config,
    id_in, kept_key, list_of, set_config, via_imdb,
};
use crate::enrich_sources::Web;
use crate::imdb_match::{
    Evidence, ImdbIndex, ImdbMatch, PortalPeople, parse_year, people_evidence,
    portal_people_hashes, year_decides,
};
use crate::kind::Kind;
use crate::left_to_node::watched;
use crate::match_rules::{
    extract_year, first_four_units, get, odd, portal_plot, split_list, title_year_of, truthy,
    truthy_text,
};
use crate::provider_json::{entries, quoted};
use crate::title_clean::exact;
use crate::title_store::{Merges, Title, choose_shown, store_by_hand, store_pinned};
use crate::tmdb_http::Said;
use crate::tmdb_meta::{self, Resolved, UNCATEGORIZED_GENRE};
use rusqlite::{Connection, ErrorCode, OptionalExtension, Params, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

// ── titles as these read them ──────────────────────────────────────────────────

/// A title as it was read; `put` writes only while it still is that.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    /// "" for none.
    pub year: String,
    pub tmdb_id: Option<i64>,
    pub category: Option<String>,
}

/// The columns `Row::read` takes, of `content_meta m`.
pub(crate) const ROW: &str = "m.id, m.type, m.name, m.year, m.tmdbId, m.portalCategoryId";

/// Of `content_meta m`: nobody chose its TMDB id, neither the admin nor, for a title of My Library, its
/// folder.
pub(crate) const FREE: &str = "(IFNULL(m.tmdbIdLocked, 0) = 0 AND NOT EXISTS (
    SELECT 1 FROM local_items l WHERE m.portalCategoryId = 'local' AND INSTR(m.id, '_L') > 0
        AND l.id = CAST(SUBSTR(m.id, INSTR(m.id, '_L') + 2) AS INTEGER)
        AND (IFNULL(l.tmdbIdLocked, 0) != 0 OR IFNULL(l.tmdbIdHint, 0) != 0)))";

/// The provider's id in a title's id.
pub(crate) fn raw_id(id: &str) -> &str {
    ["movie_", "series_"]
        .iter()
        .find_map(|p| id.strip_prefix(p))
        .unwrap_or(id)
}

impl Row {
    pub fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
        let kind: Option<String> = r.get(1)?;
        Ok(Row {
            id: r.get(0)?,
            kind: if kind.as_deref() == Some("movie") {
                Kind::Movie
            } else {
                Kind::Series
            },
            name: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            year: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            tmdb_id: r.get(4)?,
            category: r.get(5)?,
        })
    }

    /// Where TMDB's answer for it is kept.
    pub fn kept_as(&self) -> String {
        kept_key(self.kind, raw_id(&self.id))
    }
}

/// The titles `rest` (what follows WHERE, of `content_meta m`) is true for.
pub(crate) fn rows(c: &Connection, rest: &str, args: impl Params) -> rusqlite::Result<Vec<Row>> {
    let mut read = c.prepare(&format!("SELECT {ROW} FROM content_meta m WHERE {rest}"))?;
    read.query_map(args, Row::read)?.collect()
}

/// What a title has of its own, for when its new match lacks it.
#[derive(Debug, Default)]
pub(crate) struct Own {
    /// Without "Uncategorized", which stands for "none of TMDB's".
    pub genres: Vec<String>,
    pub countries: Vec<String>,
    pub poster: Option<String>,
    pub overview: Option<String>,
}

pub(crate) fn own_of(c: &Connection, id: &str) -> rusqlite::Result<Own> {
    let pictures = c
        .prepare_cached("SELECT poster, overview FROM content_meta WHERE id = ?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let (poster, overview): (Option<String>, Option<String>) = pictures.unwrap_or_default();
    let tags = |table: &str| -> rusqlite::Result<Vec<String>> {
        let mut read = c.prepare_cached(&format!(
            "SELECT value FROM {table} WHERE contentId = ?1 AND value IS NOT NULL"
        ))?;
        read.query_map([id], |r| r.get(0))?.collect()
    };
    let mut genres = tags("content_genres")?;
    genres.retain(|g| g != UNCATEGORIZED_GENRE);
    Ok(Own {
        genres,
        countries: tags("content_countries")?,
        poster: poster.filter(|p| !p.is_empty()),
        overview: overview.filter(|o| !o.is_empty()),
    })
}

/// What a title is stored with where TMDB has nothing, or less.
pub(crate) struct Basis<'a> {
    pub year: &'a str,
    pub genres: &'a [String],
    pub countries: &'a [String],
    pub poster: Option<&'a str>,
    pub overview: Option<&'a str>,
}

impl Basis<'_> {
    pub fn with(&self, answer: &Match) -> Resolved {
        let meta = match answer {
            Match::Found(meta) => Some(meta.as_ref()),
            Match::None | Match::NoAnswer => None,
        };
        tmdb_meta::resolve(
            meta,
            self.year,
            self.genres,
            self.countries,
            self.poster,
            self.overview,
        )
    }
}

// ── what the provider's list says of a title ───────────────────────────────────

/// metaEnrichment.ts applyMatch's reading of a title's entry in its category's list.
#[derive(Debug)]
pub(crate) struct Portal {
    pub year: String,
    pub genres: Vec<String>,
    pub countries: Vec<String>,
    pub poster: Option<String>,
    pub plot: Option<String>,
    pub people: PortalPeople,
}

impl Portal {
    /// Of a title that is in no list.
    pub fn none() -> Portal {
        Portal {
            year: String::new(),
            genres: Vec::new(),
            countries: Vec::new(),
            poster: None,
            plot: None,
            people: PortalPeople {
                directors: Value::Null,
                cast: Value::Null,
                imdb_rating: Value::Null,
            },
        }
    }

    /// None: a value the provider does not send.
    pub fn of(item: Option<&String>) -> Option<Portal> {
        let Some(item) = item else {
            return Some(Portal::none());
        };
        let item: Value = serde_json::from_str(item).ok().or_else(odd)?;
        let first = |keys: &[&str]| -> Option<Option<String>> {
            for key in keys {
                if let Some(text) = truthy_text(get(&item, key))? {
                    return Some(Some(text));
                }
            }
            Some(None)
        };
        // `genres_str ?? genre`: an empty text is an answer.
        let genres = if get(&item, "genres_str").is_null() {
            "genre"
        } else {
            "genres_str"
        };
        let actors = get(&item, "actors");
        Some(Portal {
            year: extract_year(&first(&["year", "releaseDate", "added"])?.unwrap_or_default()),
            genres: split_list(&first(&[genres])?.unwrap_or_default()),
            countries: split_list(&first(&["country"])?.unwrap_or_default()),
            poster: first(&["stream_icon", "cover"])?,
            plot: portal_plot(&item)?,
            people: PortalPeople {
                directors: get(&item, "director").clone(),
                cast: if truthy(actors) {
                    actors.clone()
                } else {
                    get(&item, "cast").clone()
                },
                imdb_rating: get(&item, "rating_imdb").clone(),
            },
        })
    }

    pub fn basis<'a>(&'a self, own: &'a Own) -> Basis<'a> {
        Basis {
            year: &self.year,
            genres: &self.genres,
            countries: &self.countries,
            poster: self.poster.as_deref().or(own.poster.as_deref()),
            overview: self.plot.as_deref(),
        }
    }
}

/// The entries of `wanted` (provider ids) in one category's list, by the title's id. Of one that is there
/// twice, the last.
fn pick_items(
    c: &Connection,
    kind: Kind,
    category: &str,
    wanted: &HashSet<&str>,
    out: &mut HashMap<String, String>,
) -> rusqlite::Result<()> {
    let text = list_of(c, kind, category)?.unwrap_or_default();
    for place in entries(&text, 0).into_iter().flatten() {
        let item = &text[place];
        if let Some(id) = id_in(item, kind).filter(|id| wanted.contains(id.as_str())) {
            let word = match kind {
                Kind::Movie => "movie",
                Kind::Series => "series",
            };
            out.insert(format!("{word}_{id}"), item.to_string());
        }
    }
    Ok(())
}

/// metaEnrichment.ts portalListItem for many: each title's entry in its own category's list. One list is in
/// memory at a time, and is read once.
pub(crate) fn portal_items<W>(
    x: &Run<'_, W>,
    titles: &[Row],
) -> Result<HashMap<String, String>, Trouble> {
    let mut lists: HashMap<(bool, &str), HashSet<&str>> = HashMap::new();
    for row in titles {
        if let Some(category) = row.category.as_deref() {
            let list = lists.entry((row.kind == Kind::Movie, category));
            list.or_default().insert(raw_id(&row.id));
        }
    }
    let mut out = HashMap::new();
    for ((is_movie, category), wanted) in &lists {
        let kind = if *is_movie { Kind::Movie } else { Kind::Series };
        x.with_db(|c| pick_items(c, kind, category, wanted, &mut out))?;
    }
    Ok(out)
}

/// The same over every category of every profile: a title may be listed elsewhere than it is stored.
pub(crate) fn items_anywhere<W>(
    x: &Run<'_, W>,
    titles: &[Row],
) -> Result<HashMap<String, String>, Trouble> {
    let mut out = HashMap::new();
    for kind in [Kind::Movie, Kind::Series] {
        let of_kind = titles.iter().filter(|r| r.kind == kind);
        let wanted: HashSet<&str> = of_kind.map(|r| raw_id(&r.id)).collect();
        if wanted.is_empty() {
            continue;
        }
        for category in x.with_db(|c| categories(c, kind))? {
            x.with_db(|c| pick_items(c, kind, &category, &wanted, &mut out))?;
        }
    }
    Ok(out)
}

// ── asking ─────────────────────────────────────────────────────────────────────

/// tmdb.ts tmdbReachable: whether TMDB answers at all. A 404 to this is not TMDB.
pub(crate) async fn answers<W: Web>(x: &Run<'_, W>) -> bool {
    matches!(x.web.tmdb("/configuration").await, Said::Json(_))
}

/// A pass over titles that are matched again.
pub(crate) struct Pass {
    name: &'static str,
    pub asks: Asks,
    /// The last question had no answer.
    is_open: bool,
    /// Questions about titles, and those without an answer.
    asked: usize,
    unanswered: usize,
    /// Titles that could not be written.
    pub failed: usize,
    pub odd: usize,
}

impl Pass {
    pub fn new(name: &'static str) -> Pass {
        Pass {
            name,
            asks: Asks::new(name),
            is_open: false,
            asked: 0,
            unanswered: 0,
            failed: 0,
            odd: 0,
        }
    }

    /// Counts an answer. None: there was none; nothing may change.
    pub async fn heard<W: Web>(
        &mut self,
        x: &Run<'_, W>,
        got: Result<Match, Trouble>,
    ) -> Result<Option<Match>, Trouble> {
        self.asked += 1;
        match got {
            Ok(Match::NoAnswer) => {
                self.unanswered += 1;
                self.is_open = true;
                self.asks.missed(x.web).await;
                Ok(None)
            }
            Err(Trouble::Database(e)) => Err(Trouble::Database(e)),
            answered => {
                self.is_open = false;
                self.asks.answered();
                answered.map(Some)
            }
        }
    }

    /// metaEnrichment.ts resolveMeta's questions, whatever is kept: through IMDb, then by the name.
    pub async fn ask<W: Web>(
        &mut self,
        x: &Run<'_, W>,
        row: &Row,
        year: &str,
        people: Option<&PortalPeople>,
    ) -> Result<Option<Match>, Trouble> {
        if self.asks.is_stopped() {
            return Ok(None);
        }
        let got = match via_imdb(x, row.kind, &row.name, year, people).await {
            Ok(Some(answer)) => Ok(answer),
            Ok(None) => by_name(x, row.kind, &row.name, year).await,
            Err(trouble) => Err(trouble),
        };
        let heard = self.heard(x, got).await;
        if !matches!(heard, Ok(None)) {
            x.web.wait(THROTTLE_MS).await;
        }
        heard
    }

    /// Whether a title got no answer, or could not be stored.
    fn has_open(&self) -> bool {
        self.unanswered + self.failed > 0
    }

    /// A title that was not dealt with. The pass goes on.
    pub fn note(&mut self, id: &str, trouble: &Trouble) {
        match trouble {
            Trouble::Odd => self.odd += 1,
            Trouble::NoAnswer => {}
            Trouble::Database(e) => {
                self.failed += 1;
                crate::log(json!({
                    "event": "rematch_failed", "run": self.name, "id": id, "error": e.to_string()
                }));
            }
        }
    }

    /// Whether the pass reached its end. Fewer than the limit may have been left at its end, or in all: TMDB
    /// is asked whether it answers at all. If it does, those titles were refused one by one; but not when they
    /// are more than a few: then TMDB answers `/configuration` and is too busy, or closed to us, for the rest.
    pub async fn is_finished<W: Web>(&self, x: &Run<'_, W>) -> bool {
        let few = (self.asked / 50).max(10);
        if self.asks.is_stopped() || self.failed > 0 || self.unanswered > few {
            return false;
        }
        !self.is_open || answers(x).await
    }
}

// ── writing ────────────────────────────────────────────────────────────────────

/// Whether somebody else is writing.
pub fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// busyRetry.ts withBusyRetry: writes meet the scan's, and one that waited 5 s in vain is tried again.
pub(crate) async fn patiently<W: Web, T>(
    x: &Run<'_, W>,
    mut work: impl FnMut() -> Result<T, Trouble>,
) -> Result<T, Trouble> {
    for attempt in 1..6 {
        match work() {
            Err(Trouble::Database(e)) if is_busy(&e) => x.web.wait(attempt * 3000).await,
            done => return done,
        }
    }
    work()
}

/// How a match is written.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum By {
    /// A pass: the title stays free.
    Pass,
    /// A pass that is certain: pinned to its match, so that no other matches it again.
    PassPinned,
    /// The admin: pinned to this id, or free again.
    Admin(Option<i64>),
}

/// Stores the title with `found` (None: it stays as it is), then keeps TMDB's answer. In this order an answer
/// that comes too late is never kept, so nothing has to be put back. False: the title is not the one that was
/// read any more, or the admin was faster; nothing was written.
pub(crate) async fn put<W: Web>(
    x: &Run<'_, W>,
    row: &Row,
    answer: &Match,
    found: Option<&Resolved>,
    by: By,
) -> Result<bool, Trouble> {
    let kept_as = row.kept_as();
    // Not done a second time when only what follows met a busy database.
    let mut is_stored = false;
    patiently(x, || {
        if !is_stored {
            if !store_by(x, row, found, by)? {
                return Ok(false);
            }
            is_stored = true;
        }
        let pin = match by {
            By::Pass => None,
            By::PassPinned => found.and_then(|f| f.tmdb_id),
            By::Admin(pin) => pin,
        };
        let facts = TitleFacts {
            id: &row.id,
            kind: row.kind,
            kept_as: &kept_as,
            name: &row.name,
            year: &row.year,
            genres: &[],
            countries: &[],
            poster: None,
            overview: None,
            people: None,
            pinned: pin,
        };
        // Not kept when the admin chose another match since: that one's answer is there.
        x.keep(&facts, answer)?;
        Ok(true)
    })
    .await
}

/// Whether the title was still the one that was read, and was stored.
fn store_by<W: Web>(
    x: &Run<'_, W>,
    row: &Row,
    found: Option<&Resolved>,
    by: By,
) -> Result<bool, Trouble> {
    let is_admin = matches!(by, By::Admin(_));
    let is_same: bool = x.with_db(|c| {
        c.prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM content_meta m WHERE m.id = ?1 AND (?4 OR (
                 m.tmdbId IS ?2 AND IFNULL(m.name, '') = ?3 AND {FREE})))"
        ))?
        .query_row(params![row.id, row.tmdb_id, row.name, is_admin], |r| {
            r.get(0)
        })
    })?;
    let Some(found) = found.filter(|_| is_same) else {
        return Ok(is_same);
    };
    let title = Title {
        id: &row.id,
        kind: row.kind,
        name: &row.name,
        category: row.category.as_deref().unwrap_or(""),
        found,
    };
    if by == By::Pass {
        // Looks at the pin once more, in its own transaction.
        // One that is gone by now is not made again.
        return x.store(&title, 0);
    }
    let now = x.web.now_ms();
    x.with_db(|c| {
        let merges = Merges::read(c)?;
        match by {
            By::Admin(pin) => store_by_hand(c, x.rules, &merges, &title, pin, now).map(|()| true),
            By::Pass | By::PassPinned => store_pinned(c, x.rules, &merges, &title, now),
        }
    })
}

/// title_store.rs choose_shown, waiting its turn.
pub(crate) async fn show_the_best<W: Web>(x: &Run<'_, W>) -> Result<usize, Trouble> {
    patiently(x, || x.with_db(choose_shown)).await
}

// ── the admin's "Fix match" ────────────────────────────────────────────────────

/// A match that was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fixed {
    /// What the title is matched to now.
    pub tmdb_id: Option<i64>,
    pub is_locked: bool,
    /// How many copies of the title it was made for.
    pub versions: usize,
}

/// Why it was not made. The title is as it was, but for `Database`: some of its versions may be done.
#[derive(Debug)]
pub enum NotFixed {
    /// TMDB has no title with this id.
    Unknown(Kind, i64),
    NoAnswer,
    /// `Trouble::Odd`
    Odd,
    /// `is_busy`, most often: the admin may try again.
    Database(rusqlite::Error),
}

impl std::fmt::Display for NotFixed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotFixed::Unknown(Kind::Movie, id) => write!(f, "TMDB has no movie {id}"),
            NotFixed::Unknown(Kind::Series, id) => write!(f, "TMDB has no series {id}"),
            NotFixed::NoAnswer => {
                f.write_str("TMDB does not answer; the match is unchanged, try again later")
            }
            NotFixed::Odd => write!(f, "{}", Trouble::Odd),
            NotFixed::Database(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for NotFixed {}

impl From<Trouble> for NotFixed {
    fn from(trouble: Trouble) -> NotFixed {
        match trouble {
            Trouble::Odd => NotFixed::Odd,
            Trouble::NoAnswer => NotFixed::NoAnswer,
            Trouble::Database(e) => NotFixed::Database(e),
        }
    }
}

/// The title and the other copies of its group; none when it is unknown or of My Library.
fn versions(c: &Connection, id: &str) -> rusqlite::Result<Vec<Row>> {
    let group: Option<(Option<String>, Option<String>)> = c
        .prepare("SELECT groupKey, type FROM content_meta WHERE id = ?1 AND portalCategoryId IS NOT 'local'")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    match group {
        None => Ok(Vec::new()),
        Some((Some(group), kind)) if !group.is_empty() => rows(
            c,
            "m.groupKey = ?1 AND m.type IS ?2 AND m.portalCategoryId IS NOT 'local'",
            params![group, kind],
        ),
        Some(_) => rows(c, "m.id = ?1", [id]),
    }
}

/// metaEnrichment.ts fixPortalMatch: the title and all its versions are matched to `tmdb` and pinned to it;
/// None forgets the choice and matches each by itself again. The inner None: no such title of the provider.
pub async fn fix_match<W: Web>(
    x: &Run<'_, W>,
    id: &str,
    tmdb: Option<i64>,
) -> Result<Option<Fixed>, NotFixed> {
    let tmdb = tmdb.filter(|id| *id != 0);
    let titles = x.with_db(|c| versions(c, id))?;
    let Some(row) = titles.iter().find(|r| r.id == id) else {
        return Ok(None);
    };
    // Before anything is written: a name that cannot be stored would leave the title half done.
    if titles.iter().any(|r| !exact(&r.name)) {
        return Err(NotFixed::Odd);
    }
    let chosen = match tmdb {
        None => None,
        Some(wanted) => match by_id(x, row.kind, wanted).await? {
            Match::NoAnswer => return Err(NotFixed::NoAnswer),
            Match::None => return Err(NotFixed::Unknown(row.kind, wanted)),
            found => Some(found),
        },
    };
    let items = portal_items(x, &titles)?;
    let mut pass = Pass::new("fix match");
    let mut ready = Vec::with_capacity(titles.len());
    for title in &titles {
        let said = Portal::of(items.get(&title.id));
        let answer = match &chosen {
            Some(found) => found.clone(),
            None => {
                let said = said.as_ref().ok_or(NotFixed::Odd)?;
                let asked = pass.ask(x, title, &said.year, Some(&said.people)).await?;
                asked.ok_or(NotFixed::NoAnswer)?
            }
        };
        // What the admin chose does not fail for an entry that cannot be read.
        let said = said.unwrap_or_else(Portal::none);
        let own = x.with_db(|c| own_of(c, &title.id))?;
        let found = said.basis(&own).with(&answer);
        ready.push((title, answer, found));
    }
    let mut fixed = Fixed {
        tmdb_id: None,
        is_locked: tmdb.is_some(),
        versions: ready.len(),
    };
    for (title, answer, found) in &ready {
        put(x, title, answer, Some(found), By::Admin(tmdb)).await?;
        if title.id == id {
            fixed.tmdb_id = found.tmdb_id;
        }
    }
    show_the_best(x).await?;
    Ok(Some(fixed))
}

// ── the jobs of the IMDb index ─────────────────────────────────────────────────

const UNMATCHED_CURSOR: &str = "imdb_unmatched_cursor";
const VERIFY_CURSOR: &str = "imdb_verify_cursor";
/// The titles a run looks at.
pub const UNMATCHED_A_RUN: usize = 400;
pub const VERIFY_A_RUN: usize = 2000;
/// So many runs in a row the cursor may be held by titles without an answer. Some never get one, and the index is new
/// every week: more would keep the later titles from their turn.
const HELD_RUNS: u64 = 1;
/// After every id: this index has nothing left to say.
const AT_THE_END: &str = "\u{ffff}";

/// What a run of `imdb_unmatched` or `imdb_verify` did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Titles looked at.
    pub looked: usize,
    /// Those IMDb has, or those the provider says enough of.
    pub checked: usize,
    pub matched: usize,
    pub odd: usize,
    pub failed: usize,
    /// TMDB is away, or the index cannot be read: the next run goes on from here.
    pub is_stopped: bool,
    /// For the list of jobs (Node's words).
    pub text: String,
}

impl Summary {
    fn off() -> Summary {
        Summary {
            text: "IMDb matching is off or not built yet".into(),
            ..Summary::default()
        }
    }
}

fn opened(index: &Mutex<ImdbIndex>) -> MutexGuard<'_, ImdbIndex> {
    index.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a job stands in the titles, by their ids. A new index starts again.
struct Cursor {
    key: &'static str,
    built_at: u64,
    stored: Option<String>,
    after: String,
    /// The runs in a row that ended before a title without an answer.
    held: u64,
}

impl Cursor {
    fn read<W>(
        x: &Run<'_, W>,
        key: &'static str,
        index: &Mutex<ImdbIndex>,
    ) -> Result<Cursor, Trouble> {
        let built_at = opened(index).built_at().ok_or(Trouble::Odd)? as u64;
        let stored = x.with_db(|c| get_config(c, key))?;
        let saved = stored
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .unwrap_or_default();
        let is_of_this = saved["builtAt"].as_u64() == Some(built_at);
        let after = saved["after"].as_str().filter(|_| is_of_this);
        Ok(Cursor {
            key,
            built_at,
            after: after.unwrap_or_default().to_string(),
            held: saved["held"].as_u64().filter(|_| is_of_this).unwrap_or(0),
            stored,
        })
    }

    async fn write<W: Web>(&self, x: &Run<'_, W>, after: &str, held: u64) -> Result<(), Trouble> {
        let held = match held {
            0 => String::new(),
            runs => format!(",\"held\":{runs}"),
        };
        let text = format!(
            "{{\"builtAt\":{},\"after\":{}{held}}}",
            self.built_at,
            quoted(after)
        );
        if self.stored.as_deref() == Some(text.as_str()) {
            return Ok(());
        }
        let now = x.web.now_ms();
        patiently(x, || x.with_db(|c| set_config(c, self.key, &text, now))).await
    }
}

/// imdbIndex.ts matchImdb for a title. `Err(None)`: the index cannot be read, and says nothing of any title.
fn on_imdb<W>(
    x: &Run<'_, W>,
    index: &Mutex<ImdbIndex>,
    row: &Row,
    year: i64,
    people: &PortalPeople,
) -> Result<Option<ImdbMatch>, Option<Trouble>> {
    let is_series = row.kind == Kind::Series;
    let (found, why) =
        watched(|| opened(index).match_imdb(x.rules, &row.name, is_series, year, Some(people)));
    match found {
        Some(found) => Ok(found),
        None if why == "imdb_error" => Err(None),
        None => Err(Some(Trouble::Odd)),
    }
}

/// What came of one title.
enum Outcome {
    /// Not on IMDb, or nothing to compare.
    Nothing,
    /// Looked into, and as it was.
    Same,
    Matched,
    /// The index cannot be read.
    Unread,
}

/// The rows of a run in turn, until TMDB is away. Where the cursor stands then.
struct Turn<'a> {
    titles: &'a [Row],
    limit: usize,
    /// The last title before the first one that got no answer or could not be stored.
    reached: String,
    done: Summary,
}

impl Turn<'_> {
    fn new(titles: &[Row], limit: usize, after: String) -> Turn<'_> {
        Turn {
            titles,
            limit,
            reached: after,
            done: Summary {
                looked: titles.len(),
                ..Summary::default()
            },
        }
    }

    /// Whether to go on.
    fn take(&mut self, pass: &mut Pass, id: &str, got: Result<Outcome, Trouble>) -> bool {
        let outcome = got.unwrap_or_else(|trouble| {
            pass.note(id, &trouble);
            Outcome::Same
        });
        match outcome {
            Outcome::Unread => {
                self.done.is_stopped = true;
                return false;
            }
            Outcome::Nothing => {}
            Outcome::Same => self.done.checked += 1,
            Outcome::Matched => {
                self.done.checked += 1;
                self.done.matched += 1;
            }
        }
        if !pass.has_open() {
            self.reached = id.to_string();
        }
        self.done.is_stopped = pass.asks.is_stopped();
        !self.done.is_stopped
    }

    async fn end<W: Web>(
        mut self,
        x: &Run<'_, W>,
        cursor: &Cursor,
        pass: &Pass,
    ) -> Result<Summary, Trouble> {
        (self.done.odd, self.done.failed) = (pass.odd, pass.failed);
        // Too few to have ended the run, but TMDB may be away all the same.
        if !self.done.is_stopped && pass.is_open && !answers(x).await {
            self.done.is_stopped = true;
        }
        let (after, held) = if self.done.is_stopped {
            (self.reached.as_str(), cursor.held)
        } else if pass.has_open() && cursor.held < HELD_RUNS {
            (self.reached.as_str(), cursor.held + 1)
        } else if self.titles.len() < self.limit {
            (AT_THE_END, 0)
        } else {
            let last = self.titles.last();
            (last.map_or(self.reached.as_str(), |r| r.id.as_str()), 0)
        };
        cursor.write(x, after, held).await?;
        if self.done.matched > 0 {
            show_the_best(x).await?;
        }
        Ok(self.done)
    }
}

/// metaEnrichment.ts imdbRetryUnmatched: titles TMDB never matched, tried against the index, `limit` a run in
/// the order of their ids. TMDB is asked only for those IMDb has.
pub async fn imdb_unmatched<W: Web>(x: &Run<'_, W>, limit: usize) -> Result<Summary, Trouble> {
    let Some(index) = x.imdb else {
        return Ok(Summary::off());
    };
    let cursor = Cursor::read(x, UNMATCHED_CURSOR, index)?;
    let titles = x.with_db(|c| {
        rows(
            c,
            "m.tmdbId IS NULL AND IFNULL(m.tmdbIdLocked, 0) = 0 AND m.id > ?1 AND m.portalCategoryId != 'local'
             ORDER BY m.id LIMIT ?2",
            params![cursor.after, limit as i64],
        )
    })?;
    let items = portal_items(x, &titles)?;
    let mut pass = Pass::new("IMDb retry");
    let mut turn = Turn::new(&titles, limit, cursor.after.clone());
    for row in &titles {
        let got = try_unmatched(x, index, &mut pass, row, items.get(&row.id)).await;
        if !turn.take(&mut pass, &row.id, got) {
            break;
        }
    }
    let mut done = turn.end(x, &cursor, &pass).await?;
    done.text = if done.looked == 0 {
        "every unmatched title checked against this index".into()
    } else {
        format!(
            "{} unmatched titles checked, {} found on IMDb, {} matched",
            done.looked, done.checked, done.matched
        )
    };
    Ok(done)
}

async fn try_unmatched<W: Web>(
    x: &Run<'_, W>,
    index: &Mutex<ImdbIndex>,
    pass: &mut Pass,
    row: &Row,
    item: Option<&String>,
) -> Result<Outcome, Trouble> {
    let people = Portal::of(item).ok_or(Trouble::Odd)?.people;
    let year = parse_year(&row.year).ok_or(Trouble::Odd)?;
    match on_imdb(x, index, row, year, &people) {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(Outcome::Nothing),
        Err(None) => return Ok(Outcome::Unread),
        Err(Some(trouble)) => return Err(trouble),
    }
    let Some(answer) = pass.ask(x, row, &row.year, Some(&people)).await? else {
        return Ok(Outcome::Same);
    };
    Ok(if store_found(x, row, &answer).await? {
        Outcome::Matched
    } else {
        Outcome::Same
    })
}

/// Keeps the answer for a title without a match, and stores the title when TMDB has it: with its own tags,
/// poster and description where TMDB has none. Whether it is matched now.
pub(crate) async fn store_found<W: Web>(
    x: &Run<'_, W>,
    row: &Row,
    answer: &Match,
) -> Result<bool, Trouble> {
    if !matches!(answer, Match::Found(_)) {
        put(x, row, answer, None, By::Pass).await?;
        return Ok(false);
    }
    let own = x.with_db(|c| own_of(c, &row.id))?;
    let basis = Basis {
        year: &row.year,
        genres: &own.genres,
        countries: &own.countries,
        poster: own.poster.as_deref(),
        overview: own.overview.as_deref(),
    };
    put(x, row, answer, Some(&basis.with(answer)), By::Pass).await
}

/// metaEnrichment.ts imdbCorrectMatches: matches the provider's own people or year say are wrong. A title whose
/// IMDb match shares a director or cast member with what the provider lists, while the title it is matched
/// to does not, is matched again. `limit` a run, in the order of their ids.
pub async fn imdb_verify<W: Web>(x: &Run<'_, W>, limit: usize) -> Result<Summary, Trouble> {
    let Some(index) = x.imdb else {
        return Ok(Summary::off());
    };
    let cursor = Cursor::read(x, VERIFY_CURSOR, index)?;
    const WHICH: &str =
        "m.tmdbId IS NOT NULL AND IFNULL(m.tmdbIdLocked, 0) = 0 AND m.imdbId LIKE 'tt%'
         AND m.id > ?1 AND m.portalCategoryId != 'local' ORDER BY m.id LIMIT ?2";
    let (titles, imdb_ids) = x.with_db(|c| {
        let mut read = c.prepare(&format!(
            "SELECT {ROW}, m.imdbId FROM content_meta m WHERE {WHICH}"
        ))?;
        let found = read.query_map(params![cursor.after, limit as i64], |r| {
            Ok((Row::read(r)?, r.get::<_, String>(6)?))
        })?;
        found.collect::<rusqlite::Result<(Vec<Row>, Vec<String>)>>()
    })?;
    let items = portal_items(x, &titles)?;
    let mut pass = Pass::new("IMDb correction");
    let mut turn = Turn::new(&titles, limit, cursor.after.clone());
    for (row, now) in titles.iter().zip(&imdb_ids) {
        let got = try_verify(x, index, &mut pass, (row, now), items.get(&row.id)).await;
        if !turn.take(&mut pass, &row.id, got) {
            break;
        }
    }
    let mut done = turn.end(x, &cursor, &pass).await?;
    done.text = if done.looked == 0 {
        "every matched title checked against this index".into()
    } else {
        format!(
            "{} matched titles looked at, {} with people or a year from the portal, {} corrected",
            done.looked, done.checked, done.matched
        )
    };
    Ok(done)
}

/// What the provider says of a title that a match can be held against.
struct Stated {
    directors: Vec<i32>,
    cast: Vec<i32>,
    /// 0: none.
    year: i64,
}

/// None: a value the provider does not send.
fn said_by(item: Option<&String>) -> Option<Stated> {
    let people = Portal::of(item)?.people;
    let (directors, cast) = portal_people_hashes(Some(&people))?;
    let item: Value = item
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    let year = match truthy_text(get(&item, "year"))? {
        Some(year) => Some(year),
        None => truthy_text(get(&item, "releaseDate"))?,
    };
    Some(Stated {
        directors,
        cast,
        year: parse_year(&first_four_units(&year.unwrap_or_default())?)?,
    })
}

async fn try_verify<W: Web>(
    x: &Run<'_, W>,
    index: &Mutex<ImdbIndex>,
    pass: &mut Pass,
    (row, imdb_id): (&Row, &str),
    item: Option<&String>,
) -> Result<Outcome, Trouble> {
    let said = said_by(item).ok_or(Trouble::Odd)?;
    if said.directors.is_empty() && said.cast.is_empty() && said.year == 0 {
        return Ok(Outcome::Nothing);
    }
    let people = Portal::of(item).ok_or(Trouble::Odd)?.people;
    let better = match on_imdb(x, index, row, said.year, &people) {
        Ok(Some(better)) if better.imdb_id != imdb_id => better,
        Ok(_) => return Ok(Outcome::Same),
        Err(None) => return Ok(Outcome::Unread),
        Err(Some(trouble)) => return Err(trouble),
    };
    let why = is_wrong(x, &opened(index), (row, imdb_id), &said, &better).ok_or(Trouble::Odd)?;
    let Some(why) = why else {
        return Ok(Outcome::Same);
    };
    let year = if said.year == 0 {
        String::new()
    } else {
        said.year.to_string()
    };
    let got = via_imdb(x, row.kind, &row.name, &year, Some(&people)).await;
    let got = pass.heard(x, got.map(|m| m.unwrap_or(Match::None))).await?;
    // TMDB has to name the same title of IMDb.
    let Some(answer @ Match::Found(_)) = got else {
        return Ok(Outcome::Same);
    };
    if !matches!(&answer, Match::Found(m) if m.imdb_id.as_deref() == Some(better.imdb_id.as_str()))
    {
        return Ok(Outcome::Same);
    }
    let own = x.with_db(|c| own_of(c, &row.id))?;
    let basis = Basis {
        year: &year,
        genres: &[],
        countries: &[],
        poster: own.poster.as_deref(),
        overview: None,
    };
    if !put(x, row, &answer, Some(&basis.with(&answer)), By::Pass).await? {
        return Ok(Outcome::Same);
    }
    crate::log(json!({
        "event": "imdb_corrected", "id": row.id, "was": imdb_id, "now": better.imdb_id, "why": why
    }));
    Ok(Outcome::Matched)
}

/// Why IMDb's pick is right and the current match is not; the inner None: that cannot be said. The outer
/// None: a value that is not read exactly.
fn is_wrong<W>(
    x: &Run<'_, W>,
    index: &ImdbIndex,
    (row, imdb_id): (&Row, &str),
    said: &Stated,
    better: &ImdbMatch,
) -> Option<Option<&'static str>> {
    if !said.directors.is_empty() || !said.cast.is_empty() {
        // The people decide: shared with IMDb's pick, and none with the current title, whose people IMDb knows.
        if !matches!(better.evidence, Evidence::Director | Evidence::Cast) {
            return Some(None);
        }
        let id = parse_year(imdb_id.get(2..).unwrap_or_default())?;
        let credits = index.credits_of(&[id])?;
        let credits = credits.get(&id).map(Vec::as_slice);
        let now = people_evidence(&said.directors, &said.cast, credits);
        return Some(now.is_some_and(|n| n.score <= 0).then_some("people"));
    }
    // No people: the provider's year, else the name. IMDb's pick is the title by its own name, and the
    // current one by none of its names.
    let now = index.title_years(imdb_id)?;
    let pick = index.title_years(&better.imdb_id)?;
    let is_series = row.kind == Kind::Series;
    let name_year = title_year_of(x.rules, &row.name)?;
    if year_decides(is_series, said.year, name_year, now, pick, better.votes) {
        return Some(Some("year"));
    }
    if !better.own_name || better.votes < 20 {
        return Some(None);
    }
    let fits = index.name_fits(x.rules, &row.name, imdb_id)?;
    Some((fits == Some(false)).then_some("name"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrich_fixups::tests::{
        Index, NOW, Stand, away, database, dump, film, run, search, title,
    };
    use crate::enrich_run::{LOCAL_CATEGORY, NO_ANSWER_LIMIT};
    use crate::title_clean::Rules;

    fn found(id: i64, name: &str) -> Vec<Value> {
        vec![
            json!({ "to": "tmdb", "ask": search("movie", name), "json": { "results": [{ "id": id, "title": name }] } }),
            json!({ "to": "tmdb", "ask": film(id), "json": { "id": id, "title": name } }),
        ]
    }

    #[tokio::test]
    async fn a_fix_without_an_answer_changes_no_version() {
        let rules = Rules::new(None);
        let row = |id: &str, name: &str| {
            title(
                id,
                json!({ "name": name, "groupKey": "g", "tmdbId": 5, "tmdbIdLocked": 5, "source": "tmdb", "overview": "o" }),
            )
        };
        let kept = json!([{ "key": "tmdb_movie_1", "value": "{\"tmdbId\":5}", "expiresAt": "2026-12-01 08:00:00.000 +00:00" }]);
        let db = database(&json!({
            "content_meta": [row("movie_1", "Glass Orchard"), row("movie_2", "Copper Moon")], "xtream_cache": kept,
        }));
        let before = dump(&db);
        // The first version gets its answer, the second does not.
        let web = Stand::new(NOW, &found(500, "Glass Orchard"), Some(away()));
        let done = fix_match(&run(&web, &db, &rules), "movie_1", None).await;
        assert!(matches!(done, Err(NotFixed::NoAnswer)), "{done:?}");
        assert_eq!(dump(&db), before);
        let done = fix_match(&run(&web, &db, &rules), "movie_1", Some(7)).await;
        assert!(matches!(done, Err(NotFixed::NoAnswer)), "{done:?}");
        assert_eq!(dump(&db), before);
    }

    #[tokio::test]
    async fn a_pass_with_more_than_a_few_titles_unanswered_is_not_finished() {
        let rules = Rules::new(None);
        let db = database(&json!({}));
        let web = Stand::new(NOW, &[], Some(json!({ "json": {} })));
        let x = run(&web, &db, &rules);
        // (answered, then unanswered): up to ten, or one in fifty.
        for (answered, unanswered, is_finished) in [
            (0, 10, true),
            (0, 11, false),
            (989, 20, true),
            (929, 21, false),
        ] {
            let mut pass = Pass::new("test");
            for _ in 0..answered {
                pass.heard(&x, Ok(Match::None)).await.unwrap();
            }
            for _ in 0..unanswered {
                pass.heard(&x, Ok(Match::NoAnswer)).await.unwrap();
            }
            assert!(!pass.asks.is_stopped(), "TMDB answers /configuration");
            assert_eq!(pass.is_finished(&x).await, is_finished, "{unanswered}");
        }
    }

    #[tokio::test]
    async fn a_title_pinned_meanwhile_is_not_written() {
        let rules = Rules::new(None);
        let db = database(&json!({
            "content_meta": [title("movie_1", json!({})), title("movie_2", json!({ "portalCategoryId": "local" })), title("movie_L3", json!({ "portalCategoryId": "local" }))],
            "local_items": [{ "id": 3, "tmdbIdLocked": 9 }],
        }));
        let web = Stand::new(NOW, &[], Some(away()));
        let x = run(&web, &db, &rules);
        let read = |c: &mut Connection| rows(c, "1 ORDER BY m.id", []);
        let titles = x.with_db(read).unwrap();
        x.with_db(|c| {
            c.execute(
                "UPDATE content_meta SET tmdbIdLocked = 7 WHERE id = 'movie_1'",
                [],
            )
        })
        .unwrap();
        let before = dump(&db);
        let basis = Portal::none();
        let own = Own::default();
        let none = basis.basis(&own).with(&Match::None);
        for (row, is_written) in titles.iter().zip([false, true, false]) {
            let done = put(&x, row, &Match::None, Some(&none), By::Pass).await;
            assert_eq!(done.unwrap(), is_written, "{}", row.id);
        }
        let after = dump(&db);
        for pinned in [0, 2] {
            assert_eq!(
                after["content_meta"][pinned],
                before["content_meta"][pinned]
            );
        }
        assert_eq!(after["xtream_cache"].len(), 1);
    }

    #[tokio::test]
    async fn without_an_index_the_jobs_do_nothing() {
        let rules = Rules::new(None);
        let db = database(&json!({ "content_meta": [title("movie_1", json!({}))] }));
        let before = dump(&db);
        let web = Stand::new(NOW, &[], Some(away()));
        let x = run(&web, &db, &rules);
        for done in [imdb_unmatched(&x, 5).await, imdb_verify(&x, 5).await] {
            assert_eq!(done.unwrap(), Summary::off());
        }
        assert_eq!(dump(&db), before);
        assert!(web.asked().is_empty());
    }

    #[tokio::test]
    async fn a_correction_ends_when_tmdb_is_away_and_goes_on_from_there() {
        let rules = Rules::new(None);
        let many = NO_ANSWER_LIMIT as usize + 5;
        let row = |n: usize| {
            title(
                &format!("movie_{:02}", n),
                json!({ "name": "Glass Orchard", "tmdbId": 5, "source": "tmdb", "imdbId": "tt0000902", "overview": "o" }),
            )
        };
        let titles: Vec<Value> = (1..=many).map(row).collect();
        let list: Vec<Value> = (1..=many)
            .map(|n| json!({ "stream_id": format!("{n:02}"), "year": "2019" }))
            .collect();
        let db = database(&json!({
            "content_meta": titles,
            "xtream_cache": [{ "key": "vod_streams_1", "value": json!(list).to_string(), "expiresAt": "2026-12-23 08:00:00.000 +00:00" }],
        }));
        let index = Index::new(
            "CREATE TABLE titles (id INTEGER PRIMARY KEY, kind INTEGER, year INTEGER, endYear INTEGER, votes INTEGER, rating INTEGER);
             CREATE TABLE names (key TEXT, id INTEGER, own INTEGER); CREATE TABLE credits (id INTEGER PRIMARY KEY, d BLOB); CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT);
             INSERT INTO titles VALUES (901, 1, 2019, 0, 500, 70), (902, 1, 1999, 0, 500, 70);
             INSERT INTO names VALUES ('glass orchard', 901, 1), ('copper moon', 902, 1); INSERT INTO meta VALUES ('builtAt', '77');",
        );
        let opened = index.open();
        let before = dump(&db);
        let cursor = || held_cursor(&db);
        let nothing = json!({ "ask": "/find/tt0000901?external_source=imdb_id", "json": { "movie_results": [] } });
        let alive = json!({ "ask": "/configuration", "json": {} });
        let away_or_refused = [away(), json!({ "status": 500 })];
        // (answers, then, a run's limit) -> (looked at, stopped, the cursor after it)
        let runs = [
            // Two answers, then ten without one: it stands at the second, not at the twelfth.
            (
                vec![nothing.clone(), nothing],
                0,
                100,
                (many, true, "movie_02\""),
            ),
            (vec![], 0, 100, (many - 2, true, "movie_02\"")),
            // Fewer than ten, and TMDB is away.
            (vec![], 0, 3, (3, true, "movie_02\"")),
            // Refused one by one: they are asked for once more, but do not hold up the others for good.
            (
                vec![alive.clone()],
                1,
                3,
                (3, false, "movie_02\",\"held\":1"),
            ),
            // Away does not count.
            (vec![], 0, 3, (3, true, "movie_02\",\"held\":1")),
            (vec![alive], 1, 3, (3, false, "movie_05\"")),
        ];
        for (answers, then, limit, (looked, is_stopped, after)) in runs {
            let web = Stand::new(NOW, &answers, Some(away_or_refused[then].clone()));
            let x = Run {
                imdb: Some(&opened),
                ..run(&web, &db, &rules)
            };
            let done = imdb_verify(&x, limit).await.unwrap();
            assert_eq!((done.looked, done.is_stopped), (looked, is_stopped));
            assert_eq!(done.matched, 0);
            assert_eq!(cursor(), format!("{{\"builtAt\":77,\"after\":\"{after}}}"));
        }
        let after = dump(&db);
        assert_eq!(after["content_meta"], before["content_meta"]);
        assert_eq!(after["xtream_cache"], before["xtream_cache"]);
    }

    /// An answer for a later title does not take the cursor past the one that got none.
    #[tokio::test]
    async fn the_cursor_waits_before_a_title_that_could_not_be_dealt_with() {
        let titles: Vec<Row> = ["movie_1", "movie_2", "movie_3"]
            .map(|id| Row {
                id: id.into(),
                kind: Kind::Movie,
                name: "Glass Orchard".into(),
                year: "2019".into(),
                tmdb_id: None,
                category: None,
            })
            .into();
        let rules = Rules::new(None);
        let db = database(&json!({}));
        let web = Stand::new(NOW, &[], Some(json!({ "json": {} })));
        let x = run(&web, &db, &rules);
        for is_unstored in [false, true] {
            let mut pass = Pass::new("test");
            let mut turn = Turn::new(&titles, 3, String::new());
            for (n, row) in titles.iter().enumerate() {
                let got = match (n, is_unstored) {
                    (1, true) => Err(Trouble::Database(rusqlite::Error::InvalidQuery)),
                    (1, false) => {
                        pass.heard(&x, Ok(Match::NoAnswer)).await.unwrap();
                        Ok(Outcome::Same)
                    }
                    _ => {
                        pass.heard(&x, Ok(Match::None)).await.unwrap();
                        Ok(Outcome::Same)
                    }
                };
                assert!(turn.take(&mut pass, &row.id, got));
            }
            let cursor = Cursor {
                key: VERIFY_CURSOR,
                built_at: 77,
                stored: None,
                after: String::new(),
                held: 0,
            };
            turn.end(&x, &cursor, &pass).await.unwrap();
            let want = "{\"builtAt\":77,\"after\":\"movie_1\",\"held\":1}";
            assert_eq!(held_cursor(&db), want, "{is_unstored}");
        }
    }

    fn held_cursor(db: &Mutex<Connection>) -> String {
        let c = db.lock().unwrap();
        get_config(&c, VERIFY_CURSOR).unwrap().unwrap()
    }

    #[test]
    fn my_library_is_not_fixed_here() {
        let db = database(&json!({
            "content_meta": [title("movie_1", json!({ "groupKey": "g", "portalCategoryId": null })), title("movie_L2", json!({ "groupKey": "g", "portalCategoryId": LOCAL_CATEGORY })), title("movie_3", json!({ "groupKey": "g" }))],
        }));
        let c = db.lock().unwrap();
        let ids = |id: &str| -> Vec<String> {
            let found = versions(&c, id).unwrap().into_iter();
            found.map(|r| r.id).collect()
        };
        assert_eq!(ids("movie_1"), ["movie_1", "movie_3"]);
        assert!(ids("movie_L2").is_empty() && ids("movie_9").is_empty());
    }
}
