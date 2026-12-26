//! Admin's tools on a title's page (src/routes/admin/titleImages.ts, titleMatch.ts and titleMerge.ts): its own
//! pictures, "Fix match" and "Merge with". The libraries' part of the same area is admin_libraries.rs, which
//! `answer` passes on to. rust/tests/cases/admin-titles.json is recorded from Node.
//!
//! - **An upload** is one file of at most 15 MB, and what it is, its bytes say. `HELD` are in memory at most; one at a
//!   time is stored (`Shared::pictures`), once it is all here, so that a slow one holds up nobody.
//!   Whoever sends it is an admin, and the title is there, before a byte of it is read.
//! - **TMDB that does not answer changes nothing**: no reset, no match. It is said, where Node clears the picture or
//!   answers with an empty list.
//! - **Work that asks and writes in turns** ("Fix match") runs on a thread of its own, one at a time. The role is read
//!   again after each answer of TMDB's (`StillAdmin`): it may have taken a while, and what follows is stored.
//! - The role is read again right before each change; for a picture in the transaction that writes. match_fix.rs and
//!   title_store.rs make their own transactions, so there it is read just before them.
//! - Pictures go out as addresses of this server, never the provider's (Node sends those of a search as they are).
#![allow(dead_code)] // wired by the lead

use crate::admin::{Admin, After, Refused, Said, must_be_admin, part};
use crate::admin_libraries::{Scan, Scans};
use crate::admin_security::changed;
use crate::admin_settings::{Asked, as_text, body_of, not_found, number_of};
use crate::api::object;
use crate::body::Body;
use crate::catalog_page::{ImageCtx, Kind, json_str, proxied_image_url};
use crate::custom_art::{self as art, ArtKind, AtTmdb, Automatic, is_chosen, is_title_id, lock_of};
use crate::enrich_run::{LOCAL_CATEGORY, Match, Run, by_id};
use crate::enrich_sources::{Got, Take, Web};
use crate::imdb_match::ImdbIndex;
use crate::list_source::Pace;
use crate::match_fix::{NotFixed, fix_match, is_busy};
use crate::match_rules::{KeyInput, is_line_end, len16, natural_group_key, search_path};
use crate::multipart::{boundary_of, read_form};
use crate::query::values;
use crate::secret::Secret;
use crate::settings::{Settings, js_trim};
use crate::title_clean::Rules;
use crate::title_store::{self, Merges, TitleMerge, merge, unmerge};
use crate::tmdb_http::{self, Said as Answer};
use crate::upstream::{Facts, Resolver, Upstream};
use hyper::{Method, StatusCode};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{Value as Json, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

pub const IMAGES: &str = "https://image.tmdb.org/t/p";
/// titleImages.ts maxBytes: the whole form.
const UPLOAD_MAX: usize = 15 * 1024 * 1024;
/// customArt.ts maxContentLength and timeout, for a picture of TMDB's.
const TMDB_MAX: usize = 25 * 1024 * 1024;
const TMDB_LIMIT: Duration = Duration::from_secs(20);
/// How long a picture, or a match made by hand, waits for the one before it.
const TURN: Duration = Duration::from_secs(20);
/// A disk may have to start.
const DISK: Duration = Duration::from_secs(40);
/// Pictures of one kind that are shown to choose from.
const CHOICES_MAX: usize = 40;
const FOUND_MAX: usize = 12;
/// Pictures in memory at once.
const HELD: usize = 3;
/// The largest whole number JavaScript holds exactly.
const SAFE: f64 = 9_007_199_254_740_991.0;

pub const BUSY: &str = "The database is busy (metadata is being filled in). Try again in a minute.";
const SILENT: &str = "TMDB does not answer. Nothing was changed; try again later.";

// ── what the routes work with ──────────────────────────────────────────────────

/// What there is once in a server, whatever is asked.
pub struct Shared {
    /// One picture is taken in or put back at a time.
    pictures: Arc<tokio::sync::Mutex<()>>,
    /// Pictures that are in memory, or on their way there.
    held: Arc<Semaphore>,
    /// One match is made by hand at a time.
    matches: Arc<tokio::sync::Mutex<()>>,
    /// `TURN`
    wait: Duration,
    /// Threads that look at the media folders.
    pub folders: Arc<Semaphore>,
    /// Who reads the libraries: the nightly job takes its turn here too.
    pub scans: Arc<Scans>,
}

impl Default for Shared {
    fn default() -> Shared {
        Shared {
            pictures: Arc::default(),
            held: Arc::new(Semaphore::new(HELD)),
            matches: Arc::default(),
            wait: TURN,
            folders: Arc::new(Semaphore::new(2)),
            scans: Arc::default(),
        }
    }
}

/// Starts reading one library, or all, on its own; `Scan::finish` says what comes after it.
pub type StartScan = dyn Fn(Scan, Option<i64>) + Send + Sync;

pub struct Ctx<W> {
    /// A connection of this area's own: removing a library may take a while.
    pub db: Arc<Mutex<Connection>>,
    pub web: Arc<W>,
    /// A TMDB token is set.
    pub has_tmdb: bool,
    /// The rules title cleaning uses now.
    pub rules: Arc<Rules>,
    /// None: matching by IMDb is off, or its index was never built.
    pub imdb: Option<Arc<Mutex<ImdbIndex>>>,
    /// For TMDB's pictures (online_lists.rs `outbound`).
    pub upstream: Arc<Upstream>,
    /// For Jellyfin, with what is known of the way out.
    pub resolver: Arc<Resolver>,
    pub facts: Arc<Facts>,
    /// As they are now.
    pub settings: Settings,
    pub secret: Arc<Secret>,
    /// The database's file: the data folder is the one it is in.
    pub database: PathBuf,
    /// catalog_route.rs `origin`.
    pub origin: String,
    pub shared: Arc<Shared>,
    pub scan: Arc<StartScan>,
}

pub fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A database error as the admin reads it.
pub fn trouble(error: rusqlite::Error) -> Refused {
    if is_busy(&error) {
        Refused::new(503, BUSY)
    } else {
        Refused::from(error)
    }
}

pub fn broke_off<E>(_: E) -> Refused {
    Refused::broken("the work broke off")
}

impl<W: Web + 'static> Ctx<W> {
    pub fn now(&self) -> u64 {
        self.web.now_ms()
    }

    /// A stored picture as an address of this server; null for none.
    pub fn picture(&self, url: Option<&str>) -> Json {
        let images = ImageCtx {
            origin: &self.origin,
            secret: &self.secret,
            image_cache: self.settings.number("imageCacheGb") > 0.0,
        };
        url.filter(|url| !url.is_empty())
            .and_then(|url| proxied_image_url(url, &images))
            .map_or(Json::Null, Json::from)
    }

    fn art_folder(&self) -> PathBuf {
        crate::local_files::Config::read(&self.settings, &self.database).custom_art
    }

    /// Runs `work` on a thread that may block.
    pub async fn apart<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> Result<T, Refused> {
        let x = self.clone();
        let done = tokio::task::spawn_blocking(move || work(&x));
        done.await.map_err(broke_off)
    }

    /// Runs `work` for somebody who is an admin now, in one transaction that is only kept when it succeeds.
    pub async fn writing<T: Send + 'static>(
        self: &Arc<Self>,
        who: &Admin,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        self.in_database(who, TransactionBehavior::Immediate, work)
            .await
    }

    /// The same for what only reads.
    pub async fn reading<T: Send + 'static>(
        self: &Arc<Self>,
        who: &Admin,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        self.in_database(who, TransactionBehavior::Deferred, work)
            .await
    }

    async fn in_database<T: Send + 'static>(
        self: &Arc<Self>,
        who: &Admin,
        behavior: TransactionBehavior,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        let who = who.clone();
        self.apart(move |x| -> Result<T, Refused> {
            let mut c = locked(&x.db);
            let tx = c.transaction_with_behavior(behavior).map_err(trouble)?;
            must_be_admin(&tx, &who)?;
            let made = work(&tx)?;
            tx.commit().map_err(trouble)?;
            Ok(made)
        })
        .await?
    }

    /// Whether whoever asks may, for work that makes its own transactions.
    pub fn may(&self, who: &Admin) -> Result<(), Refused> {
        let c = locked(&self.db);
        must_be_admin(&c, who)
    }

    /// For match_fix.rs and library_scan.rs.
    pub fn run_by<'a, V>(&'a self, web: &'a V) -> Run<'a, V> {
        Run {
            web,
            db: &self.db,
            rules: &self.rules,
            imdb: self.imdb.as_deref(),
            is_tvmaze_on: false,
            omdb_a_key: 0,
        }
    }
}

