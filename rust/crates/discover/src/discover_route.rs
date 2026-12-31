//! Discover's routes, the cast pages and My List, as Node's routes/discover/index.ts answers
//! them: this reads the request, asks the module that does the work (discover_index.rs,
//! cards.rs, person.rs, people_search.rs, similar.rs, viewer.rs) and writes the envelope.
//!
//! Held between requests: the Discover index and the People tab's columns, both made in the
//! background (`refresh`) when what they are made from changes. While a new index is being made
//! the previous one answers, and such an answer is never kept for a year.
//!
//! Left to Node (None): a request with anything unusual in it, no active profile, and whatever
//! those modules leave to it.

use crate::cards::{CardCtx, cards, channel_logo, hidden_keys, variants};
use crate::catalog_page::{ImageCtx, proxied_image_url};
use crate::catalog_route::{Catalog, decoded};
use crate::discover_index::{Browse, DiscoverIndex, Facet, TagKind};
use crate::home::HomeRows;
use crate::home_facts::{Facts, Named, Online};
use crate::js_json::JsObject;
use crate::left_to_node::why;
use crate::outcome::{Outcome, reply};
use crate::people_search::{Extras, Hit};
use crate::person::Found;
use crate::title_clean::Edits;
use crate::viewer::{Added, Recommend};
use hyper::{Method, StatusCode};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

/// routes/discover/index.ts PAGE_SIZE, FEATURED_TITLES and the People tab's page.
const PAGE_SIZE: usize = 40;
const FEATURED_TITLES: usize = 24;
const PEOPLE_PAGE: usize = 60;
const SIMILAR: usize = 20;
const MAX_ROWS: usize = 12;
/// metaEnrichment.ts UNCATEGORIZED_GENRE.
const UNCATEGORIZED: &str = "Uncategorized";
/// channelNames.ts PLATFORMS: offered as channels though never in Live TV.
const PLATFORMS: [&str; 7] = [
    "Zee5",
    "SonyLIV",
    "JioHotstar",
    "Voot",
    "Aha",
    "Sun NXT",
    "Urdu TV",
];
/// The index is not made again sooner than this after the last time (enrichment writes titles
/// all the time while it runs).
const INDEX_REST: Duration = Duration::from_secs(60);
/// The online lists' titles are looked up this far apart at the least, and after a look-up that failed
/// from the first of these to the second.
const NAMES_REST: Duration = Duration::from_secs(600);
const NAMES_AGAIN: (Duration, Duration) = (Duration::from_secs(30), Duration::from_secs(3600));

#[derive(Clone, Debug, PartialEq)]
enum What {
    Home,
    Facets,
    Browse {
        tags: Vec<(TagKind, String)>,
        exclude: Vec<(TagKind, String)>,
        language: Option<String>,
        min_imdb: Option<f64>,
        page: usize,
    },
    Rows(Vec<String>),
    Similar(String),
    Variants(String),
    Recommendations,
    Person(i64),
    PeopleSearch {
        query: String,
        limit: usize,
    },
    People {
        role: String,
        kind: String,
        page: usize,
    },
    /// Continue Watching.
    Progress,
    MyList,
    MyListIds,
    NotInterested,
    Watched,
    Add(String),
    Remove(String),
}

/// A request for one of these routes.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    what: What,
    /// `type` as given; only "movie" and "series" mean anything.
    kind: Option<String>,
    version: Option<String>,
}

/// How an answer may be kept (httpCaching.ts RULES, or the route's own header).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kept {
    /// Seconds; a year at the version it was asked at.
    Seconds(u32),
    /// `private, no-store`.
    Never,
    /// No rule: hapi's `no-cache`.
    Plain,
    /// Its own ETag; a year at the viewer's Home version.
    Tagged,
}

fn content_id(id: &str) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-');
    id.strip_prefix("movie_")
        .or_else(|| id.strip_prefix("series_"))
        .is_some_and(|r| (1..=120).contains(&r.len()) && r.bytes().all(word))
}

