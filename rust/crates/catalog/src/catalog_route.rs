//! GET /api/v2/movies and /api/v2/series with `category=*` ("All Movies" / "All Series",
//! browsed or searched), one of the provider's categories (browsed or searched), and My Library's
//! titles (local_titles.rs): the whole answer, as Node's routes/stalkerV2/movies.ts and series.ts give it.
//! The list is catalog_all.rs, each item catalog_page.rs; this holds what they share between
//! requests: the newest snapshot file Node saved, a connection of its own (a page never waits
//! for, nor holds up, the gate's), and the browse list, kept until a list, an override or a
//! genre changes. rust/tests/cases/catalog-route.json is recorded from Node's own routes.
//!
//! Left to Node (None): any other query (a provider title's seasons or files, a virtual
//! category while there is Node, a page that is no number), an answer Node kept in content_cache for
//! the same query, and whatever catalog_all.rs, catalog_page.rs and local_titles.rs leave to it.

use crate::catalog_all::{AllList, ListChecks, all_list};
use crate::catalog_file::{CatalogFile, Tiers};
use crate::catalog_page::{ImageCtx, Kind, MediaIds, Owner, PageCtx, enriched, page_data};
use crate::js_json::JsObject;
use crate::left_to_node::why;
use crate::local_titles::{self, Ask, Library};
use crate::outcome::{Outcome, reply};
use crate::secret::Secret;
use crate::title_clean::{Edits, RulesCache};
use crate::title_details;
use hyper::StatusCode;
pub use portalcast_base::query::decoded;
pub use portalcast_net::outcome::origin;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

/// itemsPerApiPage in both routes.
const PER_PAGE: usize = 14;
/// The file blocks kept in memory for this route (catalog_file.rs tier 2). A page reads a few
/// columns at 14 places, so a small cache does.
const CACHE_BYTES: usize = 8 << 20;
/// The longest search, category or other value taken, in bytes; no title is near it.
const MAX_VALUE: usize = 1000;

/// What a request for a page of a list, or for a title of My Library, asks.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    kind: Kind,
    /// "*" for all, "" for none given (the groups are shown then), else one of the provider's
    /// categories.
    category: String,
    page: usize,
    /// The search, when there is one.
    search: Option<String>,
    /// shared.ts generateCacheKey: the content_cache row Node would answer from.
    cache_key: String,
    /// The catalog version the app asks at (httpCaching.ts).
    version: Option<String>,
    /// httpCaching.ts opensTitle: such an answer is not kept for a year.
    opens_title: bool,
    /// What My Library is asked for, when only it answers.
    local: Option<Ask>,
}