/// The way to TMDB of somebody who changes a match: an answer counts while they are an admin. Then `run` ends the
/// work where it asked, and nothing more is stored.
pub struct StillAdmin<'a, W> {
    x: &'a Ctx<W>,
    who: &'a Admin,
    is_over: Notify,
}

impl<'a, W: Web + 'static> StillAdmin<'a, W> {
    pub fn new(x: &'a Ctx<W>, who: &'a Admin) -> Result<StillAdmin<'a, W>, Refused> {
        x.may(who)?;
        Ok(StillAdmin {
            x,
            who,
            is_over: Notify::new(),
        })
    }

    pub async fn run<T>(&self, work: impl Future<Output = T>) -> Result<T, Refused> {
        tokio::select! {
            biased;
            () = self.is_over.notified() => Err(Refused::new(403, "Forbidden")),
            made = work => Ok(made),
        }
    }
}

impl<W: Web + 'static> Pace for StillAdmin<'_, W> {
    fn now_ms(&self) -> u64 {
        self.x.web.now_ms()
    }

    async fn wait(&self, ms: u64) {
        self.x.web.wait(ms).await;
    }
}

impl<W: Web + 'static> Web for StillAdmin<'_, W> {
    async fn tmdb(&self, path: &str) -> Answer {
        let answer = self.x.web.tmdb(path).await;
        if self.x.may(self.who).is_err() {
            self.is_over.notify_one();
            std::future::pending::<()>().await;
        }
        answer
    }

    fn has_tmdb_key(&self) -> bool {
        self.x.web.has_tmdb_key()
    }

    fn omdb_keys(&self) -> usize {
        self.x.web.omdb_keys()
    }

    async fn omdb(&self, key: usize, imdb_id: &str) -> Got {
        self.x.web.omdb(key, imdb_id).await
    }

    async fn tvmaze(&self, path: &str) -> Got {
        self.x.web.tvmaze(path).await
    }

    async fn ratings_file(&self, take: Take<'_>) -> Result<(), String> {
        self.x.web.ratings_file(take).await
    }
}

/// The turn to make a match by hand.
pub async fn match_turn<W>(x: &Ctx<W>) -> Result<OwnedMutexGuard<()>, Refused> {
    let turn = timeout(x.shared.wait, x.shared.matches.clone().lock_owned()).await;
    turn.map_err(|_| Refused::new(503, "Another match is being saved. Try again in a minute."))
}

// ── the routes ─────────────────────────────────────────────────────────────────

/// Whether this is the one route with a body that is not JSON: it goes to `upload`, its body unread.
pub fn is_upload(method: &Method, path: &str) -> bool {
    *method == Method::POST
        && path.starts_with("/api/admin/titles/")
        && path.ends_with("/images/upload")
}

/// Everything else of the area `titles-admin` (admin.rs ROUTES). It must run to its end: a change it made is
/// followed by what `Said::after` says, also when whoever asked has hung up.
pub async fn answer<W: Web + 'static>(asked: Asked, who: &Admin, x: &Arc<Ctx<W>>) -> Said {
    let body = if matches!(asked.method, Method::PUT | Method::POST) {
        match body_of(&asked) {
            Ok(body) => body,
            Err(said) => return said,
        }
    } else {
        Json::Null
    };
    let path = asked.path.as_str();
    if path.starts_with("/api/admin/libraries") || path.starts_with("/api/admin/jellyfin/") {
        return crate::admin_libraries::answer(&asked, &body, who, x).await;
    }
    let query = asked.query.as_deref();
    if asked.method == Method::DELETE && path == "/api/admin/title-merges" {
        let made = undo_merge(query, path, who, x).await;
        return made.unwrap_or_else(Said::from);
    }
    let id = part(path, 3).unwrap_or_default();
    let what = part(path, 4).unwrap_or_default();
    let made = match (asked.method.as_str(), what.as_str()) {
        ("GET", "") if id == "merge-search" => search_to_merge(query, who, x).await,
        ("GET", "images") => images(id, who, x).await,
        ("POST", "images") => choose(id, &body, path, who, x).await,
        ("DELETE", "images") => back(id, path, who, x).await,
        ("GET", "match") => shown_match(id, who, x).await,
        ("POST", "match") => return fix(id, &body, path, who, x).await,
        ("GET", "merges") => merges_of(id, who, x).await,
        ("POST", "merge") => merge_with(id, &body, path, who, x).await,
        _ => Ok(not_found()),
    };
    made.unwrap_or_else(Said::from)
}

fn unknown() -> Refused {
    Refused::new(404, "Unknown title")
}

fn check_id(id: &str) -> Result<(), Refused> {
    if is_title_id(id) {
        Ok(())
    } else {
        Err(Refused::bad("Bad id"))
    }
}

/// `Number(raw)` as a TMDB id. None: none is given.
pub fn tmdb_id_in(body: &Json) -> Result<Option<i64>, Refused> {
    let number = match body.get("tmdbId") {
        None | Some(Json::Null) => return Ok(None),
        Some(Json::String(text)) if text.is_empty() => return Ok(None),
        Some(Json::String(text)) => number_of(text),
        Some(Json::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(_) => f64::NAN,
    };
    if number.fract() == 0.0 && (1.0..=SAFE).contains(&number) {
        Ok(Some(number as i64))
    } else {
        Err(Refused::bad("Bad TMDB id"))
    }
}

/// `"auto"` for none, as the security log names it.
pub fn matched_to(id: Option<i64>) -> String {
    id.map_or("auto".to_string(), |id| id.to_string())
}

// ── pictures ───────────────────────────────────────────────────────────────────

/// A title as the page with its pictures needs it.
struct Pictured {
    kind: Kind,
    tmdb_id: Option<i64>,
    lock: Option<String>,
    shown: [Option<String>; 3],
}

fn pictured(c: &Connection, id: &str) -> Result<Pictured, Refused> {
    let sql = "SELECT type, tmdbId, CAST(artLocked AS TEXT), poster, backdrop, logo FROM content_meta WHERE id = ?1";
    let found = c.query_row(sql, [id], |r| {
        let kind: Option<String> = r.get(0)?;
        Ok(Pictured {
            kind: if kind.as_deref() == Some("series") {
                Kind::Series
            } else {
                Kind::Movie
            },
            tmdb_id: r.get::<_, Option<i64>>(1)?.filter(|id| *id != 0),
            lock: r.get(2)?,
            shown: [r.get(3)?, r.get(4)?, r.get(5)?],
        })
    });
    found.optional()?.ok_or_else(unknown)
}

/// tmdb.ts fetchImageChoices, of one kind: English ones and those without words first, then by votes. Only what
/// `choose` takes; Node also lists the logos that are SVG, and refuses them when one is chosen.
fn choices<W: Web + 'static>(list: &Json, size: &str, x: &Ctx<W>) -> String {
    let mut all: Vec<(&str, &Json)> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|image| Some((image["file_path"].as_str()?, image)))
        .filter(|(path, _)| is_tmdb_file(path))
        .collect();
    let is_plain = |image: &Json| match &image["iso_639_1"] {
        Json::Null => true,
        language => language.as_str() == Some("en"),
    };
    let votes = |image: &Json| image["vote_average"].as_f64().unwrap_or(0.0);
    all.sort_by(|(_, a), (_, b)| {
        let by_language = is_plain(b).cmp(&is_plain(a));
        by_language.then(votes(b).total_cmp(&votes(a)))
    });
    let shown = all.into_iter().take(CHOICES_MAX).map(|(path, image)| {
        let preview = format!("{IMAGES}/{size}{path}");
        object(&[
            ("path", Some(path.into())),
            ("width", image.get("width").cloned()),
            ("height", image.get("height").cloned()),
            ("language", Some(image["iso_639_1"].clone())),
            ("preview", Some(x.picture(Some(&preview)))),
        ])
    });
    format!("[{}]", shown.collect::<Vec<_>>().join(","))
}

async fn images<W: Web + 'static>(
    id: String,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    check_id(&id)?;
    let of = id.clone();
    let title = x.reading(who, move |c| pictured(c, &of)).await?;
    let lock = lock_of(title.lock.as_deref())?;
    let mut lists = Json::Null;
    if let Some(tmdb_id) = title.tmdb_id {
        let kind = tmdb_word(title.kind);
        let path = format!("/{kind}/{tmdb_id}/images?include_image_language=en,null,hi");
        if let Answer::Json(answer) = x.web.tmdb(&path).await {
            lists = answer;
        }
    }
    let [poster, backdrop, logo] = &title.shown;
    let current = object(&[
        ("poster", Some(x.picture(poster.as_deref()))),
        ("backdrop", Some(x.picture(backdrop.as_deref()))),
        ("logo", Some(x.picture(logo.as_deref()))),
    ]);
    let custom = ArtKind::ALL.map(|kind| (kind.name(), Some(is_chosen(&lock, kind).into())));
    Ok(Said::ok(format!(
        r#"{{"id":{},"current":{current},"custom":{},"choices":{{"posters":{},"backdrops":{},"logos":{}}}}}"#,
        json_str(&id),
        object(&custom),
        choices(&lists["posters"], "w342", x),
        choices(&lists["backdrops"], "w780", x),
        choices(&lists["logos"], "w300", x),
    )))
}