/// `Number(text)` for a plain whole number; None for anything else.
fn whole(text: &str) -> Option<usize> {
    (!text.is_empty() && text.len() <= 6 && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// `split(",").map(trim).filter(Boolean)`.
fn parts(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .collect()
}

impl Asked {
    /// The request, when it is one of these and this reads it as hapi and the route do.
    pub fn read(method: &Method, path: &str, query: Option<&str>) -> Option<Asked> {
        let own = path.strip_prefix("/api/user/list/").filter(|r| *r != "ids");
        if let Some(id) = own {
            // Node refuses an id that is not one: its answer.
            if query.is_some() || !content_id(id) {
                return None;
            }
            let what = match *method {
                Method::PUT => What::Add(id.into()),
                Method::DELETE => What::Remove(id.into()),
                _ => return None,
            };
            return Some(Asked {
                what,
                kind: None,
                version: None,
            });
        }
        if *method != Method::GET {
            return None;
        }
        if crate::progress::Asked::read(path, query).is_some() {
            return Some(Asked {
                what: What::Progress,
                kind: None,
                version: None,
            });
        }
        let person = path.strip_prefix("/api/v2/people/");
        let known: &[&str] = match path {
            "/api/v2/home" | "/api/v2/discover/facets" | "/api/v2/discover/recommendations" => {
                &["type"]
            }
            "/api/v2/discover/browse" => &[
                "type", "genre", "notGenre", "country", "theme", "network", "language", "minImdb",
                "page",
            ],
            "/api/v2/discover/rows" => &["type", "genres"],
            "/api/v2/discover/similar" | "/api/v2/discover/variants" => &["id"],
            "/api/v2/search/people" => &["q", "limit"],
            "/api/v2/people" => &["role", "kind", "page"],
            "/api/user/list"
            | "/api/user/list/ids"
            | "/api/user/hidden/cards"
            | "/api/user/watched" => &[],
            _ if person.is_some() => &[],
            _ => return None,
        };
        let mut given: HashMap<&str, String> = HashMap::new();
        for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=')?;
            if key != "v" && !known.contains(&key) {
                return None;
            }
            // A repeated name is a list to hapi.
            if given.insert(key, decoded(value)?).is_some() {
                return None;
            }
        }
        let text = |key: &str| given.get(key).filter(|v| !v.is_empty()).cloned();
        let page = || match given.get("page") {
            None => Some(1),
            Some(p) => whole(p).map(|n| n.max(1)),
        };
        let what = match path {
            "/api/v2/home" => What::Home,
            "/api/v2/discover/facets" => What::Facets,
            "/api/v2/discover/recommendations" => What::Recommendations,
            "/api/v2/discover/browse" => {
                let genres = |key: &str| {
                    let mut list = parts(&text(key).unwrap_or_default());
                    list.sort();
                    list.into_iter()
                        .map(|v| (TagKind::Genre, v))
                        .collect::<Vec<_>>()
                };
                let mut tags = genres("genre");
                for (key, kind) in [
                    ("country", TagKind::Country),
                    ("theme", TagKind::Theme),
                    ("network", TagKind::Network),
                ] {
                    tags.extend(text(key).map(|v| (kind, v)));
                }
                let min_imdb = match text("minImdb") {
                    None => None,
                    Some(v) => {
                        let plain = v.len() <= 6
                            && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                            && v.starts_with(|c: char| c.is_ascii_digit())
                            && !v.ends_with('.');
                        let n: f64 = plain.then(|| v.parse().ok()).flatten()?;
                        (n > 0.0).then(|| n.min(10.0))
                    }
                };
                What::Browse {
                    tags,
                    exclude: genres("notGenre"),
                    language: text("language"),
                    min_imdb,
                    page: page()?,
                }
            }
            "/api/v2/discover/rows" => {
                let mut genres: Vec<String> = Vec::new();
                for g in parts(&text("genres").unwrap_or_default()) {
                    if !genres.contains(&g) {
                        genres.push(g);
                    }
                }
                genres.truncate(MAX_ROWS);
                What::Rows(genres)
            }
            "/api/v2/discover/similar" => What::Similar(text("id").filter(|i| content_id(i))?),
            "/api/v2/discover/variants" => What::Variants(text("id")?),
            "/api/v2/search/people" => {
                let mut query = given.get("q").cloned().unwrap_or_default();
                // `slice(0, 100)`, in UTF-16 units.
                let mut units = 0;
                let is_over = |c: char| {
                    units += c.len_utf16();
                    units > 100
                };
                if let Some(end) = query.find(is_over) {
                    query.truncate(end);
                }
                let limit = match given.get("limit") {
                    None => 30,
                    Some(l) => match whole(l)? {
                        0 => 30,
                        n => n.min(60),
                    },
                };
                What::PeopleSearch { query, limit }
            }
            "/api/v2/people" => {
                let role = given.get("role").cloned().unwrap_or_else(|| "all".into());
                let kind = given.get("kind").cloned().unwrap_or_else(|| "all".into());
                let roles = ["all", "actor", "actress", "director", "creator", "writer"];
                if !roles.contains(&role.as_str())
                    || !["all", "movie", "series"].contains(&kind.as_str())
                {
                    return None;
                }
                What::People {
                    role,
                    kind,
                    page: page()?.min(10_000),
                }
            }
            "/api/user/list" => What::MyList,
            "/api/user/list/ids" => What::MyListIds,
            "/api/user/hidden/cards" => What::NotInterested,
            "/api/user/watched" => What::Watched,
            _ => {
                let id = person?;
                let plain = !id.starts_with('0') && id.len() <= 15;
                let digits = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
                What::Person((plain && digits).then(|| id.parse().ok()).flatten()?)
            }
        };
        Some(Asked {
            what,
            kind: text("type"),
            version: given.get("v").cloned(),
        })
    }

    pub fn kept(&self) -> Kept {
        match self.what {
            What::Home => Kept::Tagged,
            What::Facets | What::PeopleSearch { .. } => Kept::Seconds(300),
            What::Browse { .. } | What::Rows(_) | What::Recommendations => Kept::Seconds(60),
            What::Variants(_) | What::Person(_) => Kept::Seconds(600),
            What::MyList | What::MyListIds | What::NotInterested | What::Watched => Kept::Never,
            What::Similar(_)
            | What::People { .. }
            | What::Progress
            | What::Add(_)
            | What::Remove(_) => Kept::Plain,
        }
    }

    /// httpCaching.ts PERSONAL_PATHS: kept by the viewer's Home version, not the catalog's.
    pub fn personal(&self) -> bool {
        matches!(
            self.what,
            What::Home | What::Rows(_) | What::Recommendations
        )
    }

    pub fn pins_at(&self) -> Option<&str> {
        self.version.as_deref()
    }

    /// The person whose page is asked for.
    pub fn person(&self) -> Option<i64> {
        match self.what {
            What::Person(id) => Some(id),
            _ => None,
        }
    }

    /// Changes something: it needs the connection that writes.
    pub fn writes(&self) -> bool {
        matches!(self.what, What::Add(_) | What::Remove(_))
    }
}

/// What the answers need besides the database.
pub struct Ctx<'a> {
    pub images: ImageCtx<'a>,
    pub title_words: Option<&'a Edits>,
    /// The stamp's channelLogos and liveChannels.
    pub logos: &'a HashMap<String, String>,
    pub live: &'a [String],
    pub user: i64,
    /// Changes whenever this viewer's Home may (the stamp's Home version for them).
    pub home_version: Option<&'a str>,
    /// The online lists Home uses, as Node last sent them.
    pub online: Option<Arc<Online>>,
    pub now_ms: u64,
    /// TMDB was asked for the person of this page, when it was time to: what is stored is what there is.
    pub is_person_asked: bool,
    /// Set when Home needs online lists Node has not sent: the countries to ask it for.
    pub wanted: std::cell::RefCell<Option<Vec<String>>>,
}