impl Asked {
    /// The request, when it is one answered here that this reads as hapi does.
    pub fn read(path: &str, query: Option<&str>) -> Option<Asked> {
        let (kind, name) = match path {
            "/api/v2/movies" => (Kind::Movie, "movies"),
            "/api/v2/series" => (Kind::Series, "series"),
            _ => return None,
        };
        let mut given: BTreeMap<&str, String> = BTreeMap::new();
        for pair in query.unwrap_or_default().split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = decoded(value)?;
            let ok = match key {
                "page" => {
                    (1..=6).contains(&value.len())
                        && value.bytes().all(|b| b.is_ascii_digit())
                        && !value.starts_with('0')
                }
                // The routes pass over what they do not know; "__proto__" is another thing to hapi.
                _ => {
                    value.len() <= MAX_VALUE
                        && key != "__proto__"
                        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                }
            };
            // A repeated name is a list to hapi.
            if !ok || given.insert(key, value).is_some() {
                return None;
            }
        }
        let page = given.get("page").map_or(Some(1), |p| p.parse().ok())?;
        let search = given.get("search").filter(|s| !s.is_empty()).cloned();
        let version = given.get("v").cloned();
        let titles = ["movieId", "seasonId", "episodeId"];
        let local = Ask::read(kind, &given)?;
        if local.is_some() {
            return Some(Asked {
                kind,
                category: local_titles::CATEGORY.into(),
                page,
                search,
                cache_key: String::new(), // Node keeps none of these answers
                version,
                opens_title: given.get("movieId").is_some_and(|m| m != "0")
                    || titles[1..].iter().any(|k| given.contains_key(k)),
                local,
            });
        }
        if titles.iter().any(|k| {
            given
                .get(k)
                .is_some_and(|v| !matches!(v.as_str(), "" | "0"))
        }) {
            return None;
        }
        // Any text a provider names a category with. `category == 0` is none in Node.
        let mut category = given.get("category").cloned().unwrap_or_default();
        if category.bytes().all(|b| b == b'0') {
            category.clear();
        }
        // One of the admin's own ("vcat_"): only without Node, who answers it else; a search there is
        // passed over, as in Node.
        let is_own = category.starts_with("vcat_");
        if is_own && !crate::rust_switch::is_on() {
            return None;
        }
        let search = search.filter(|_| !is_own);
        let json = serde_json::to_string(&given).ok()?;
        Some(Asked {
            kind,
            category,
            page,
            cache_key: format!("{name}_{}", crate::md5::hex(json.as_bytes())),
            search,
            version,
            opens_title: given.contains_key("seasonId") || given.contains_key("episodeId"),
            local: None,
        })
    }

    /// What this page needs from the provider first (catalog_category.rs); `conn` reads the server's database.
    pub fn needs(&self, conn: &Connection, now_ms: u64) -> crate::catalog_category::Needs {
        if self.local.is_some() || self.search.is_some() || self.category.is_empty() {
            return crate::catalog_category::Needs::Nothing;
        }
        let is_series = self.kind == Kind::Series;
        crate::catalog_category::needs(conn, is_series, &self.category, now_ms)
    }

    /// The title of My Library and its season, when that season's episodes are asked for. Specials have no number on TMDB.
    pub fn local_season(&self) -> Option<(i64, i64)> {
        match self.local {
            Some(Ask::Episodes {
                title,
                season: Some(season),
            }) if season > 0 => Some((title, season)),
            _ => None,
        }
    }

    /// Whether it is of the series, and which category.
    pub fn list(&self) -> (bool, &str) {
        (self.kind == Kind::Series, &self.category)
    }

    /// The version that makes the answer permanent at this address (httpCaching.ts): the one
    /// asked at, unless the answer opens a title.
    pub fn pins_at(&self) -> Option<&str> {
        self.version.as_deref().filter(|_| !self.opens_title)
    }
}

/// What an answer needs besides the database and the snapshot.
pub struct Ctx<'a> {
    pub origin: &'a str,
    pub secret: &'a Secret,
    /// Setting imageCacheGb > 0.
    pub image_cache: bool,
    pub series_flag: &'a str,
    /// The stamp's title word changes; None: the defaults.
    pub title_words: Option<&'a Edits>,
    pub is_portal: bool,
    pub now_ms: u64,
}

/// A snapshot file as last seen: Node may write another under the same name.
type Seen = (PathBuf, Option<SystemTime>, u64);

struct Held {
    file: Arc<CatalogFile>,
    /// Counts the files opened, so a list made from an earlier one is not used.
    number: u64,
}

/// What a browse list was made from: the file, the active profile, the latest change.
type MadeFrom = (u64, Option<i64>, i64);
type KeptList = Option<(MadeFrom, Arc<AllList>)>;

#[derive(Default)]
struct Work {
    conn: Option<Connection>,
    movies: KeptList,
    series: KeptList,
    library: Library,
}

pub struct Catalog {
    database: PathBuf,
    folder: PathBuf,
    /// The newest file tried, and why it could not be opened.
    seen: Mutex<Option<(Seen, Option<String>)>>,
    held: RwLock<Option<Held>>,
    /// Files opened so far.
    opened: std::sync::atomic::AtomicU64,
    work: Mutex<Work>,
    checks: ListChecks,
    media_ids: MediaIds,
    rules: RulesCache,
}

impl Catalog {
    /// The snapshot files are in `catalog/` beside the database (catalog/store.ts DIR).
    pub fn new(database: PathBuf) -> Catalog {
        let folder = database.parent().unwrap_or(Path::new(".")).join("catalog");
        Catalog {
            database,
            folder,
            seen: Mutex::default(),
            held: RwLock::default(),
            opened: std::sync::atomic::AtomicU64::default(),
            work: Mutex::default(),
            checks: ListChecks::default(),
            media_ids: MediaIds::new(),
            rules: RulesCache::new(),
        }
    }