/// Held for as long as a picture is worked on, also by a thread nobody waits for any more.
type Turn = Arc<OwnedMutexGuard<()>>;

async fn turn<W>(x: &Ctx<W>) -> Result<Turn, Refused> {
    match timeout(x.shared.wait, x.shared.pictures.clone().lock_owned()).await {
        Ok(turn) => Ok(Arc::new(turn)),
        Err(_) => Err(Refused::new(
            503,
            "Another picture is being saved. Try again in a minute.",
        )),
    }
}

/// Room in memory for one more picture. It is given back once the picture is stored.
async fn room<W>(x: &Ctx<W>) -> Result<OwnedSemaphorePermit, Refused> {
    match timeout(x.shared.wait, x.shared.held.clone().acquire_owned()).await {
        Ok(Ok(room)) => Ok(room),
        _ => Err(Refused::new(
            503,
            "Other pictures are being uploaded. Try again in a minute.",
        )),
    }
}

/// Runs `work` in the folder of own pictures. One that hangs keeps its turn, and nobody waits for it.
async fn on_disk<T: Send + 'static>(
    turn: &Turn,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Refused> {
    let turn = turn.clone();
    let done = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        work()
    });
    match timeout(DISK, done).await {
        Ok(done) => done.map_err(broke_off),
        Err(_) => Err(Refused::new(
            504,
            "The folder for pictures does not answer. Nothing was changed.",
        )),
    }
}

/// customArt.ts setCustomArt: the new file, then the rows, then the old file goes.
async fn put<W: Web + 'static>(
    x: &Arc<Ctx<W>>,
    who: &Admin,
    (id, kind): (&str, ArtKind),
    bytes: Vec<u8>,
    turn: &Turn,
) -> Result<(), Refused> {
    if art::ending(&bytes).is_none() {
        return Err(Refused::bad("Only PNG, JPEG or WebP images are allowed"));
    }
    let (folder, now) = (x.art_folder(), x.now());
    let (place, of) = (folder.clone(), id.to_string());
    let written = on_disk(turn, move || {
        art::write_file(&place, &of, kind, &bytes, now)
    });
    let name = written.await?.map_err(|why| {
        crate::log(json!({ "event": "custom_art_not_written", "error": why }));
        Refused::new(500, "The picture could not be saved in its folder")
    })?;
    let (of, file) = (id.to_string(), name.clone());
    let stored = x.writing(who, move |tx| art::point(tx, &of, kind, &file, now));
    let stored = stored.await;
    let (of, is_stored) = (id.to_string(), stored.is_ok());
    // What cannot be removed goes with the next picture.
    let _ = on_disk(turn, move || {
        if is_stored {
            art::sweep(&folder, &of, kind, Some(&name));
        } else {
            art::discard(&folder, &of, &name);
        }
    })
    .await;
    stored
}

fn done() -> Said {
    Said::ok(r#"{"ok":true}"#.into()).then(After::Titles)
}

/// An uploaded picture: a form with `kind` and `file`. `content_type`: the request's header. It must run to its
/// end, as `answer`.
pub async fn upload<W: Web + 'static>(
    path: &str,
    content_type: Option<&str>,
    body: Body,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Said {
    let id = part(path, 3).unwrap_or_default();
    if !is_title_id(&id) {
        return Refused::bad("Give kind and an image file").into();
    }
    if let Err(refused) = is_there(&id, who, x).await {
        return refused.into();
    }
    match take(&id, content_type, body, who, x).await {
        Ok(kind) => {
            let detail = format!("{id} {} uploaded", kind.name());
            done().then(changed(who, path, "setting_changed", detail))
        }
        Err(refused) => {
            let detail = format!("title image: {}", refused.message);
            Said::from(refused).then(changed(who, path, "upload_rejected", detail))
        }
    }
}

/// The title exists, and whoever asks is an admin.
async fn is_there<W: Web + 'static>(id: &str, who: &Admin, x: &Arc<Ctx<W>>) -> Result<(), Refused> {
    let id = id.to_string();
    x.reading(who, move |c| pictured(c, &id).map(|_| ())).await
}

async fn take<W: Web + 'static>(
    id: &str,
    content_type: Option<&str>,
    body: Body,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<ArtKind, Refused> {
    let boundary = content_type
        .and_then(boundary_of)
        .ok_or_else(|| Refused::new(415, "Send the picture as a form"))?;
    let _room = room(x).await?;
    let form = read_form(body, &boundary, UPLOAD_MAX).await?;
    let missing = || Refused::bad("Give kind and an image file");
    let kind = form.field("kind").and_then(ArtKind::named);
    let kind = kind.ok_or_else(missing)?;
    let bytes = form.into_file("file").ok_or_else(missing)?;
    // Not before all of it is here: however slow it came, nobody waited for it.
    let turn = turn(x).await?;
    put(x, who, (id, kind), bytes, &turn).await?;
    Ok(kind)
}

/// customArt.ts `/^\/[A-Za-z0-9_-]+\.(jpg|jpeg|png|webp)$/`.
fn is_tmdb_file(path: &str) -> bool {
    let parts = path.strip_prefix('/').and_then(|p| p.split_once('.'));
    parts.is_some_and(|(name, ending)| {
        (1..=100).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            && matches!(ending, "jpg" | "jpeg" | "png" | "webp")
    })
}

/// customArt.ts setCustomArtFromTmdb: one of TMDB's pictures.
async fn choose<W: Web + 'static>(
    id: String,
    body: &Json,
    path: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    let kind = body.get("kind").and_then(Json::as_str);
    let kind = kind.and_then(ArtKind::named);
    let file = body.get("tmdbPath").and_then(Json::as_str);
    let file = file.filter(|file| !file.is_empty() && is_title_id(&id));
    let (Some(kind), Some(file)) = (kind, file) else {
        return Err(Refused::bad("Give kind and tmdbPath"));
    };
    if !is_tmdb_file(file) {
        return Err(Refused::bad("Not a TMDB image path"));
    }
    is_there(&id, who, x).await?;
    let _room = room(x).await?;
    let size = if kind == ArtKind::Poster {
        "w780"
    } else {
        "original"
    };
    let bytes = from_tmdb(&format!("{IMAGES}/{size}{file}"), x).await?;
    let turn = turn(x).await?;
    put(x, who, (&id, kind), bytes, &turn).await?;
    let detail = format!("{id} {} chosen", kind.name());
    Ok(done().then(changed(who, path, "setting_changed", detail)))
}

async fn from_tmdb<W>(url: &str, x: &Ctx<W>) -> Result<Vec<u8>, Refused> {
    let headers = [("accept", "image/*"), ("user-agent", tmdb_http::AGENT)];
    let read = async {
        let got = tmdb_http::open(&x.upstream, url, &headers, tmdb_http::REDIRECTS).await?;
        if got.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !got.status.is_success() {
            return Err(format!("status {}", got.status.as_u16()));
        }
        let bytes = tmdb_http::whole(got, TMDB_MAX).await?;
        Ok(Some(bytes))
    };
    let why = match timeout(TMDB_LIMIT, read).await {
        Ok(Ok(Some(bytes))) => return Ok(bytes),
        Ok(Ok(None)) => return Err(Refused::bad("TMDB has no such picture")),
        Ok(Err(why)) => why,
        Err(_) => "no answer in time".to_string(),
    };
    crate::log(json!({ "event": "custom_art_not_fetched", "error": why }));
    Err(Refused::new(
        502,
        "TMDB did not send the picture. Nothing was changed.",
    ))
}

/// customArt.ts resetCustomArt.
async fn back<W: Web + 'static>(
    id: String,
    path: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    let kind = part(path, 5).as_deref().and_then(ArtKind::named);
    let Some(kind) = kind.filter(|_| is_title_id(&id)) else {
        return Err(Refused::bad("Bad request"));
    };
    let turn = turn(x).await?;
    let of = id.clone();
    let plan = x.reading(who, move |c| art::plan(c, &of, kind)).await?;
    let wanted = plan.wanted.clone();
    // Everything is known before anything is written.
    let known = x.apart(move |x| {
        let handle = tokio::runtime::Handle::current();
        handle.block_on(automatic(x, &wanted))
    });
    let known = known.await??;
    let now = x.now();
    let plan = x
        .writing(who, move |tx| {
            art::reset(tx, &plan, kind, &known, now)?;
            Ok(plan)
        })
        .await?;
    let folder = x.art_folder();
    let _ = on_disk(&turn, move || art::sweep_after(&folder, &plan, kind)).await;
    let detail = format!("{id} {} reset", kind.name());
    Ok(done().then(changed(who, path, "setting_changed", detail)))
}