/// What an index was made from: the latest change to what it reads, the active profile, the
/// title words.
#[derive(Clone, PartialEq)]
struct MadeFrom {
    change: i64,
    profile: Option<i64>,
    words: Option<Edits>,
}

struct Index {
    index: Arc<DiscoverIndex>,
    /// What Home's rows read of every title; None: Home stays with Node.
    facts: Option<Arc<Facts>>,
    from: MadeFrom,
    /// The latest change to a title then.
    titles: i64,
}

/// The titles the online lists give by name. They outlive the index: Home uses the old ones until new
/// ones are looked up.
#[derive(Default)]
struct Names {
    named: Option<Arc<Named>>,
    /// Moves when a look-up gave something else than the one before: Homes made with those are old.
    version: u64,
    /// The lists they cover, and the latest change to a title when they were looked up.
    of: Option<Arc<Online>>,
    titles: i64,
    /// When they were last looked up, or could not be; how often in a row they could not.
    at: Option<Instant>,
    failures: u32,
}

impl Names {
    /// No new look-up before this has passed since the last.
    fn rest(&self) -> Duration {
        let (first, most) = NAMES_AGAIN;
        match self.failures {
            0 => NAMES_REST,
            n => (first * 2u32.pow((n - 1).min(10))).min(most),
        }
    }

    fn covers(&self, online: &Arc<Online>) -> bool {
        self.of.as_ref().is_some_and(|of| Arc::ptr_eq(of, online))
            || self.named.as_ref().is_some_and(|n| n.covers(online))
    }
}

struct People {
    extras: Arc<Extras>,
    /// The latest change to a person when they were read (a gender filled in, a role count).
    change: i64,
    at: Instant,
}

/// A viewer's Home rows: made for this Home version and index change, with these names (`Names::version`).
struct HomeKept {
    version: String,
    change: i64,
    names: u64,
    rows: Arc<HomeRows>,
}

/// Viewers whose rows are kept (each a few hundred ids).
const MAX_HOMES: usize = 200;

#[derive(Default)]
pub struct Discover {
    /// (user, kind) -> rows. Locked while rows are made, so two never are at once.
    homes: Mutex<HashMap<(i64, String), HomeKept>>,
    index: RwLock<Option<Index>>,
    people: RwLock<Option<People>>,
    /// When the index was last made, or could not be.
    tried: RwLock<Option<(Instant, MadeFrom)>>,
    names: RwLock<Names>,
}

fn latest_change(conn: &Connection, tables: &str) -> Option<i64> {
    conn.prepare_cached(&format!(
        "SELECT IFNULL(MAX(seq), 0) FROM catalog_changes WHERE tbl IN ({tables})"
    ))
    .ok()?
    .query_row([], |r| r.get(0))
    .ok()
}

const INDEX_TABLES: &str = "'title', 'tags', 'genres'";

fn active_profile(conn: &Connection) -> Option<Option<i64>> {
    conn.prepare_cached("SELECT id FROM config_profiles WHERE isActive = 1 LIMIT 1")
        .ok()?
        .query_row([], |r| r.get(0))
        .optional()
        .ok()
}

impl Discover {
    /// Makes the index and the People columns again when what they come from changed, and looks up the
    /// online lists' titles; gives what was made, for the log. Runs in the background, on connections of
    /// its own.
    pub fn refresh(
        &self,
        catalog: &Catalog,
        words: Option<&Edits>,
        online: Option<&Arc<Online>>,
    ) -> Vec<(&'static str, usize)> {
        let mut made = Vec::new();
        if let Some(bytes) = self.refresh_index(catalog, words) {
            made.push(("discover_index", bytes));
        }
        if let Some(bytes) = online.and_then(|online| self.refresh_names(catalog, online)) {
            made.push(("home_names", bytes));
        }
        if let Some(bytes) = self.refresh_people(catalog) {
            made.push(("people", bytes));
        }
        made
    }

    /// Whether the catalog as it is now can be answered from: its file is open, and the index is of this profile.
    pub fn is_ready(&self, catalog: &Catalog, words: Option<&Edits>) -> bool {
        let profile = catalog.read(|conn, file| file.and(active_profile(conn)?));
        let held = self.index.read().unwrap_or_else(PoisonError::into_inner);
        held.as_ref()
            .is_some_and(|i| i.from.profile == profile && i.from.words.as_ref() == words)
    }