    /// Lets go of everything held: the in-memory catalog is off, so nothing logs changes.
    pub fn close(&self) {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.held.write().unwrap_or_else(PoisonError::into_inner) = None;
        *self.work.lock().unwrap_or_else(PoisonError::into_inner) = Work::default();
    }

    /// Opens the newest snapshot file when it is not the one held, and gives its version.
    /// Opening reads the whole file to check it, so this runs in the background, never in a
    /// request.
    pub fn refresh(&self) -> Result<Option<i64>, String> {
        let Some(newest) = newest_file(&self.folder) else {
            return Ok(None);
        };
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.as_ref().is_some_and(|(file, _)| *file == newest) {
            return Ok(None);
        }
        // A file that cannot be used is not tried again until it changes.
        let told = seen.insert((newest.clone(), None));
        let tiers = Tiers {
            resident: Vec::new(),
            cache_bytes: CACHE_BYTES,
        };
        let file = CatalogFile::open(&newest.0, &tiers)
            .inspect_err(|error| told.1 = Some(error.clone()))?;
        let version = file.version;
        let number = self
            .opened
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *self.held.write().unwrap_or_else(PoisonError::into_inner) = Some(Held {
            file: Arc::new(file),
            number,
        });
        Ok(Some(version))
    }

    /// `GET /catalog/held` for Node (catalog/store.ts checkHeldByFront): the newest file tried and
    /// whether it could be opened; null when none was.
    pub fn held(&self) -> serde_json::Value {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(((path, modified, bytes), error)) = seen.as_ref() else {
            return serde_json::Value::Null;
        };
        let modified_ms = modified
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
            .and_then(|since| u64::try_from(since.as_millis()).ok());
        let mut told = serde_json::json!({
            "file": path.file_name().and_then(|name| name.to_str()),
            "bytes": bytes,
            "modifiedMs": modified_ms,
            "ok": error.is_none(),
        });
        if let Some(error) = error {
            told["error"] = error.as_str().into();
        }
        told
    }

    pub fn answer(&self, asked: &Asked, ctx: &Ctx) -> Option<Outcome> {
        if let Some(ask) = &asked.local {
            return self.local(asked, ask, ctx);
        }
        if asked.category.is_empty() {
            return Some(crate::catalog_groups::moved(match asked.kind {
                Kind::Movie => "/api/v2/movie-groups",
                Kind::Series => "/api/v2/series-groups",
            }));
        }
        let (file, number) = {
            let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
            let Some(held) = held.as_ref() else {
                return why("not_ready");
            };
            (held.file.clone(), held.number)
        };
        let mut work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        let Work {
            conn,
            movies,
            series,
            library,
        } = &mut *work;
        // One read transaction: the list and its items are from the same moment.
        let tx = self.connection(conn)?.unchecked_transaction().ok()?;
        let kept = match asked.kind {
            Kind::Movie => movies,
            Kind::Series => series,
        };
        self.page(&tx, (&file, number), kept, library, asked, ctx)
    }

    /// My Library's own answers: from the database alone, so they need no snapshot file.
    fn local(&self, asked: &Asked, ask: &Ask, ctx: &Ctx) -> Option<Outcome> {
        let mut work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        let Work { conn, library, .. } = &mut *work;
        let tx = self.connection(conn)?.unchecked_transaction().ok()?;
        let rules = self.rules.get(ctx.title_words);
        let page_ctx = self.page_ctx(ctx, 0, &rules, None);
        let (page, total, items) = if *ask == Ask::Page {
            let search = asked.search.as_deref();
            let (total, items) = library.page(&tx, asked.kind, asked.page, search)?;
            let items = enriched(&tx, asked.kind, items, Owner::Own, &page_ctx)?;
            (asked.page, total, items)
        } else {
            let (total, items) = local_titles::title(&tx, ask, asked.page, &page_ctx.images)?;
            (local_titles::page_of(&tx, ask, asked.page)?, total, items)
        };
        let data: Vec<String> = items.iter().map(JsObject::to_json).collect();
        // Never the portal's: catalog.ts says isPortal false.
        Some(envelope(page, total, &data, false))
    }