/// What TMDB has for these titles. An error: it did not say of one, so nothing may be taken away. Without a token
/// there is nobody to ask, and the pictures stay empty, as in Node.
async fn automatic<W: Web + 'static>(
    x: &Ctx<W>,
    wanted: &[AtTmdb],
) -> Result<HashMap<AtTmdb, Automatic>, Refused> {
    let mut all = HashMap::new();
    for at in wanted {
        let (is_series, tmdb_id) = *at;
        let kind = if is_series { Kind::Series } else { Kind::Movie };
        let found = if x.has_tmdb {
            let found = by_id(&x.run_by(&*x.web), kind, tmdb_id).await;
            found.map_err(|e| Refused::broken(&e.to_string()))?
        } else {
            Match::None
        };
        let pictures = match found {
            Match::Found(meta) => Automatic {
                poster: meta.poster,
                backdrop: meta.backdrop,
                backdrop_hd: meta.backdrop_hd,
                logo: meta.details.logo,
            },
            Match::None => Automatic::default(),
            Match::NoAnswer => return Err(Refused::new(503, SILENT)),
        };
        all.insert(*at, pictures);
    }
    Ok(all)
}

// ── "Fix match" ────────────────────────────────────────────────────────────────

async fn shown_match<W: Web + 'static>(
    id: String,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    check_id(&id)?;
    let read = move |c: &Transaction<'_>| -> Result<String, Refused> {
        let sql = "SELECT type, name, year, tmdbId, imdbId, tmdbIdLocked IS NOT NULL FROM content_meta \
                   WHERE id = ?1 AND portalCategoryId IS NOT ?2";
        let found = c.query_row(sql, [id.as_str(), LOCAL_CATEGORY], |r| {
            let text = |i: usize| r.get::<_, Option<String>>(i);
            let filled = |i: usize| text(i).map(|t| t.filter(|t| !t.is_empty()));
            let kind = if text(0)?.as_deref() == Some("series") {
                "series"
            } else {
                "movie"
            };
            let tmdb_id = r.get::<_, Option<i64>>(3)?.filter(|id| *id != 0);
            Ok(object(&[
                ("id", Some(id.as_str().into())),
                ("kind", Some(kind.into())),
                ("name", Some(text(1)?.into())),
                ("year", Some(filled(2)?.into())),
                ("tmdbId", Some(tmdb_id.into())),
                ("imdbId", Some(filled(4)?.into())),
                ("locked", Some(r.get::<_, bool>(5)?.into())),
            ]))
        });
        found.optional()?.ok_or_else(unknown)
    };
    Ok(Said::ok(x.reading(who, read).await?))
}

/// It answers by itself also when it fails: some versions may be done by then, and what is stored has changed.
async fn fix<W: Web + 'static>(
    id: String,
    body: &Json,
    path: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Said {
    let wanted = match check_id(&id).and_then(|()| tmdb_id_in(body)) {
        Ok(wanted) => wanted,
        Err(refused) => return refused.into(),
    };
    let turn = match match_turn(x).await {
        Ok(turn) => turn,
        Err(refused) => return refused.into(),
    };
    let (of, by) = (id.clone(), who.clone());
    let fixed = x.apart(move |x| -> Result<_, Refused> {
        let _turn = turn;
        let web = StillAdmin::new(x, &by)?;
        let run = x.run_by(&web);
        let handle = tokio::runtime::Handle::current();
        handle.block_on(web.run(fix_match(&run, &of, wanted)))
    });
    let fixed = match fixed.await.flatten() {
        Ok(fixed) => fixed,
        Err(refused) => return refused.into(),
    };
    let refused = match fixed {
        Ok(Some(fixed)) => {
            let json = object(&[
                ("id", Some(id.as_str().into())),
                ("tmdbId", Some(fixed.tmdb_id.into())),
                ("locked", Some(fixed.is_locked.into())),
                ("versions", Some(fixed.versions.into())),
            ]);
            let detail = format!("{id} matched to {}", matched_to(wanted));
            return Said::ok(json).then(After::Titles).then(changed(
                who,
                path,
                "setting_changed",
                detail,
            ));
        }
        Ok(None) => unknown(),
        Err(NotFixed::Database(e)) => {
            let refused = not_stored(&e, "Could not save the match");
            return Said::from(refused).then(After::Titles);
        }
        Err(e @ NotFixed::NoAnswer) => Refused::new(503, e.to_string()),
        Err(NotFixed::Odd) => {
            Refused::bad("This title, or TMDB's answer for it, cannot be read exactly")
        }
        Err(e @ NotFixed::Unknown(..)) => Refused::bad(e.to_string()),
    };
    refused.into()
}

fn not_stored(error: &rusqlite::Error, message: &str) -> Refused {
    if is_busy(error) {
        return Refused::new(503, BUSY);
    }
    crate::log(json!({ "event": "admin_route_failed", "error": error.to_string() }));
    Refused::new(500, message)
}

// ── "Merge with" ───────────────────────────────────────────────────────────────

fn merge_json(merges: &Merges, m: &TitleMerge) -> String {
    object(&[
        ("type", Some(m.kind.as_str().into())),
        ("from", Some(m.from.as_str().into())),
        ("to", Some(merges.target(&m.from).into())),
        ("fromName", Some(m.from_name.as_str().into())),
        ("toName", Some(m.to_name.as_str().into())),
        ("at", Some(m.at.as_str().into())),
    ])
}

/// A title as its merges are read by.
struct Named {
    kind: String,
    name: String,
    year: Option<String>,
    tmdb_id: Option<i64>,
    category: Option<String>,
    group: Option<String>,
    trimmed: Option<String>,
}

fn named(c: &Connection, id: &str) -> Result<Named, Refused> {
    let sql = "SELECT type, IFNULL(name, ''), year, tmdbId, portalCategoryId, groupKey, NULLIF(trimmedName, '') \
               FROM content_meta WHERE id = ?1";
    let found = c.query_row(sql, [id], |r| {
        Ok(Named {
            kind: r.get(0)?,
            name: r.get(1)?,
            year: r.get(2)?,
            tmdb_id: r.get(3)?,
            category: r.get(4)?,
            group: r.get(5)?,
            trimmed: r.get(6)?,
        })
    });
    found.optional()?.ok_or_else(unknown)
}

/// What this title was merged into, and the titles merged into it.
async fn merges_of<W: Web + 'static>(
    id: String,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    check_id(&id)?;
    let rules = x.rules.clone();
    let read = move |c: &Transaction<'_>| -> Result<String, Refused> {
        let title = named(c, &id)?;
        let input = KeyInput {
            kind: &title.kind,
            name: &title.name,
            year: title.year.as_deref(),
            tmdb_id: title.tmdb_id,
            category: title.category.as_deref(),
        };
        let own = natural_group_key(&rules, &input)
            .ok_or_else(|| Refused::bad(title_store::Refused::Odd.message()))?;
        let merges = Merges::read(c)?;
        let into = merges.list().iter().find(|m| m.from == own);
        let here = merges
            .list()
            .iter()
            .filter(|m| m.from != own && title.group.as_deref() == Some(merges.target(&m.from)));
        let here: Vec<String> = here.map(|m| merge_json(&merges, m)).collect();
        Ok(format!(
            r#"{{"id":{},"type":{},"name":{},"mergedInto":{},"mergedHere":[{}]}}"#,
            json_str(&id),
            json_str(&title.kind),
            json_str(title.trimmed.as_deref().unwrap_or(&title.name)),
            into.map_or("null".to_string(), |m| merge_json(&merges, m)),
            here.join(",")
        ))
    };
    Ok(Said::ok(x.reading(who, read).await?))
}

/// `text.slice(0, units)`, but never half a character.
pub fn cut(text: &str, units: usize) -> &str {
    let mut used = 0;
    let end = text.char_indices().find_map(|(at, c)| {
        used += c.len_utf16();
        (used > units).then_some(at)
    });
    &text[..end.unwrap_or(text.len())]
}