    pub fn close(&self) {
        *self.index.write().unwrap_or_else(PoisonError::into_inner) = None;
        *self.people.write().unwrap_or_else(PoisonError::into_inner) = None;
        self.homes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        *self.tried.write().unwrap_or_else(PoisonError::into_inner) = None;
        let mut names = self.names.write().unwrap_or_else(PoisonError::into_inner);
        *names = Names {
            version: names.version + 1,
            ..Names::default()
        };
    }

    /// Looks the lists' titles up when a list has a new name or a title changed, and not before the rest
    /// is over: it reads all titles. Lists without names (not fetched yet) are no reason, and start no rest.
    fn refresh_names(&self, catalog: &Catalog, online: &Arc<Online>) -> Option<usize> {
        if !online.has_names() {
            return None;
        }
        let (index, facts, titles) = {
            let held = self.index.read().unwrap_or_else(PoisonError::into_inner);
            let i = held.as_ref()?;
            (i.index.clone(), i.facts.clone()?, i.titles)
        };
        {
            let names = self.names.read().unwrap_or_else(PoisonError::into_inner);
            let is_resting = names.at.is_some_and(|at| at.elapsed() < names.rest());
            if is_resting || (names.titles == titles && names.covers(online)) {
                return None;
            }
        }
        let conn = catalog.open().ok();
        let named = conn.and_then(|conn| Named::build(&conn, &*index, &facts, online));
        let mut names = self.names.write().unwrap_or_else(PoisonError::into_inner);
        names.at = Some(Instant::now());
        let Some(named) = named else {
            names.failures += 1;
            return None;
        };
        let bytes = named.bytes();
        let is_same = names.named.as_deref() == Some(&named);
        *names = Names {
            named: Some(Arc::new(named)),
            version: names.version + u64::from(!is_same),
            of: Some(online.clone()),
            titles,
            at: names.at,
            failures: 0,
        };
        Some(bytes)
    }

    /// The rest between two look-ups is over.
    #[cfg(test)]
    pub(crate) fn names_have_rested(&self) {
        self.names.write().unwrap().at = None;
    }

    /// A title changed since the last look-up.
    #[cfg(test)]
    pub(crate) fn names_are_old(&self) {
        self.names.write().unwrap().titles -= 1;
    }

    /// The Home kept for this viewer, of all kinds of titles.
    #[cfg(test)]
    pub(crate) fn home_kept(&self, user: i64) -> Option<Arc<HomeRows>> {
        let homes = self.homes.lock().unwrap();
        homes.get(&(user, "all".into())).map(|h| h.rows.clone())
    }