    fn page_ctx<'a>(
        &'a self,
        ctx: &Ctx<'a>,
        profile: i64,
        rules: &'a crate::title_clean::Rules,
        categories: Option<&'a HashMap<String, String>>,
    ) -> PageCtx<'a> {
        PageCtx {
            images: ImageCtx {
                origin: ctx.origin,
                secret: ctx.secret,
                image_cache: ctx.image_cache,
            },
            series_flag: ctx.series_flag,
            profile_id: profile,
            rules,
            media_ids: &self.media_ids,
            categories,
        }
    }

    /// The answer to a title's details (title_details.rs): from the database alone, so it
    /// needs no snapshot file.
    pub fn details(&self, asked: &title_details::Asked, images: &ImageCtx) -> Option<Outcome> {
        let mut work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        let tx = self
            .connection(&mut work.conn)?
            .unchecked_transaction()
            .ok()?;
        title_details::answer(&tx, asked, images)
    }

    /// Reads in one transaction on this route's connection, with the snapshot file held now.
    pub fn read<T>(
        &self,
        f: impl FnOnce(&Connection, Option<&Arc<CatalogFile>>) -> Option<T>,
    ) -> Option<T> {
        let file = {
            let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
            held.as_ref().map(|h| h.file.clone())
        };
        let mut work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        let tx = self
            .connection(&mut work.conn)?
            .unchecked_transaction()
            .ok()?;
        f(&tx, file.as_ref())
    }

    /// A connection of its own, for long reads in the background.
    pub fn open(&self) -> rusqlite::Result<Connection> {
        open(&self.database)
    }

    pub fn media_ids(&self) -> &MediaIds {
        &self.media_ids
    }

    pub fn rules(&self, words: Option<&Edits>) -> Arc<crate::title_clean::Rules> {
        self.rules.get(words)
    }

    /// The connection of this route's own, opened when first needed.
    fn connection<'c>(&self, conn: &'c mut Option<Connection>) -> Option<&'c Connection> {
        if conn.is_none() {
            *conn = Some(open(&self.database).ok()?);
        }
        conn.as_ref()
    }

    fn page(
        &self,
        conn: &Connection,
        (file, number): (&CatalogFile, u64),
        kept: &mut KeptList,
        library: &mut Library,
        asked: &Asked,
        ctx: &Ctx,
    ) -> Option<Outcome> {
        let active: Option<i64> = conn
            .prepare_cached("SELECT id FROM config_profiles WHERE isActive = 1 LIMIT 1")
            .ok()?
            .query_row([], |r| r.get(0))
            .optional()
            .ok()?;
        let profile = active.unwrap_or(0);
        let kind = match asked.kind {
            Kind::Movie => "movie",
            Kind::Series => "series",
        };
        let is_alone = crate::rust_switch::is_on();
        // A search never reads content_cache. Without Node an answer it once kept is of no use: ours is newer.
        if !is_alone
            && asked.search.is_none()
            && kept_by_node(conn, &asked.cache_key, profile, ctx.now_ms)?
        {
            return why("kept_answer");
        }
        let offset = (asked.page - 1) * PER_PAGE;
        if asked.category != "*" {
            let list = crate::catalog_category::category_list(
                conn,
                file,
                asked.kind == Kind::Series,
                &asked.category,
                ctx.series_flag,
                &self.checks,
                ctx.now_ms,
                is_alone,
                asked.search.as_deref(),
            )
            .or_else(|| why("list_changed"))?;
            let items = objects(list.page(file, offset, PER_PAGE)?)?;
            return self.enveloped(conn, asked, ctx, profile, (list.len(), items, None));
        }
        let change: i64 = conn
            .prepare_cached(
                "SELECT IFNULL(MAX(seq), 0) FROM catalog_changes WHERE tbl IN ('list', 'override', 'genre_override', 'genres')",
            )
            .ok()?
            .query_row([], |r| r.get(0))
            .ok()?;
        let made_from = (number, active, change);
        let list = match kept {
            Some((from, list)) if *from == made_from => list.clone(),
            _ => {
                // The old list goes first: two are never held.
                *kept = None;
                let series = asked.kind == Kind::Series;
                let list = Arc::new(
                    all_list(conn, file, series, profile, active, &self.checks, is_alone)
                        .or_else(|| why("list_changed"))?,
                );
                *kept = Some((made_from, list.clone()));
                list
            }
        };
        let (total, items, categories) = match &asked.search {
            None => (
                list.len(),
                objects(list.page(file, offset, PER_PAGE)?)?,
                None,
            ),
            Some(query) => {
                let found = list.search(file, query)?;
                // My Library's matches come first and count in the total (catalog/all.ts concat).
                let own = library
                    .matches(conn, asked.kind, query)
                    .or_else(|| why("local_titles"))?;
                let shown = &own[offset.min(own.len())..(offset + PER_PAGE).min(own.len())];
                let mut items =
                    local_titles::items(conn, asked.kind, shown).or_else(|| why("local_titles"))?;
                let rest = found
                    .iter()
                    .skip(offset.saturating_sub(own.len()))
                    .take(PER_PAGE - shown.len())
                    .map(|&p| list.item(file, p))
                    .collect::<Option<Vec<_>>>()?;
                items.extend(objects(rest)?);
                (
                    own.len() + found.len(),
                    items,
                    Some(category_titles(conn, kind, profile)?),
                )
            }
        };
        self.enveloped(
            conn,
            asked,
            ctx,
            profile,
            (total, items, categories.as_ref()),
        )
    }

    /// The items as they go out, in the answer both routes give: how many there are in all, this
    /// page's, and on search results the category titles.
    fn enveloped(
        &self,
        conn: &Connection,
        asked: &Asked,
        ctx: &Ctx,
        profile: i64,
        (total, items, categories): (usize, Vec<JsObject>, Option<&HashMap<String, String>>),
    ) -> Option<Outcome> {
        let rules = self.rules.get(ctx.title_words);
        let page_ctx = self.page_ctx(ctx, profile, &rules, categories);
        let data = page_data(conn, asked.kind, items, &page_ctx)?;
        Some(envelope(asked.page, total, &data, ctx.is_portal))
    }
}