/// Titles to merge with: the same type, by name, one of each.
async fn search_to_merge<W: Web + 'static>(
    query: Option<&str>,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    let [kind, text] = values(query, ["type", "q"]).map_err(|_| Refused::bad("Bad request"))?;
    let kind = kind.filter(|kind| matches!(kind.as_str(), "movie" | "series"));
    let kind = kind.ok_or_else(|| Refused::bad("Bad type"))?;
    let text = text.unwrap_or_default();
    let text = cut(js_trim(&text), 100);
    if len16(text) < 2 {
        x.reading(who, |_| Ok(())).await?;
        return Ok(Said::ok(r#"{"results":[]}"#.into()));
    }
    let mut like = String::from("%");
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            like.push('\\');
        }
        like.push(c);
    }
    like.push('%');
    let images = x.clone();
    let read = move |c: &Transaction<'_>| -> Result<String, Refused> {
        let sql = "SELECT id, name, trimmedName, year, poster, portalCategoryId IS 'local', groupKey \
                   FROM content_meta WHERE type = ?1 AND isRepresentative = 1 AND name LIKE ?2 ESCAPE '\\' LIMIT 30";
        let mut statement = c.prepare_cached(sql)?;
        let found = statement.query_map([&kind, &like], |r| {
            let text = |i: usize| r.get::<_, Option<String>>(i);
            let trimmed = text(2)?.filter(|t| !t.is_empty());
            Ok(object(&[
                ("id", Some(r.get::<_, String>(0)?.into())),
                ("name", Some(trimmed.or(text(1)?).into())),
                ("year", Some(text(3)?.into())),
                ("poster", Some(images.picture(text(4)?.as_deref()))),
                ("local", Some(r.get::<_, bool>(5)?.into())),
                ("group", Some(text(6)?.into())),
            ]))
        })?;
        let found = found.collect::<Result<Vec<String>, _>>()?;
        Ok(format!(r#"{{"results":[{}]}}"#, found.join(",")))
    };
    Ok(Said::ok(x.reading(who, read).await?))
}

fn not_merged(refused: &title_store::Refused, message: &str) -> Refused {
    match refused {
        title_store::Refused::Database(e) => not_stored(e, message),
        other => Refused::bad(other.message()),
    }
}

async fn merge_with<W: Web + 'static>(
    id: String,
    body: &Json,
    path: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    let into = body.get("into").filter(|into| !into.is_null());
    let into = into.map(as_text).unwrap_or_default();
    check_id(&id)?;
    check_id(&into)?;
    let detail = format!("{id} merged into {into}");
    let by = who.clone();
    let made = x.apart(move |x| {
        x.may(&by)?;
        let made = merge(&mut locked(&x.db), &x.rules, &id, &into, x.now());
        made.map_err(|e| not_merged(&e, "Could not merge the titles"))
    });
    let made = made.await??;
    let json = object(&[
        ("success", Some(true.into())),
        ("from", Some(made.from.into())),
        ("to", Some(made.to.into())),
        ("moved", Some(made.moved.into())),
    ]);
    Ok(Said::ok(json)
        .then(After::Titles)
        .then(changed(who, path, "setting_changed", detail)))
}

/// titleMerge.ts `/^(movie|series):.{1,400}$/`.
fn is_group_key(key: &str) -> bool {
    let name = key
        .strip_prefix("movie:")
        .or_else(|| key.strip_prefix("series:"));
    name.is_some_and(|name| (1..=400).contains(&len16(name)) && !name.contains(is_line_end))
}

async fn undo_merge<W: Web + 'static>(
    query: Option<&str>,
    path: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    let [from] = values(query, ["from"]).map_err(|_| Refused::bad("Bad request"))?;
    let from = from.filter(|from| is_group_key(from));
    let from = from.ok_or_else(|| Refused::bad("Bad key"))?;
    let detail = format!("merge of {from} undone");
    let by = who.clone();
    let made = x.apart(move |x| {
        x.may(&by)?;
        let made = unmerge(&mut locked(&x.db), &x.rules, &from, x.now());
        made.map_err(|e| not_merged(&e, "Could not undo the merge"))
    });
    let made = made.await??;
    let made = made.ok_or_else(|| Refused::new(404, "No such merge"))?;
    let json = object(&[
        ("success", Some(true.into())),
        ("moved", Some(made.moved.into())),
    ]);
    Ok(Said::ok(json)
        .then(After::Titles)
        .then(changed(who, path, "setting_changed", detail)))
}

// ── the search both "Fix match" pages share ────────────────────────────────────

fn tmdb_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Movie => "movie",
        Kind::Series => "tv",
    }
}

/// The title a pasted id or link means (tmdb.ts idInQuery).
#[derive(Debug, PartialEq)]
enum Pasted {
    Imdb(String),
    Tmdb(i64),
}

fn id_in(query: &str) -> Option<Pasted> {
    static IMDB: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = r"(?i)(?:^|imdb\.com/title/)(tt[0-9]{6,})(?:[/?#].*)?$";
        Regex::new(pattern).expect("an IMDb id")
    });
    static TMDB: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = r"(?i)themoviedb\.org/(?:movie|tv)/([0-9]+)";
        Regex::new(pattern).expect("a TMDB link")
    });
    let query = js_trim(query);
    if let Some(found) = IMDB.captures(query) {
        return Some(Pasted::Imdb(found[1].to_ascii_lowercase()));
    }
    let is_number = (1..=9).contains(&query.len()) && query.bytes().all(|b| b.is_ascii_digit());
    let id = match TMDB.captures(query) {
        Some(found) => found[1].parse::<i64>().ok(),
        None if is_number => query.parse().ok(),
        None => None,
    };
    id.filter(|id| (*id as f64) <= SAFE).map(Pasted::Tmdb)
}

/// tmdb.ts searchTmdbCandidates: titles for the admin to choose from, as a JSON list. An error: TMDB did not
/// answer, so an empty list would say what is not known.
pub async fn candidates<W: Web>(
    web: &W,
    kind: Kind,
    query: &str,
    year: Option<&str>,
) -> Result<String, Refused> {
    let word = tmdb_word(kind);
    let query = cut(js_trim(query), 200);
    // Anything else would be a part of the question.
    let is_year = |y: &&str| (1..=4).contains(&y.len()) && y.bytes().all(|b| b.is_ascii_digit());
    let year = year.filter(is_year);
    let mut is_silent = false;
    let mut found: Vec<Json> = Vec::new();
    let pasted = id_in(query);
    // A bare number can also be a title: it is searched as well.
    let is_name = pasted.is_none() || query.bytes().all(|b| b.is_ascii_digit());
    let tmdb_id = match pasted {
        Some(Pasted::Tmdb(id)) => Some(id),
        Some(Pasted::Imdb(id)) => {
            let path = format!("/find/{id}?external_source=imdb_id");
            match web.tmdb(&path).await {
                Answer::Json(answer) => {
                    let list = format!("{word}_results");
                    answer[list.as_str()][0]["id"].as_i64()
                }
                Answer::Missing | Answer::NoAnswer => {
                    is_silent = true;
                    None
                }
            }
        }
        None => None,
    };
    if let Some(id) = tmdb_id.filter(|id| *id != 0) {
        match web.tmdb(&format!("/{word}/{id}")).await {
            Answer::Json(title) => found.push(title),
            Answer::Missing => {}
            Answer::NoAnswer => is_silent = true,
        }
    }
    let mut years = Vec::new();
    if is_name {
        years.push(year);
        if year.is_some() {
            years.push(None);
        }
    }
    for year in years {
        let path = search_path(kind == Kind::Movie, query, year);
        // A 404 to a search is not TMDB's word on it.
        let titles = match web.tmdb(&path).await {
            Answer::Json(mut answer) => answer.get_mut("results").map(Json::take),
            Answer::Missing | Answer::NoAnswer => None,
        };
        match titles {
            Some(Json::Array(titles)) => found.extend(titles),
            _ => is_silent = true,
        }
    }
    let mut seen = HashSet::new();
    let shown: Vec<String> = found
        .iter()
        .filter_map(|title| {
            let id = title["id"].as_i64().filter(|id| *id != 0)?;
            seen.insert(id).then(|| candidate(id, title))
        })
        .take(FOUND_MAX)
        .collect();
    if shown.is_empty() && is_silent {
        return Err(Refused::new(
            503,
            "TMDB does not answer. Is its token set in Settings?",
        ));
    }
    Ok(format!("[{}]", shown.join(",")))
}