    fn refresh_index(&self, catalog: &Catalog, words: Option<&Edits>) -> Option<usize> {
        let from = catalog.read(|conn, _| {
            Some(MadeFrom {
                change: latest_change(conn, INDEX_TABLES)?,
                profile: active_profile(conn)?,
                words: words.cloned(),
            })
        })?;
        {
            let tried = self.tried.read().unwrap_or_else(PoisonError::into_inner);
            if let Some((at, last)) = tried.as_ref() {
                let only_titles = last.profile == from.profile && last.words == from.words;
                if *last == from || (only_titles && at.elapsed() < INDEX_REST) {
                    return None;
                }
            }
        }
        let rules = catalog.rules(words);
        let conn = catalog.open().ok()?;
        let (built, titles) = {
            let tx = conn.unchecked_transaction().ok()?;
            let titles = latest_change(&tx, "'title'")?;
            let is_alone = crate::rust_switch::is_on();
            let built =
                crate::discover_index::build(&tx, &rules, from.profile, is_alone).map(|index| {
                    let facts = Facts::build(&tx, &index, is_alone);
                    (index, facts)
                });
            (built, titles)
        };
        *self.tried.write().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), from.clone()));
        // One that could not be made: Node answers until something changes.
        let index = built.map(|(index, facts)| Index {
            index: Arc::new(index),
            facts: facts.map(Arc::new),
            from,
            titles,
        });
        let bytes = index
            .as_ref()
            .map(|i| i.index.bytes() + i.facts.as_ref().map_or(0, |f| f.bytes()));
        *self.index.write().unwrap_or_else(PoisonError::into_inner) = index;
        bytes
    }

    fn refresh_people(&self, catalog: &Catalog) -> Option<usize> {
        let (file, change) = catalog.read(|conn, file| {
            Some((file?.clone(), latest_change(conn, "'person', 'credits'")?))
        })?;
        {
            let have = self.people.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(p) = have.as_ref()
                && p.extras.snapshot == file.version
                && (p.change == change || p.at.elapsed() < 10 * INDEX_REST)
            {
                return None;
            }
        }
        let conn = catalog.open().ok()?;
        let extras = crate::people_search::load_extras(&file, &conn)?;
        let bytes = extras.bytes();
        *self.people.write().unwrap_or_else(PoisonError::into_inner) = Some(People {
            extras: Arc::new(extras),
            change,
            at: Instant::now(),
        });
        Some(bytes)
    }

    /// This viewer's Home rows, kept until their Home version, the index or the lists' titles move. Made on
    /// a connection of its own: it reads for longer than a page. And whether an app may keep them for a
    /// year: not while the lists' titles are still to be looked up, or were before a title changed.
    fn home_rows(
        &self,
        catalog: &Catalog,
        asked: &Asked,
        ctx: &Ctx,
        profile: i64,
    ) -> Option<(Arc<HomeRows>, bool)> {
        let version = ctx.home_version?;
        let (index, facts, change, titles) = {
            let held = self.index.read().unwrap_or_else(PoisonError::into_inner);
            let Some(i) = held.as_ref() else {
                return why("index_missing");
            };
            if i.from.profile != Some(profile) || i.from.words.as_ref() != ctx.title_words {
                return why("index_missing");
            }
            (i.index.clone(), i.facts.clone()?, i.from.change, i.titles)
        };
        let kind = asked
            .kind
            .as_deref()
            .filter(|k| matches!(*k, "movie" | "series"));
        let key = (ctx.user, kind.unwrap_or("all").to_string());
        let mut homes = self.homes.lock().unwrap_or_else(PoisonError::into_inner);
        let (named, names, are_newest) = {
            let names = self.names.read().unwrap_or_else(PoisonError::into_inner);
            (names.named.clone(), names.version, names.titles == titles)
        };
        // Without names in the lists there is nothing to be old.
        let needs_names = ctx.online.as_ref().is_none_or(|online| online.has_names());
        let may_keep = |rows: &HomeRows| rows.is_whole && (are_newest || !needs_names);
        if let Some(h) = homes.get(&key)
            && h.version == version
            && h.change == change
            && h.names == names
        {
            return Some((h.rows.clone(), may_keep(&h.rows)));
        }
        let Some(online) = ctx.online.as_ref() else {
            return why("not_ready");
        };
        let conn = catalog.open().ok()?;
        let tx = conn.unchecked_transaction().ok()?;
        let named = named.as_deref();
        let made = crate::home::make(
            &tx, &index, &facts, named, online, ctx.user, profile, kind, ctx.now_ms,
        )?;
        let rows = match made {
            crate::home::Made::Rows(rows) => Arc::new(rows),
            crate::home::Made::Wanted(countries) => {
                ctx.wanted.replace(Some(countries));
                return why("online_expired");
            }
        };
        if homes.len() >= MAX_HOMES {
            homes.clear();
        }
        homes.insert(
            key,
            HomeKept {
                version: version.to_string(),
                change,
                names,
                rows: rows.clone(),
            },
        );
        let may_keep = may_keep(&rows);
        Some((rows, may_keep))
    }

    /// The answer, and whether it is from the catalog as it is now (else it must not be kept
    /// for a year).
    pub fn answer(&self, catalog: &Catalog, asked: &Asked, ctx: &Ctx) -> Option<(Outcome, bool)> {
        let index = {
            let held = self.index.read().unwrap_or_else(PoisonError::into_inner);
            held.as_ref().map(|i| (i.index.clone(), i.from.clone()))
        };
        let extras = {
            let held = self.people.read().unwrap_or_else(PoisonError::into_inner);
            held.as_ref().map(|p| p.extras.clone())
        };
        let rules = catalog.rules(ctx.title_words);
        let (home, may_keep) = if asked.what == What::Home {
            let Some(profile) = catalog.read(|conn, _| active_profile(conn))? else {
                return why("no_profile");
            };
            let (rows, may_keep) = self.home_rows(catalog, asked, ctx, profile)?;
            (Some(rows), may_keep)
        } else {
            (None, true)
        };
        // People search answers from the snapshot file: not the catalog as it is now once a
        // person or a credit changed since.
        let from_file = matches!(asked.what, What::PeopleSearch { .. } | What::People { .. });
        catalog.read(|conn, file| {
            let Some(profile) = active_profile(conn)? else {
                return why("no_profile");
            };
            let current = match &index {
                None => false,
                Some((_, from)) => {
                    from.profile == Some(profile)
                        && from.words.as_ref() == ctx.title_words
                        && from.change == latest_change(conn, INDEX_TABLES)?
                }
            };
            let index = index
                .as_ref()
                .filter(|(_, from)| {
                    from.profile == Some(profile) && from.words.as_ref() == ctx.title_words
                })
                .map(|(i, _)| i.as_ref());
            let work = Work {
                conn,
                profile,
                index,
                kind: asked.kind.as_deref(),
                ctx,
                cards: CardCtx {
                    images: ImageCtx { ..ctx.images },
                    rules: &rules,
                    logos: ctx.logos,
                    profile_id: Some(profile),
                    media_ids: catalog.media_ids(),
                },
            };
            let uses_index = matches!(
                asked.what,
                What::Home
                    | What::Facets
                    | What::Browse { .. }
                    | What::Rows(_)
                    | What::Similar(_)
                    | What::Recommendations
            );
            if uses_index && index.is_none() {
                return why("index_missing");
            }
            if from_file && file.is_none() {
                return why("not_ready");
            }
            let current = if from_file {
                latest_change(conn, "'person', 'credits', 'title'")? <= file?.version
            } else {
                (current && may_keep) || !uses_index
            };
            let json = match &asked.what {
                What::Home => work.home(home.as_ref()?)?,
                What::Facets => work.facets()?,
                What::Browse {
                    tags,
                    exclude,
                    language,
                    min_imdb,
                    page,
                } => work.browse(&Browse {
                    kind: work.kind,
                    language: language.as_deref(),
                    tags,
                    exclude,
                    hidden: &hidden_keys(conn)?,
                    min_imdb: *min_imdb,
                    page: *page,
                    page_size: PAGE_SIZE,
                })?,
                What::Rows(genres) => work.rows(genres)?,
                What::Similar(id) => {
                    let ids = crate::similar::similar(conn, work.index?, id, SIMILAR)?;
                    format!(r#"{{"data":{}}}"#, work.cards(&ids)?)
                }
                What::Variants(id) => variants(conn, id, &hidden_keys(conn)?, &work.cards)?,
                What::Recommendations => work.recommendations()?,
                What::Person(id) => match work.person(*id)? {
                    Some(json) => json,
                    None => {
                        let unknown = r#"{"error":"Unknown person"}"#.to_string();
                        return Some((reply(StatusCode::NOT_FOUND, unknown), true));
                    }
                },
                What::PeopleSearch { query, limit } => {
                    let found = crate::people_search::search(file?, query, *limit)?;
                    work.people_search(found)?
                }
                What::People { role, kind, page } => {
                    let Some(extras) = extras.as_deref() else {
                        return why("not_ready");
                    };
                    work.people(file?, extras, role, kind, *page)?
                }
                What::Progress => {
                    let outcome = crate::progress::progress(conn, ctx.user, &ctx.images)?;
                    return Some((outcome, true));
                }
                What::MyList => {
                    let ids = crate::viewer::my_list(conn, ctx.user, profile)?;
                    format!(r#"{{"data":{}}}"#, work.cards(&ids)?)
                }
                What::MyListIds => crate::viewer::my_list_ids_body(conn, ctx.user, Some(profile))?,
                What::NotInterested => {
                    let ids = crate::viewer::not_interested(conn, ctx.user)?;
                    format!(r#"{{"data":{}}}"#, work.cards(&ids)?)
                }
                What::Watched => {
                    let ids = crate::viewer::watched_ids(conn, ctx.user, Some(profile))?;
                    format!(r#"{{"data":{}}}"#, work.cards(&ids)?)
                }
                What::Add(_) | What::Remove(_) => return None,
            };
            Some((reply(StatusCode::OK, json), current))
        })
    }
}

/// PUT and DELETE /api/user/list/{id}, on the connection that writes.
pub fn write(conn: &mut Connection, asked: &Asked, user: i64, now_ms: u64) -> Option<Outcome> {
    // Without one Node refuses: its answer.
    let Some(profile) = active_profile(conn)? else {
        return why("no_profile");
    };
    let ok = |json: String| Some(reply(StatusCode::OK, json));
    match &asked.what {
        What::Add(id) => match crate::viewer::add_to_list(conn, user, profile, id, now_ms)? {
            Added::New => ok(r#"{"success":true,"added":true}"#.into()),
            Added::Already => ok(r#"{"success":true,"added":false}"#.into()),
            Added::Invalid => None,
            Added::Full => Some(reply(
                StatusCode::CONFLICT,
                r#"{"error":"My List holds at most 1000 titles"}"#.into(),
            )),
        },
        What::Remove(id) => {
            let removed = crate::viewer::remove_from_list(conn, user, profile, id)?;
            ok(format!(r#"{{"success":true,"removed":{removed}}}"#))
        }
        _ => None,
    }
}

/// One request's reads.
struct Work<'a> {
    conn: &'a Connection,
    profile: i64,
    /// None: not made yet, or made for another profile or other title words.
    index: Option<&'a DiscoverIndex>,
    kind: Option<&'a str>,
    ctx: &'a Ctx<'a>,
    cards: CardCtx<'a>,
}

fn json_list(items: &[JsObject]) -> String {
    let texts: Vec<String> = items.iter().map(JsObject::to_json).collect();
    format!("[{}]", texts.join(","))
}

fn quoted(text: &str) -> Option<String> {
    serde_json::to_string(text).ok()
}

impl Work<'_> {
    /// Cards for these ids, as a JSON list.
    fn cards(&self, ids: &[String]) -> Option<String> {
        let list: Vec<JsObject> = cards(self.conn, ids, &self.cards)?
            .into_iter()
            .map(|(_, card)| card)
            .collect();
        Some(json_list(&list))
    }

    fn home(&self, home: &HomeRows) -> Option<String> {
        let mut seen = HashSet::new();
        let ids: Vec<String> = home
            .rows
            .iter()
            .flat_map(|r| &r.ids)
            .filter(|id| seen.insert(id.as_str()))
            .cloned()
            .collect();
        let made: HashMap<String, String> = cards(self.conn, &ids, &self.cards)?
            .into_iter()
            .map(|(id, card)| (id, card.to_json()))
            .collect();
        Some(crate::home::body(home, &made))
    }

    fn facets(&self) -> Option<String> {
        let f = self.index?.facets(self.kind);
        let list = |facets: &mut dyn Iterator<Item = &Facet>| -> Option<String> {
            let texts: Vec<String> = facets
                .map(|f| {
                    Some(format!(
                        r#"{{"value":{},"count":{}}}"#,
                        quoted(&f.value)?,
                        f.count
                    ))
                })
                .collect::<Option<_>>()?;
            Some(format!("[{}]", texts.join(",")))
        };
        // The catch-all goes last.
        let named = f.genres.iter().filter(|g| g.value != UNCATEGORIZED);
        let rest = f.genres.iter().filter(|g| g.value == UNCATEGORIZED);
        let mut networks: Vec<String> = Vec::new();
        if self.kind != Some("movie") {
            for n in &f.networks {
                if !self.ctx.live.contains(&n.value) && !PLATFORMS.contains(&n.value.as_str()) {
                    continue;
                }
                let logo = match channel_logo(&n.value, &self.cards)?.filter(|l| !l.is_empty()) {
                    Some(l) => format!(r#","logo":{}"#, quoted(&l)?),
                    None => String::new(),
                };
                networks.push(format!(
                    r#"{{"value":{},"count":{}{logo}}}"#,
                    quoted(&n.value)?,
                    n.count
                ));
            }
        }
        Some(format!(
            r#"{{"genres":{},"countries":{},"themes":{},"languages":{},"imdbRatings":{},"networks":[{}]}}"#,
            list(&mut named.chain(rest))?,
            list(&mut f.countries.iter())?,
            list(&mut f.themes.iter())?,
            list(&mut f.languages.iter())?,
            list(&mut f.imdb_ratings.iter())?,
            networks.join(",")
        ))
    }

    fn browse(&self, q: &Browse) -> Option<String> {
        let (ids, total) = self.index?.browse(q);
        Some(format!(
            r#"{{"data":{},"page":{},"total_items":{total}}}"#,
            self.cards(&ids)?,
            q.page
        ))
    }

    fn rows(&self, genres: &[String]) -> Option<String> {
        if genres.is_empty() {
            return Some(r#"{"rows":[]}"#.into());
        }
        let index = self.index?;
        let hidden = hidden_keys(self.conn)?;
        let picked: Vec<(Vec<String>, usize)> = genres
            .iter()
            .map(|g| {
                index.browse(&Browse {
                    kind: self.kind,
                    language: None,
                    tags: &[(TagKind::Genre, g.clone())],
                    exclude: &[],
                    hidden: &hidden,
                    min_imdb: None,
                    page: 1,
                    page_size: PAGE_SIZE,
                })
            })
            .collect();
        let mut seen = HashSet::new();
        let ids: Vec<String> = picked
            .iter()
            .flat_map(|(ids, _)| ids)
            .filter(|id| seen.insert(id.as_str()))
            .cloned()
            .collect();
        let made: HashMap<String, String> = cards(self.conn, &ids, &self.cards)?
            .into_iter()
            .map(|(id, card)| (id, card.to_json()))
            .collect();
        let rows: Vec<String> = genres
            .iter()
            .zip(&picked)
            .map(|(genre, (ids, total))| {
                let data: Vec<&str> = ids
                    .iter()
                    .filter_map(|id| made.get(id).map(String::as_str))
                    .collect();
                Some(format!(
                    r#"{{"genre":{},"data":[{}],"page":1,"total_items":{total}}}"#,
                    quoted(genre)?,
                    data.join(",")
                ))
            })
            .collect::<Option<_>>()?;
        Some(format!(r#"{{"rows":[{}]}}"#, rows.join(",")))
    }

    fn recommendations(&self) -> Option<String> {
        let hidden = hidden_keys(self.conn)?;
        let inputs = crate::viewer::recommend_inputs(
            self.conn,
            self.ctx.user,
            Some(self.profile),
            self.kind,
            &hidden,
        )?;
        let q = match inputs {
            Recommend::Nothing(body) => return Some(body),
            Recommend::Rank(q) => q,
        };
        let ids = self
            .index?
            .recommend(&q.genres, &q.languages, self.kind, &q.exclude, PAGE_SIZE);
        if ids.is_empty() {
            return Some(r#"{"data":[]}"#.into());
        }
        Some(format!(
            r#"{{"data":{},"basedOnTitle":{}}}"#,
            self.cards(&ids)?,
            q.based_on
        ))
    }

    /// Cards of a person's titles: each with their roles in it, and without the measured video
    /// (the page does not carry it).
    fn credit_cards(&self, credits: &[&crate::person::Credit]) -> Option<Vec<JsObject>> {
        let ids: Vec<String> = credits.iter().map(|c| c.id.clone()).collect();
        let made = cards(self.conn, &ids, &self.cards)?;
        if made.len() != credits.len() {
            return None;
        }
        Some(
            made.into_iter()
                .zip(credits)
                .map(|((_, mut card), credit)| {
                    card.remove("video");
                    card.set("roles", Some(credit.roles.clone()));
                    card
                })
                .collect(),
        )
    }

    fn find_person(&self, id: i64) -> Option<Found> {
        let hidden = hidden_keys(self.conn)?;
        crate::person::person(self.conn, id, &hidden, &self.ctx.images, self.ctx.now_ms)
    }

    /// Some(None) for an unknown person.
    fn person(&self, id: i64) -> Option<Option<String>> {
        let Found::Person(person) = self.find_person(id)? else {
            return Some(None);
        };
        if person.is_old && !self.ctx.is_person_asked {
            return why("details_old");
        }
        let credits: Vec<_> = person.credits.iter().collect();
        Some(Some(format!(
            r#"{{"person":{},"credits":{}}}"#,
            person.details.to_json(),
            json_list(&self.credit_cards(&credits)?)
        )))
    }

    /// People as the clients read them: photos at this server's address.
    fn hits(&self, people: &[Hit]) -> Option<String> {
        let list: Vec<JsObject> = people
            .iter()
            .map(|hit| {
                let mut o = JsObject::from_js(&hit.json)?;
                if let Some(photo) = &hit.photo {
                    o.set(
                        "photo",
                        Some(quoted(&proxied_image_url(photo, &self.ctx.images)?)?),
                    );
                }
                Some(o)
            })
            .collect::<Option<_>>()?;
        Some(json_list(&list))
    }

    fn people_search(&self, found: crate::people_search::Found) -> Option<String> {
        let mut featured = "null".to_string();
        if let Some((id, name)) = &found.featured
            && let Found::Person(person) = self.find_person(*id)?
            && !person.known_for.is_empty()
        {
            let best: Vec<_> = person
                .known_for
                .iter()
                .take(FEATURED_TITLES)
                .map(|&i| &person.credits[i])
                .collect();
            featured = format!(
                r#"{{"id":{id},"name":{},"credits":{},"total":{}}}"#,
                quoted(name)?,
                json_list(&self.credit_cards(&best)?),
                person.known_for.len()
            );
        }
        Some(format!(
            r#"{{"people":{},"featured":{featured},"ready":true}}"#,
            self.hits(&found.people)?
        ))
    }

    fn people(
        &self,
        file: &crate::catalog_file::CatalogFile,
        extras: &Extras,
        role: &str,
        kind: &str,
        page: usize,
    ) -> Option<String> {
        // viewerCastBoost: the people of the viewer's last 200 titles, the newest 20 counting more.
        let rows = crate::viewer::recent_progress(self.conn, self.ctx.user, self.profile, 200)?;
        let ids = |rows: &[crate::viewer::ProgressRow]| -> Option<Vec<String>> {
            let lists: Vec<Vec<String>> = rows
                .iter()
                .map(crate::viewer::ProgressRow::content_ids)
                .collect::<Option<_>>()?;
            Some(lists.concat())
        };
        let recent = ids(&rows[..rows.len().min(20)])?;
        let boost = crate::people_search::cast_boost(self.conn, &ids(&rows)?, &recent)?;
        let found = crate::people_search::browse(
            file,
            extras,
            role,
            kind,
            (page - 1) * PEOPLE_PAGE,
            PEOPLE_PAGE,
            Some(&boost),
        )?;
        Some(format!(
            r#"{{"data":{},"total":{},"page":{page},"pageSize":{PEOPLE_PAGE},"counts":{},"genderReady":{},"ready":true}}"#,
            self.hits(&found.people)?,
            found.total,
            found.counts,
            found.gender_ready
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_up_that_fails_waits_longer_each_time() {
        let rests = [0, 1, 2, 3, 8, 40].map(|failures| {
            let names = Names {
                failures,
                ..Names::default()
            };
            names.rest().as_secs()
        });
        assert_eq!(rests, [600, 30, 60, 120, 3600, 3600]);
    }

    fn get(path: &str, query: &str) -> Option<Asked> {
        Asked::read(&Method::GET, path, (!query.is_empty()).then_some(query))
    }

    #[test]
    fn requests_are_read_as_node_reads_them() {
        let asked = get(
            "/api/v2/discover/browse",
            "type=movie&genre=Drama,%20Comedy,&notGenre=Horror&minImdb=7&page=2&v=a.1",
        )
        .unwrap();
        assert_eq!(asked.kind.as_deref(), Some("movie"));
        assert_eq!(asked.pins_at(), Some("a.1"));
        let genre = |g: &str| (TagKind::Genre, g.to_string());
        assert_eq!(
            asked.what,
            What::Browse {
                tags: vec![genre("Comedy"), genre("Drama")],
                exclude: vec![genre("Horror")],
                language: None,
                min_imdb: Some(7.0),
                page: 2,
            }
        );
        assert_eq!(
            get("/api/v2/discover/rows", "genres=A,B,A").unwrap().what,
            What::Rows(vec!["A".into(), "B".into()])
        );
        assert_eq!(get("/api/v2/people/12", "").unwrap().what, What::Person(12));
        assert_eq!(get("/api/v2/people/12", "").unwrap().person(), Some(12));
        // Cut after 100 characters as JavaScript counts them, in any script.
        for (sent, kept) in [("a", 100), ("%C3%A9", 100), ("%F0%9F%98%80", 50)] {
            let asked = get("/api/v2/search/people", &format!("q={}", sent.repeat(130))).unwrap();
            let What::PeopleSearch { query, .. } = asked.what else {
                panic!("{sent}");
            };
            assert_eq!(query.chars().count(), kept, "{sent}");
        }
        assert_eq!(get("/api/user/list/ids", "").unwrap().what, What::MyListIds);
        for (path, query) in [
            ("/api/v2/people/012", ""),
            ("/api/v2/people/x", ""),
            ("/api/v2/people", "role=boss"),
            ("/api/v2/discover/similar", "id=bad"),
            ("/api/v2/discover/browse", "genre=A&genre=B"),
            ("/api/v2/discover/browse", "other=1"),
            ("/api/v2/discover/browse", "minImdb=x"),
            ("/api/v2/discover/variants", ""),
            ("/api/user/list/movie_1", ""),
        ] {
            assert_eq!(get(path, query), None, "{path}?{query}");
        }
    }

    #[test]
    fn my_list_changes_are_told_apart() {
        let path = "/api/user/list/movie_1";
        let put = Asked::read(&Method::PUT, path, None).unwrap();
        assert!(put.writes() && put.kept() == Kept::Plain);
        assert_eq!(put.what, What::Add("movie_1".into()));
        let delete = Asked::read(&Method::DELETE, path, None).unwrap();
        assert_eq!(delete.what, What::Remove("movie_1".into()));
        for bad in [
            "/api/user/list/other_1",
            "/api/user/list/",
            "/api/user/list/movie_a%20b",
        ] {
            assert_eq!(Asked::read(&Method::PUT, bad, None), None, "{bad}");
        }
    }
}