/// The answer both routes give around a page's items.
fn envelope(page: usize, total: usize, data: &[String], is_portal: bool) -> Outcome {
    reply(
        StatusCode::OK,
        format!(
            r#"{{"success":true,"page":{page},"pageAtaTime":1,"total_items":{total},"actual_length":{PER_PAGE},"total_loaded":{},"data":[{}],"errors":false,"isPortal":{is_portal}}}"#,
            data.len(),
            data.join(","),
        ),
    )
}

/// List items as the catalog holds them (JSON text), to be changed.
fn objects(items: Vec<String>) -> Option<Vec<JsObject>> {
    items.iter().map(|text| JsObject::from_js(text)).collect()
}

/// A read-only connection with a small page cache and no memory map: a page reads a few rows.
fn open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA cache_size=-4096; PRAGMA mmap_size=0;")?;
    Ok(conn)
}

/// versionLabel.ts categoryNames for one kind: the profile's category titles by id.
fn category_titles(conn: &Connection, kind: &str, profile: i64) -> Option<HashMap<String, String>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT id, title FROM genres WHERE type = ?1 AND profileId = ?2 ORDER BY rowid",
        )
        .ok()?;
    let mut rows = statement.query(rusqlite::params![kind, profile]).ok()?;
    let mut titles = HashMap::new();
    while let Some(row) = rows.next().ok()? {
        let id: String = row.get(0).ok()?;
        let title: Option<String> = row.get(1).ok()?;
        titles.insert(
            crate::catalog_groups::strip_id(&id, kind).to_string(),
            title.unwrap_or_default(),
        );
    }
    Some(titles)
}

/// Whether Node would answer from content_cache (both routes read it before the "*" list).
fn kept_by_node(conn: &Connection, key: &str, profile: i64, now_ms: u64) -> Option<bool> {
    use rusqlite::types::Value;
    let expires: Option<Value> = conn
        .prepare_cached(
            "SELECT expiresAt FROM content_cache WHERE cacheKey = ?1 AND profileId = ?2",
        )
        .ok()?
        .query_row(rusqlite::params![key, profile], |r| r.get(0))
        .optional()
        .ok()?;
    match expires {
        None => Some(false),
        Some(Value::Text(t)) => Some(crate::time::parse_sequelize_date(&t)? > now_ms),
        Some(_) => None,
    }
}