fn candidate(id: i64, title: &Json) -> String {
    let filled = |name: &str| title[name].as_str().filter(|text| !text.is_empty());
    let date = filled("release_date").or_else(|| filled("first_air_date"));
    let poster = filled("poster_path").map(|path| format!("{IMAGES}/w342{path}"));
    let name = filled("title").or_else(|| filled("name"));
    object(&[
        ("tmdbId", Some(id.into())),
        ("title", Some(name.unwrap_or("").into())),
        ("year", Some(date.map(|date| cut(date, 4)).into())),
        ("poster", Some(poster.into())),
        ("overview", Some(filled("overview").into())),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom_art::tests::{Folder, PNG};
    use crate::multipart::tests::whole;
    use crate::tmdb_http::component;
    use bytes::Bytes;
    use portalcast_titles::testing::{Stand, away, database, film, title};
    use rusqlite::types::ValueRef;
    use std::collections::BTreeMap;
    use std::fs;

    const NOW: u64 = 1_798_000_000_000;
    const BOUNDARY: &str = "----made0up";

    /// The columns that are recorded.
    const TABLES: [(&str, &str); 5] = [
        (
            "content_meta",
            "id, artLocked, poster, backdrop, backdropHd, logo, tmdbId, tmdbIdLocked, groupKey",
        ),
        ("libraries", "id, name, kind, source, folders, enabled"),
        ("local_items", "id, tmdbIdLocked, matchedTmdbId"),
        ("media_files", "id"),
        ("system_config", "key, value"),
    ];

    fn recorded() -> Json {
        serde_json::from_str(include_str!("../../../tests/cases/admin-titles.json")).unwrap()
    }

    /// A server with a database, a data folder and a media folder of its own.
    struct World {
        folder: Folder,
        media: String,
        db: Arc<Mutex<Connection>>,
        settings: Settings,
        upstream: Arc<Upstream>,
        shared: Arc<Shared>,
    }

    impl World {
        fn new(tables: &Json, settings: &Json, port: u16) -> World {
            let folder = Folder::new();
            fs::create_dir_all(folder.0.join("data")).unwrap();
            fs::create_dir_all(folder.0.join("media")).unwrap();
            let media = fs::canonicalize(folder.0.join("media")).unwrap();
            let media = media.to_str().unwrap().replace(r"\\?\", "");
            let saved = Connection::open_in_memory().unwrap();
            saved
                .execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            for (key, value) in settings.as_object().unwrap() {
                let value = json!({ "v": value }).to_string();
                let value = value.replace("<media>", &quoted(&media));
                saved
                    .execute(
                        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, '', '')",
                        [format!("setting:{key}"), value],
                    )
                    .unwrap();
            }
            World {
                settings: Settings::load(&saved, None).unwrap(),
                db: Arc::new(database(tables)),
                upstream: tmdb_http::stand_in(port, &["image.tmdb.org"]),
                shared: Arc::default(),
                folder,
                media,
            }
        }

        fn ctx<W>(&self, web: W) -> Arc<Ctx<W>> {
            Arc::new(Ctx {
                db: self.db.clone(),
                web: Arc::new(web),
                has_tmdb: true,
                rules: Arc::new(Rules::new(None)),
                imdb: None,
                upstream: self.upstream.clone(),
                resolver: Arc::default(),
                facts: Arc::default(),
                settings: self.settings.clone(),
                secret: Arc::new(Secret::from_value("made up for this test")),
                database: self.folder.0.join("data/database.db"),
                origin: "http://play.example.org".into(),
                shared: self.shared.clone(),
                scan: Arc::new(|_: Scan, _: Option<i64>| {}),
            })
        }

        /// The recorded columns of every table.
        fn rows(&self) -> BTreeMap<String, Vec<Json>> {
            let c = locked(&self.db);
            let all = TABLES.iter().map(|(table, columns)| {
                let mut read = c
                    .prepare(&format!("SELECT {columns} FROM {table} ORDER BY 1"))
                    .unwrap();
                let names: Vec<&str> = columns.split(", ").collect();
                let rows = read.query_map([], |r| {
                    let mut row = serde_json::Map::new();
                    for (i, name) in names.iter().enumerate() {
                        let value = match r.get_ref(i)? {
                            ValueRef::Null => Json::Null,
                            ValueRef::Integer(n) => n.into(),
                            ValueRef::Text(t) => self.plain(std::str::from_utf8(t).unwrap()).into(),
                            other => panic!("{other:?}"),
                        };
                        row.insert((*name).to_string(), value);
                    }
                    Ok(Json::Object(row))
                });
                let rows: Vec<Json> = rows.unwrap().map(Result::unwrap).collect();
                (table.to_string(), rows)
            });
            all.collect()
        }

        /// Without what differs from run to run: where the media are, signatures, and the number in a file's
        /// name, which Node's has not.
        fn plain(&self, text: &str) -> String {
            let text = text.replace(&quoted(&self.media), "<media>");
            let signature = Regex::new(r"([&?]s=)[\w-]+").unwrap();
            let number = Regex::new(r#""(poster|backdrop|logo)\.[0-9]+\."#).unwrap();
            let text = signature.replace_all(&text, "${1}<signed>");
            number.replace_all(&text, "\"${1}.").into_owned()
        }

        async fn ask<W: Web + 'static>(&self, who: &Admin, x: &Arc<Ctx<W>>, step: &Json) -> Said {
            let (method, url) = (&step["ask"][0], step["ask"][1].as_str().unwrap());
            let method: Method = method.as_str().unwrap().parse().unwrap();
            let (path, query) = match url.split_once('?') {
                Some((path, query)) => (path, Some(query.to_string())),
                None => (url, None),
            };
            if is_upload(&method, path) {
                let text = step["form"]["text"].as_str().unwrap();
                let bytes: Vec<u8> = text.chars().map(|c| u8::try_from(c).unwrap()).collect();
                let kind = step["form"]["type"].as_str();
                return upload(path, kind, whole(&bytes), who, x).await;
            }
            let query = query.map(|query| match query.strip_prefix("path=<media>") {
                Some(rest) => format!("path={}", component(&format!("{}{rest}", self.media))),
                None => query,
            });
            let body = step.get("body").map(Json::to_string).unwrap_or_default();
            let asked = Asked {
                method,
                path: path.into(),
                query,
                body: Bytes::from(body.replace("<media>", &quoted(&self.media))),
            };
            answer(asked, who, x).await
        }

        fn art(&self, of: &str) -> Vec<String> {
            self.folder.names(&format!("data/custom-art/{of}"))
        }
    }

    /// A text as it stands inside JSON.
    fn quoted(text: &str) -> String {
        json_str(text).trim_matches('"').to_string()
    }

    fn admin(user: Option<i64>) -> Admin {
        Admin {
            user,
            ip: "192.0.2.1".into(),
            agent: None,
        }
    }

    fn events(said: &Said) -> Vec<(String, String)> {
        let events = said.after.iter().filter_map(|after| match after {
            After::Event(e) => Some((e.kind.clone(), e.detail.clone().unwrap())),
            _ => None,
        });
        events.collect()
    }

    /// Node's answer where this one says more on purpose: pictures as this server's addresses, and the scan a new
    /// library has not had yet (`first_made`: the first id of a library made during the scenario; Node had read it
    /// by the time the list was asked for, the scans of these tests do not run).
    fn expected(x: &Ctx<Stand>, world: &World, step: &Json, first_made: i64) -> Option<Json> {
        let url = step["ask"][1].as_str().unwrap();
        let mut node: Json = serde_json::from_str(step["text"].as_str().unwrap()).unwrap();
        if step["ask"][0] == "POST" && url == "/api/admin/libraries" && step["status"] == 200 {
            node["lastScanAt"] = Json::Null;
            node["lastScanSummary"] = Json::Null;
            return Some(node);
        }
        if step["ask"][0] == "GET" && url == "/api/admin/libraries" {
            for library in node["items"].as_array_mut()? {
                if library["id"].as_i64()? >= first_made {
                    library["lastScanAt"] = Json::Null;
                    library["lastScanSummary"] = Json::Null;
                }
            }
            return Some(node);
        }
        if step["ask"][0] == "GET" && url.ends_with("/images") && step["status"] == 200 {
            // Node lists logos it does not take when they are chosen (`choices`).
            let is_svg = |logo: &Json| logo["path"].as_str().is_some_and(|p| p.ends_with(".svg"));
            let logos = node["choices"]["logos"].as_array_mut()?;
            let all = logos.len();
            logos.retain(|logo| !is_svg(logo));
            return (logos.len() < all).then_some(node);
        }
        let list = if url.contains("/merge-search?") {
            "results"
        } else if url.contains("/items") && !url.contains("/items/") {
            "items"
        } else {
            return None;
        };
        for title in node[list].as_array_mut()? {
            let shown = x.picture(title["poster"].as_str());
            title["poster"] = shown.as_str().map(|url| world.plain(url)).into();
        }
        Some(node)
    }

    // The folders of the media root are named as Node saw them on a system where links need no permission.
    #[cfg(unix)]
    #[tokio::test]
    async fn every_request_is_answered_and_stored_as_node_does() {
        let data = recorded();
        let (stub, port) = portalcast_net::testing::sites::Stub::start().await;
        let mut stricter = Vec::new();
        let mut same = 0;
        for scenario in data["scenarios"].as_array().unwrap() {
            let world = World::new(&scenario["tables"], &scenario["settings"], port);
            for name in data["folders"].as_array().unwrap() {
                let name = name.as_str().unwrap();
                fs::create_dir_all(world.folder.0.join("media").join(name)).unwrap();
            }
            fs::create_dir(world.folder.0.join("outside")).unwrap();
            fs::write(world.folder.0.join("media/a file"), "").unwrap();
            std::os::unix::fs::symlink(
                world.folder.0.join("outside"),
                world.folder.0.join("media/way out"),
            )
            .unwrap();
            let first_made = scenario["tables"]["libraries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|library| library["id"].as_i64())
                .max()
                .unwrap_or(0)
                + 1;
            for step in scenario["steps"].as_array().unwrap() {
                let what = format!("{}: {} {}", scenario["name"], step["ask"], step["body"]);
                let asks = step["asks"].as_array().unwrap();
                let pages = asks
                    .iter()
                    .map(|a| (a["ask"].as_str().unwrap().to_string(), a.clone()));
                stub.show(Json::Object(pages.collect()));
                let x = world.ctx(Stand::new(step["now"].as_u64().unwrap(), asks, None));
                let before = world.rows();
                let said = world.ask(&admin(None), &x, step).await;
                let after = world.rows();
                for (_, detail) in events(&said) {
                    assert!(
                        !detail.contains(&world.media) && !detail.contains("made up"),
                        "{what}"
                    );
                }
                if step.get("differs").is_some() {
                    assert_eq!(before, after, "{what}");
                    stricter.push(said.status);
                    continue;
                }
                assert_eq!(said.status, step["status"], "{what}: {}", said.json);
                let text = world.plain(&said.json);
                match expected(&x, &world, step, first_made) {
                    Some(node) => {
                        assert_eq!(serde_json::from_str::<Json>(&text).unwrap(), node, "{what}");
                    }
                    None => assert_eq!(text, step["text"].as_str().unwrap(), "{what}"),
                }
                for (table, rows) in &after {
                    let node = match step["after"].get(table) {
                        Some(node) => node.as_array().unwrap(),
                        None => &before[table],
                    };
                    assert_eq!(rows, node, "{what}: {table}");
                }
                let is_told = said
                    .after
                    .iter()
                    .any(|after| matches!(after, After::Titles));
                assert!(
                    is_told || before["content_meta"] == after["content_meta"],
                    "{what}"
                );
                assert!(before == after || !events(&said).is_empty(), "{what}");
                same += 1;
            }
            if scenario["name"] == "own pictures" {
                let kinds = |of: &str| -> Vec<String> {
                    let names = world.art(of).into_iter();
                    names
                        .map(|n| {
                            format!(
                                "{}.{}",
                                n.split('.').next().unwrap(),
                                n.rsplit('.').next().unwrap()
                            )
                        })
                        .collect()
                };
                assert_eq!(kinds("movie_1"), ["poster.png"]);
                assert_eq!(kinds("movie_2"), ["backdrop.webp"]);
                assert_eq!(kinds("series_L4"), ["logo.jpg"]);
                assert_eq!(kinds("movie_9"), ["backdrop.webp", "poster.webp"]);
            }
        }
        // Where the recording says how they differ, in its order.
        assert_eq!(
            stricter,
            [
                400, 400, 400, 400, 400, 415, 415, 404, 400, 503, 503, 503, 200, 404
            ]
        );
        assert_eq!(same + stricter.len(), 142);
    }

    fn form(kind: &str, bytes: &[u8]) -> Body {
        let head = format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\n{kind}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a\"\r\n\r\n"
        );
        let end = format!("\r\n--{BOUNDARY}--\r\n");
        whole(&[head.as_bytes(), bytes, end.as_bytes()].concat())
    }

    async fn send(world: &World, x: &Arc<Ctx<Stand>>, body: Body) -> Said {
        let kind = format!("multipart/form-data; boundary={BOUNDARY}");
        let path = "/api/admin/titles/movie_1/images/upload";
        let said = upload(path, Some(&kind), body, &admin(None), x).await;
        assert!(
            world
                .art("movie_1")
                .iter()
                .all(|name| !name.ends_with(".part"))
        );
        said
    }

    #[tokio::test]
    async fn a_picture_that_cannot_be_kept_leaves_the_old_one() {
        let tables = json!({ "content_meta": [title("movie_1", json!({}))] });
        let world = World::new(&tables, &json!({}), 1);
        let x = world.ctx(Stand::new(NOW, &[], None));
        let said = send(&world, &x, form("poster", PNG)).await;
        assert_eq!((said.status, said.json.as_str()), (200, r#"{"ok":true}"#));
        assert_eq!(
            events(&said),
            [("setting_changed".into(), "movie_1 poster uploaded".into())]
        );
        let (files, rows) = (world.art("movie_1"), world.rows());
        assert_eq!(files.len(), 1);
        // Neither a picture that is none, nor one too large, nor a database that refuses takes it away.
        let large = vec![b'x'; UPLOAD_MAX];
        for (bytes, status) in [(&b"not a picture at all"[..], 400), (&large[..], 413)] {
            let said = send(&world, &x, form("poster", bytes)).await;
            assert_eq!(said.status, status);
            assert_eq!(events(&said)[0].0, "upload_rejected");
        }
        let refuse =
            "CREATE TRIGGER no BEFORE UPDATE ON content_meta BEGIN SELECT RAISE(ABORT, 'no'); END";
        locked(&world.db).execute_batch(refuse).unwrap();
        assert_eq!(send(&world, &x, form("poster", PNG)).await.status, 500);
        let reset = json!({ "ask": ["DELETE", "/api/admin/titles/movie_1/images/poster"] });
        assert_eq!(world.ask(&admin(None), &x, &reset).await.status, 500);
        assert_eq!((world.art("movie_1"), world.rows()), (files, rows));
        locked(&world.db).execute_batch("DROP TRIGGER no").unwrap();
        assert_eq!(world.ask(&admin(None), &x, &reset).await.status, 200);
        assert!(world.art("movie_1").is_empty());
    }

    #[tokio::test]
    async fn without_tmdb_a_picture_stays_and_without_a_token_it_goes() {
        let tables = json!({ "content_meta": [title("movie_1", json!({ "tmdbId": 5 }))] });
        let world = World::new(&tables, &json!({}), 1);
        let x = world.ctx(Stand::new(NOW, &[], Some(away())));
        assert_eq!(send(&world, &x, form("poster", PNG)).await.status, 200);
        let (files, rows) = (world.art("movie_1"), world.rows());
        let reset = json!({ "ask": ["DELETE", "/api/admin/titles/movie_1/images/poster"] });
        let said = world.ask(&admin(None), &x, &reset).await;
        assert_eq!((said.status, said.after.len()), (503, 0));
        assert_eq!((world.art("movie_1"), world.rows()), (files, rows));
        assert_eq!(x.web.asked(), [film(5)]);
        let mut alone = world.ctx(Stand::new(NOW, &[], None));
        Arc::get_mut(&mut alone).unwrap().has_tmdb = false;
        assert_eq!(world.ask(&admin(None), &alone, &reset).await.status, 200);
        assert_eq!(world.rows()["content_meta"][0]["poster"], Json::Null);
        assert!(world.art("movie_1").is_empty());
    }

    #[tokio::test]
    async fn whoever_is_no_admin_now_changes_and_sees_nothing() {
        let tables = json!({
            "content_meta": [title("movie_1", json!({})), title("movie_2", json!({}))],
            "libraries": [{ "id": 1, "name": "Films", "folders": "[]", "enabled": 1 }],
            "local_items": [{ "id": 1, "libraryId": 1, "kind": "movie", "name": "One" }],
            "users": [{ "id": 5, "email": "a@example.org", "role": "user", "isActive": 1 }],
        });
        let world = World::new(&tables, &json!({}), 1);
        let x = world.ctx(Stand::new(NOW, &[], None));
        let before = world.rows();
        let type_and_text =
            json!({ "type": format!("multipart/form-data; boundary={BOUNDARY}"), "text": "" });
        for (method, url) in [
            ("GET", "/api/admin/titles/movie_1/images"),
            ("POST", "/api/admin/titles/movie_1/images"),
            ("POST", "/api/admin/titles/movie_1/images/upload"),
            ("DELETE", "/api/admin/titles/movie_1/images/poster"),
            ("GET", "/api/admin/titles/movie_1/match"),
            ("POST", "/api/admin/titles/movie_1/match"),
            ("GET", "/api/admin/titles/movie_1/merges"),
            ("GET", "/api/admin/titles/merge-search?type=movie&q=movie"),
            ("POST", "/api/admin/titles/movie_1/merge"),
            ("DELETE", "/api/admin/title-merges?from=movie:a"),
            ("GET", "/api/admin/libraries"),
            ("POST", "/api/admin/libraries"),
            ("PUT", "/api/admin/libraries/1"),
            ("DELETE", "/api/admin/libraries/1"),
            ("POST", "/api/admin/libraries/1/scan"),
            ("POST", "/api/admin/libraries/all/scan"),
            ("GET", "/api/admin/libraries/browse"),
            ("GET", "/api/admin/libraries/match-search?q=a"),
            ("GET", "/api/admin/libraries/1/items"),
            ("POST", "/api/admin/libraries/items/1/match"),
            ("GET", "/api/admin/jellyfin/test"),
        ] {
            let mut step = json!({ "ask": [method, url], "form": type_and_text });
            if method == "POST" || method == "PUT" {
                step["body"] = json!({ "kind": "poster", "tmdbPath": "/a.jpg", "into": "movie_2", "name": "x" });
            }
            let said = world.ask(&admin(Some(5)), &x, &step).await;
            assert_eq!(said.status, 403, "{method} {url}: {}", said.json);
        }
        assert_eq!(world.rows(), before);
        assert!(!world.shared.scans.is_running());
        let gone = json!({ "ask": ["GET", "/api/admin/libraries/1/other"] });
        assert_eq!(world.ask(&admin(None), &x, &gone).await.status, 404);
    }

    #[tokio::test]
    async fn a_library_is_not_emptied_while_it_is_read() {
        let tables =
            json!({ "libraries": [{ "id": 1, "name": "Films", "folders": "[]", "enabled": 1 }] });
        let world = World::new(&tables, &json!({}), 1);
        let x = world.ctx(Stand::new(NOW, &[], None));
        let turn = world.shared.scans.begin().unwrap();
        let ask = |method: &str, url: &str| json!({ "ask": [method, url] });
        let remove = ask("DELETE", "/api/admin/libraries/1");
        assert_eq!(world.ask(&admin(None), &x, &remove).await.status, 409);
        let scan = ask("POST", "/api/admin/libraries/all/scan");
        let said = world.ask(&admin(None), &x, &scan).await;
        assert_eq!(said.json, r#"{"started":false,"scanning":true}"#);
        assert!(turn.finish().is_none());
        let said = world.ask(&admin(None), &x, &scan).await;
        assert_eq!(said.json, r#"{"started":true,"scanning":true}"#);
        assert_eq!(world.ask(&admin(None), &x, &remove).await.status, 200);
        assert!(world.rows()["libraries"].is_empty());
        assert!(!world.shared.scans.is_running());
    }

    /// A body that begins and never goes on.
    struct Slow;

    impl hyper::body::Body for Slow {
        type Data = Bytes;
        type Error = crate::body::BoxError;

        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
            std::task::Poll::Pending
        }
    }

    #[tokio::test]
    async fn a_slow_upload_holds_up_no_other() {
        use http_body_util::BodyExt;
        let tables = json!({ "content_meta": [title("movie_1", json!({}))] });
        let mut world = World::new(&tables, &json!({}), 1);
        world.shared = Arc::new(Shared {
            wait: Duration::from_millis(20),
            ..Shared::default()
        });
        let x = world.ctx(Stand::new(NOW, &[], None));
        tokio::select! {
            biased;
            _ = send(&world, &x, Slow.boxed_unsync()) => panic!("it never ends"),
            said = send(&world, &x, form("poster", PNG)) => assert_eq!(said.status, 200),
        }
        // Only so many are taken in at once.
        let held = world
            .shared
            .held
            .clone()
            .acquire_many_owned(3)
            .await
            .unwrap();
        assert_eq!(send(&world, &x, form("poster", PNG)).await.status, 503);
        drop(held);
        // One at a time is stored.
        let turn = world.shared.pictures.clone().lock_owned().await;
        assert_eq!(send(&world, &x, form("poster", PNG)).await.status, 503);
        drop(turn);
        assert_eq!(send(&world, &x, form("poster", PNG)).await.status, 200);
        assert_eq!(world.art("movie_1").len(), 1);
    }

    /// TMDB, while whose answer is on its way the admin's role is taken away.
    struct Demoting(Stand, Arc<Mutex<Connection>>);

    impl Pace for Demoting {
        fn now_ms(&self) -> u64 {
            self.0.now_ms()
        }

        async fn wait(&self, ms: u64) {
            self.0.wait(ms).await;
        }
    }

    impl Web for Demoting {
        async fn tmdb(&self, path: &str) -> Answer {
            let demote = "UPDATE users SET role = 'user'";
            locked(&self.1).execute_batch(demote).unwrap();
            self.0.tmdb(path).await
        }

        fn omdb_keys(&self) -> usize {
            0
        }

        async fn omdb(&self, _: usize, _: &str) -> Got {
            unreachable!()
        }

        async fn tvmaze(&self, _: &str) -> Got {
            unreachable!()
        }

        async fn ratings_file(&self, _: Take<'_>) -> Result<(), String> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn a_match_waits_its_turn_and_is_stored_only_for_an_admin() {
        let tables = json!({
            "content_meta": [title("movie_1", json!({})), title("movie_L1", json!({ "portalCategoryId": "local" }))],
            "libraries": [{ "id": 1, "name": "Films", "folders": "[]", "enabled": 1 }],
            "local_items": [{ "id": 1, "libraryId": 1, "kind": "movie", "name": "One" }],
            "users": [{ "id": 5, "email": "a@example.org", "role": "admin", "isActive": 1 }],
        });
        let mut world = World::new(&tables, &json!({}), 1);
        world.shared = Arc::new(Shared {
            wait: Duration::from_millis(20),
            ..Shared::default()
        });
        let before = world.rows();
        let answer = json!({ "json": { "id": 7, "title": "One" } });
        let web = Stand::new(NOW, &[], Some(answer));
        let x = world.ctx(Demoting(web, world.db.clone()));
        for url in [
            "/api/admin/titles/movie_1/match",
            "/api/admin/libraries/items/1/match",
        ] {
            let step = json!({ "ask": ["POST", url], "body": { "tmdbId": 7 } });
            let turn = world.shared.matches.clone().lock_owned().await;
            assert_eq!(world.ask(&admin(Some(5)), &x, &step).await.status, 503);
            drop(turn);
            let promote = "UPDATE users SET role = 'admin'";
            locked(&world.db).execute_batch(promote).unwrap();
            let asked = x.web.0.asked().len();
            assert_eq!(world.ask(&admin(Some(5)), &x, &step).await.status, 403);
            assert_eq!(x.web.0.asked().len(), asked + 1, "{url}");
            assert_eq!(world.rows(), before, "{url}");
            // Whoever stays one.
            assert_eq!(world.ask(&admin(None), &x, &step).await.status, 200);
            assert_ne!(world.rows(), before, "{url}");
            let back = "UPDATE content_meta SET tmdbId = NULL, tmdbIdLocked = NULL, poster = NULL, backdrop = NULL, backdropHd = NULL, logo = NULL, groupKey = 'g:' || id;
                UPDATE local_items SET tmdbIdLocked = NULL, matchedTmdbId = NULL";
            locked(&world.db).execute_batch(back).unwrap();
        }
    }

    #[test]
    fn a_pasted_id_or_link_names_a_title() {
        let imdb = |id: &str| Some(Pasted::Imdb(id.into()));
        for (query, found) in [
            ("tt3741834", imdb("tt3741834")),
            (
                " https://www.IMDB.com/title/TT3741834/?ref_=fn ",
                imdb("tt3741834"),
            ),
            (
                "https://www.themoviedb.org/tv/334543-lion",
                Some(Pasted::Tmdb(334_543)),
            ),
            ("603", Some(Pasted::Tmdb(603))),
            ("1234567890", None),
            ("themoviedb.org/movie/99999999999999999999999", None),
            ("Lion 2016", None),
            ("tt12", None),
            ("", None),
        ] {
            assert_eq!(id_in(query), found, "{query}");
        }
    }

    #[tokio::test]
    async fn a_year_is_never_a_part_of_the_question() {
        let answer = json!({ "json": { "results": [] } });
        let web = Stand::new(NOW, &[], Some(answer));
        for year in ["2019&page=2", "", "20199", "x"] {
            let found = candidates(&web, Kind::Movie, "a&b", Some(year)).await;
            assert_eq!(found.unwrap(), "[]");
        }
        let path = "/search/movie?query=a%26b&language=en-US";
        assert_eq!(web.asked(), [path; 4]);
    }
}