/// The newest of format.ts listSnapshotFiles.
fn newest_file(folder: &Path) -> Option<Seen> {
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let name = entry.file_name();
        let version: Option<u64> = name
            .to_str()
            .and_then(|n| n.strip_prefix("snapshot-")?.strip_suffix(".bin"))
            .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|v| v.parse().ok());
        if let Some(version) = version
            && best.as_ref().is_none_or(|(b, _)| version > *b)
        {
            best = Some((version, entry.path()));
        }
    }
    let path = best?.1;
    let meta = std::fs::metadata(&path).ok()?;
    Some((path, meta.modified().ok(), meta.len()))
}

/// What the tests of other areas and crates read from here: the feature `testing`.
#[cfg(any(test, feature = "testing"))]
pub mod tests {
    pub use portalcast_base::testing::{difference, fill};
    use serde_json::Value;
    use std::path::{Path, PathBuf};

    /// A database file as Node had it, with the snapshot Node built beside it.
    pub fn install(dir: &Path, snapshot: &Path, tables: &Value) -> PathBuf {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir.join("catalog")).unwrap();
        let name = snapshot.file_name().unwrap();
        std::fs::copy(snapshot, dir.join("catalog").join(name)).unwrap();
        let path = dir.join("database.db");
        let conn = crate::db::for_tests(&path);
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        conn.execute_batch(
            "CREATE TABLE catalog_changes (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT, key TEXT, at INTEGER)",
        )
        .unwrap();
        fill(&conn, tables);
        path
    }
}

#[cfg(test)]
mod checks {
    use super::tests::{difference, install};
    use super::*;
    use hyper::header::{HeaderMap, HeaderName, HeaderValue};
    use serde_json::Value;

    #[test]
    fn only_pages_of_the_all_list_are_read() {
        let page = |q: &str| Asked::read("/api/v2/movies", Some(q)).map(|a| a.page);
        assert_eq!(page("category=*"), Some(1));
        assert_eq!(
            page("category=%2A&page=12&pageAtaTime=1&sort=added&v=ab.1.2.3.4"),
            Some(12)
        );
        assert_eq!(page("category=*&search=&movieId=0"), Some(1));
        let search = |q: &str| Asked::read("/api/v2/movies", Some(q)).unwrap().search;
        assert_eq!(search("category=*&search="), None);
        assert_eq!(
            search("category=*&search=fast+%26%20furious").as_deref(),
            Some("fast & furious")
        );
        assert_eq!(
            search("category=*&search=caf%C3%A9").as_deref(),
            Some("café")
        );
        // As hapi reads them; what the routes do not know is passed over.
        for q in [
            "category=*&movieId=",
            "category=*&seasonNumber=1",
            "category=*&other=1",
            "category=*&",
            "category=*&sort=a%20b",
        ] {
            assert_eq!(page(q), Some(1), "{q}");
        }
        let category = |q: &str| Asked::read("/api/v2/movies", Some(q)).unwrap().category;
        assert_eq!(category("category=10&search=a"), "10");
        assert_eq!(category("category=4k_movies"), "4k_movies");
        assert_eq!(category("category=Kr%C3%ADmi+%26%20Drama"), "Krími & Drama");
        for none in ["category=0", "category=", "category", "page=1", ""] {
            assert_eq!(category(none), "", "{none}");
        }
        for q in [
            "category=vcat_1",
            "category=*&page=0",
            "category=*&page=01",
            "category=*&page=x",
            "category=*&page=",
            "category=*&search=caf%E9",
            "category=*&search=a%0Ab",
            "category=*&search=50%",
            "category=*&movieId=5",
            "category=local&movieId=5",
            "category=*&movieId=L05",
            "category=*&movieId=Lx",
            "category=*&page=1&page=2",
            "category=*&__proto__=1",
            "category=*&page=1234567",
        ] {
            assert_eq!(page(q), None, "{q}");
        }
        assert!(Asked::read("/api/v2/movies", None).is_some());
        assert_eq!(Asked::read("/api/v2/groups", Some("category=*")), None);
    }

    #[test]
    fn a_year_only_at_the_current_version() {
        let at = |q: &str| Asked::read("/api/v2/series", Some(q)).unwrap();
        assert_eq!(at("category=*&v=a.1").pins_at(), Some("a.1"));
        assert_eq!(at("category=*").pins_at(), None);
        assert_eq!(at("category=*&v=a.1&seasonId=0").pins_at(), None);
        assert_eq!(at("category=local&v=a.1&movieId=0").pins_at(), Some("a.1"));
        assert_eq!(at("category=local&v=a.1&movieId=").pins_at(), None);
        assert_eq!(at("v=a.1&movieId=L5").pins_at(), None);
    }

    #[test]
    fn unclear_addresses_are_left_to_node() {
        let mut h = HeaderMap::new();
        assert_eq!(origin("", &h), None);
        h.insert("host", HeaderValue::from_static("a.example:3000"));
        assert_eq!(origin("", &h).as_deref(), Some("http://a.example:3000"));
        assert_eq!(origin("ftp://a.example", &h), None);
        h.append("x-forwarded-host", HeaderValue::from_static("b.example"));
        h.append("x-forwarded-host", HeaderValue::from_static("c.example"));
        assert_eq!(origin("", &h), None);
        h.insert("x-forwarded-host", HeaderValue::from_static("b/\"x"));
        assert_eq!(origin("", &h), None);
    }

    #[test]
    fn answers_match_nodes_routes() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("catalog-route.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let snapshot = dir
            .join("catalog-route")
            .join(data["file"].as_str().unwrap());
        let version = data["catalogVersion"].as_str().unwrap();
        let (mut answered, mut left) = (0, 0);
        // Every mismatch, told together at the end.
        let mut wrong: Vec<String> = Vec::new();
        for (i, state) in data["states"].as_array().unwrap().iter().enumerate() {
            let name = state["name"].as_str().unwrap();
            let folder = crate::db::test_folder()
                .join(format!("pc-catalog-route-{}-{i}", std::process::id()));
            let catalog = Catalog::new(install(&folder, &snapshot, &state["tables"]));
            assert!(catalog.refresh().unwrap().is_some(), "{name}: opened");
            assert_eq!(catalog.refresh(), Ok(None), "{name}: held");
            for case in state["cases"].as_array().unwrap() {
                let url = case["url"].as_str().unwrap();
                let label = format!("{name}: {url}");
                let (path, query) = url.split_once('?').unwrap_or((url, ""));
                let mut headers = HeaderMap::new();
                for (k, v) in case["headers"].as_object().unwrap() {
                    headers.insert(
                        HeaderName::from_bytes(k.as_bytes()).unwrap(),
                        HeaderValue::from_str(v.as_str().unwrap()).unwrap(),
                    );
                }
                let make = || {
                    Asked::read(path, Some(query)).and_then(|asked| {
                        let origin = origin(case["publicBaseUrl"].as_str().unwrap(), &headers)?;
                        let ctx = Ctx {
                            origin: &origin,
                            secret: &secret,
                            image_cache: true,
                            series_flag: "is_series",
                            title_words: None,
                            is_portal: case["isPortal"].as_bool().unwrap(),
                            now_ms: data["nowMs"].as_u64().unwrap(),
                        };
                        Some((catalog.answer(&asked, &ctx)?, asked))
                    })
                };
                let (got, reason) = crate::left_to_node::watched(make);
                let Some((outcome, asked)) = got else {
                    if case["node"] != true {
                        wrong.push(format!("{label}: left to Node, {reason}"));
                    }
                    left += 1;
                    continue;
                };
                if case["node"] == true {
                    wrong.push(format!("{label}: not left to Node"));
                    continue;
                }
                if let Some(place) = case["location"].as_str() {
                    if outcome.status != StatusCode::FOUND || outcome.json != place {
                        wrong.push(format!("{label}: not sent to {place}"));
                    }
                    answered += 1;
                    continue;
                }
                let want = case["body"].as_str().unwrap();
                if outcome.json != want {
                    wrong.push(format!("{label}: {}", difference(&outcome.json, want)));
                }
                let year = case["cacheControl"].as_str().unwrap().contains("immutable");
                if (asked.pins_at() == Some(version)) != year {
                    wrong.push(format!("{label}: for a year is {year} in Node"));
                }
                answered += 1;
            }
            catalog.close();
            let _ = std::fs::remove_dir_all(&folder);
        }
        assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
        assert!(
            answered >= 30 && left >= 3,
            "{answered} answered, {left} left"
        );
    }
}
