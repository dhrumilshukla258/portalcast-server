//! My Library's own routes (src/routes/library/stream.ts): GET and HEAD /api/local/stream (a file, with
//! ranges), /api/local/subtitle, /api/local/jf/* (what Jellyfin converts) and /api/images/local
//! (local_images.rs), and the link an app plays a file by (src/content/library/catalog.ts localPlayLink).
//! rust/tests/cases/local-files.json is recorded from Node.
//!
//! **What is opened.** A request names a stream token or a signed address, never a path. Of those only an
//! id is used; the path comes from the library's tables, and is opened by the rules of `Place`:
//! 1. its folder is, or is below, a folder set for the library its row belongs to (Admin › Libraries);
//! 2. what follows is made of plain names: no `..`, no root, no drive, no stream name;
//! 3. with every link followed, it is still inside that folder, and is an ordinary file;
//! 4. it is opened by that resolved path, and then looked at again: a link put in its place meanwhile
//!    does not help.
//!
//! What fails any of these is answered as a file that is gone, and logged by its id. Node keeps no such
//! rules, so a file it is to give to ffmpeg passes them here first. No path, no Jellyfin address and no
//! key is in an answer, a header or a log line (the one exception: jellyfin_relay.rs `direct_link`).
//!
//! **A disk that sleeps or hangs** holds up only who asks for its files: each library folder has at most
//! `DISK_TURNS` threads, all together `LIBRARY_THREADS`, and nothing waits in the pool itself. One that
//! starts is waited for. While work on it is overdue, nobody waits for a place there. Such a request is
//! answered here too: in Node it would hold one of the four threads all files share.
//!
//! **Memory.** A file goes out in pieces of `PIECE`, the next one read when the app has taken the one
//! before. The connection holds one more at most, so a viewer costs about half a megabyte.
//!
//! A file's row and size are read for every request (Node keeps them 15 s): a file that changed is sent
//! with its new size at once. One cut short while it is sent breaks the answer off, so that no app
//! takes it for whole.
//!
//! What needs ffmpeg (/api/local/hls/*, ass and ssa subtitles) is answered by local_hls.rs once `use_tools`
//! was called; before that it is left to Node. Pictures are scaled here in any case (picture_sizes.rs).
//! Left to Node: an empty file, tokens not known here, stored values and requests of a form this does not read.

use crate::access_log::{AccessLog, logged_query};
use crate::api::{self, Stamp};
use crate::body::{Body, BoxError};
use crate::hapi_bytes::{self, End, Made, Payload};
use crate::jellyfin_relay::{
    Ids, Jellyfin, Link, Pass, ROOT, app_base, direct_link, first_sound, may_ask, needs_converting,
    no_range, plays_sound, session_of,
};
use crate::local_hls::{self, Tools};
use crate::local_images::Pictures;
use crate::media_probe::Programs;
use crate::secret::Secret;
use crate::settings::{Settings, js_trim};
use crate::stream_events::{StreamEvents, refusal};
use crate::stream_relay::Answered;
use crate::stream_tokens::{Entry, Found, ItemType, Kind, Meta, Own, RequestLine, StreamTokens};
use crate::time::now_ms;
use crate::upstream::{Facts, Resolver};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Frame, SizeHint};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use portalcast_base::query::values;
use regex::Regex;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

/// Why a request is left to Node (left_to_node.rs).
pub type Left = &'static str;

/// A file of My Library to be played: what local_files.rs makes the link of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalPlay<'a> {
    /// `LF<number>`.
    pub id: &'a str,
    pub title: Option<&'a str>,
    /// "web" for the web app.
    pub client: Option<&'a str>,
}

const PIECE: u64 = 256 * 1024;
/// Files open at once, a paused viewer's too. Node has no limit: past it a request is Node's.
const FILES_MAX: usize = 512;
/// Threads at work on one library folder, and on all of them together. With the 4 of image_cache.rs that
/// is 12 of the 32 blocking threads (front.rs): however many disks hang, the others stay free.
const DISK_TURNS: usize = 4;
const LIBRARY_THREADS: usize = 8;
/// Finding and opening a file, or its next piece: a disk may have to start for it. As long again for a
/// place before that.
const DISK_WAIT: Duration = Duration::from_secs(30);
/// How long a link waits for the look at its file. That goes on, and has started the disk.
const LINK_WAIT: Duration = Duration::from_secs(5);
/// Disks remembered: the folders set in Admin, and a few they were before.
const DISKS_MAX: usize = 64;
const SUBTITLE_MAX: u64 = 8 * 1024 * 1024;
/// How long a viewer's Jellyfin login counts as checked, and how many are remembered.
const LOGIN_FOR: Duration = Duration::from_secs(600);
const LOGINS_MAX: usize = 1000;
const MAX_SAFE: i64 = (1 << 53) - 1;

const STREAM: &str = "/api/local/stream";
const SUBTITLE: &str = "/api/local/subtitle";
const PLAYLIST: &str = "/api/local/jf/master.m3u8";
const PART: &str = "/api/local/jf/part";
const FALLBACK: &str = "/api/local/hls/index.m3u8";
const FALLBACK_PART: &str = "/api/local/hls/seg.ts";
const PICTURE: &str = "/api/images/local";

const NO_LINK: &str = "Invalid or expired link";
const NOT_REACHABLE: &str = "The file is not reachable (is the disk online?)";
const PRIVATE: &str = "private, no-store";
/// catalog.ts LOCAL_CATEGORY_TITLE.
const LIBRARY: &str = "My Library";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Stream,
    Subtitle,
    Playlist,
    Part,
    /// ffmpeg's, so Node's.
    Fallback,
    Picture,
}

impl Route {
    fn of(path: &str) -> Option<Route> {
        Some(match path {
            STREAM => Route::Stream,
            SUBTITLE => Route::Subtitle,
            PLAYLIST => Route::Playlist,
            PART => Route::Part,
            FALLBACK | FALLBACK_PART => Route::Fallback,
            PICTURE => Route::Picture,
            _ => return None,
        })
    }
}

/// Whether a request is for one of these routes; `answer` may still leave it.
pub fn is_asked(method: &Method, path: &str) -> bool {
    (*method == Method::GET || *method == Method::HEAD) && Route::of(path).is_some()
}

/// The settings these routes read.
#[derive(Clone, Default)]
pub struct Config {
    pub jellyfin_url: String,
    pub jellyfin_key: String,
    pub jellyfin_app_url: String,
    /// Viewers signed in with Jellyfin play straight from it.
    pub direct_streams: bool,
    /// The web app gets what it cannot play in another form.
    pub browser_fallback: bool,
    pub custom_art: PathBuf,
    pub image_cache: PathBuf,
}

impl Config {
    pub fn read(settings: &Settings, database: &Path) -> Config {
        // customArt.ts customArtFolder.
        let chosen = js_trim(settings.text("customArtFolder"));
        let custom_art = if chosen.is_empty() {
            let data = database.parent().unwrap_or(Path::new("."));
            data.join("custom-art")
        } else {
            std::path::absolute(chosen).unwrap_or_else(|_| PathBuf::from(chosen))
        };
        Config {
            jellyfin_url: settings.text("jellyfinUrl").into(),
            jellyfin_key: settings.text("jellyfinApiKey").into(),
            jellyfin_app_url: settings.text("jellyfinAppUrl").into(),
            direct_streams: settings.flag("jellyfinDirectStreams"),
            browser_fallback: settings.flag("browserFallback"),
            custom_art,
            image_cache: crate::image_cache::folder(settings.text("imageCacheFolder"), database),
        }
    }
}

/// What an answer is made with.
pub struct Ctx<'a> {
    pub request: api::Asked<'a>,
    /// As the client sent them.
    pub path: &'a str,
    pub query: Option<&'a str>,
    /// Security::client_ip, as the log and "Now watching" name them.
    pub ip: &'a str,
    pub agent: Option<&'a str>,
    /// The stamp as this caller's answers carry it (`Stamp::for_viewer`).
    pub stamp: Option<&'a Stamp>,
    /// The stamp's `upstream`.
    pub facts: &'a Facts,
    pub config: &'a Config,
    pub secret: &'a Secret,
    pub tokens: &'a StreamTokens,
    pub events: &'a StreamEvents,
    pub access_log: &'a Arc<AccessLog>,
}

/// What a link to a file is made with, for a signed-in caller.
pub struct LinkCtx<'a> {
    pub request: api::Asked<'a>,
    pub stamp: Option<&'a Stamp>,
    pub facts: &'a Facts,
    pub config: &'a Config,
    pub secret: &'a Secret,
    pub tokens: &'a StreamTokens,
    /// Node plays what is made here (StreamTokens::node_takes_part).
    pub links_work: bool,
    /// channel_list::viewer_label.
    pub viewer: &'a str,
    /// The account's number.
    pub user: i64,
    /// catalog_route::origin.
    pub origin: &'a str,
}

/// A viewer's own Jellyfin login: as it is stored, when it was checked, and opened when it works.
struct Login {
    stored: String,
    since: Instant,
    login: Option<String>,
}

pub struct Library {
    database: PathBuf,
    conn: Mutex<Option<Connection>>,
    disks: Disks,
    files: Arc<Semaphore>,
    pub jellyfin: Jellyfin,
    logins: Mutex<HashMap<i64, Login>>,
    /// ffmpeg's routes; none: they are Node's.
    tools: OnceLock<Arc<Tools>>,
    pub(crate) pictures: Pictures,
}

/// One row's cells; None when there is none.
pub fn cells<const N: usize>(
    conn: &Connection,
    sql: &str,
    id: impl rusqlite::ToSql,
) -> Result<Option<[Sql; N]>, Left> {
    let read = |row: &rusqlite::Row<'_>| {
        let mut cells = [const { Sql::Null }; N];
        for (i, cell) in cells.iter_mut().enumerate() {
            *cell = row.get(i)?;
        }
        Ok(cells)
    };
    conn.prepare_cached(sql)
        .and_then(|mut s| s.query_row([id], read).optional())
        .map_err(|_| "database")
}

pub fn text(cell: Sql) -> Result<Option<String>, Left> {
    match cell {
        Sql::Null => Ok(None),
        Sql::Text(text) => Ok(Some(text)),
        _ => Err("odd_value"),
    }
}

fn number(cell: &Sql) -> Result<Option<i64>, Left> {
    match cell {
        Sql::Null => Ok(None),
        Sql::Integer(n) => Ok(Some(*n)),
        _ => Err("odd_value"),
    }
}

/// The folders set for a library; none for one that is gone, or is Jellyfin's.
pub fn folders_of(conn: &Connection, library: &Sql) -> Result<Vec<String>, Left> {
    let Some(id) = number(library)? else {
        return Ok(Vec::new());
    };
    let sql = "SELECT source, folders FROM libraries WHERE id = ?1";
    let Some([source, folders]) = cells(conn, sql, id)? else {
        return Ok(Vec::new());
    };
    if text(source)?.as_deref() == Some(ROOT) {
        return Ok(Vec::new());
    }
    let folders = text(folders)?.unwrap_or_default();
    Ok(serde_json::from_str(&folders).unwrap_or_default())
}

/// A media_files row, as far as sending it needs, with its library's folders.
struct FileRow {
    id: i64,
    root: String,
    rel: String,
    container: String,
    sidecars: Option<String>,
    is_missing: bool,
    folders: Vec<String>,
}

impl FileRow {
    fn of(conn: &Connection, id: i64) -> Result<Option<FileRow>, Left> {
        let sql = "SELECT root, relPath, container, sidecars, missingSince, libraryId FROM media_files WHERE id = ?1";
        let Some([root, rel, container, sidecars, missing, library]) = cells(conn, sql, id)? else {
            return Ok(None);
        };
        Ok(Some(FileRow {
            id,
            root: text(root)?.ok_or("odd_value")?,
            rel: text(rel)?.ok_or("odd_value")?,
            container: text(container)?.unwrap_or_default(),
            sidecars: text(sidecars)?,
            is_missing: text(missing)?.is_some(),
            folders: folders_of(conn, &library)?,
        }))
    }

    fn is_jellyfins(&self) -> bool {
        self.root == ROOT
    }

    /// Where a file named beside this one's folder may be.
    fn place(&self, rel: &str) -> Option<Place> {
        Place::of(&self.folders, &self.root, &[rel])
    }

    fn name(&self) -> String {
        format!("file {}", self.id)
    }
}

/// Where a file of the tables may be; see the rules at the top.
#[derive(Clone, Debug)]
pub struct Place {
    /// The folder it must stay in.
    folder: PathBuf,
    path: PathBuf,
}

impl Place {
    /// Rules 1 and 2. `root`: the row's folder; `rel`: what follows it.
    pub fn of(folders: &[String], root: &str, rel: &[&str]) -> Option<Place> {
        let root = Path::new(root);
        let mut folders = folders.iter().map(Path::new);
        let folder = folders.find(|f| is_steady(f) && root.starts_with(f))?;
        Self::below(folder, root, rel)
    }

    /// The same for a folder of this server's own.
    pub fn in_folder(folder: &Path, rel: &[&str]) -> Option<Place> {
        Self::below(folder, folder, rel)
    }

    fn below(folder: &Path, root: &Path, rel: &[&str]) -> Option<Place> {
        if !is_steady(root) || rel.is_empty() || !rel.iter().all(|part| is_plain(part)) {
            return None;
        }
        let mut path = root.to_path_buf();
        path.extend(rel);
        Some(Place {
            folder: folder.to_path_buf(),
            path,
        })
    }

    /// Whether a file that could not be opened says nothing of itself: its library's folder is not there or has
    /// nothing in it, as when a disk is not mounted, or the disk answers with an error. On a blocking thread.
    fn is_away(&self) -> bool {
        let first = std::fs::read_dir(&self.folder).map(|mut names| names.next());
        if !matches!(first, Ok(Some(Ok(_)))) {
            return true;
        }
        let looked = std::fs::metadata(&self.path);
        let opened = looked.and_then(|about| match about.is_file() {
            true => File::open(&self.path).map(drop),
            false => Ok(()),
        });
        opened.is_err_and(|e| !is_answer(e.kind()))
    }

    /// Rules 3 and 4, on a blocking thread. `between`: what happens after the path was checked (tests).
    fn open(&self, between: impl FnOnce()) -> Opened {
        let real = |path: &Path| std::fs::canonicalize(path).ok();
        let (Some(folder), Some(path)) = (real(&self.folder), real(&self.path)) else {
            return Opened::Gone;
        };
        if !path.starts_with(&folder) {
            return Opened::Refused;
        }
        // Before it is opened: opening a pipe would wait for its other end.
        if !std::fs::metadata(&path).is_ok_and(|about| about.is_file()) {
            return Opened::Gone;
        }
        between();
        let Ok(file) = File::open(&path) else {
            return Opened::Gone;
        };
        let length = match file.metadata() {
            Ok(about) if about.is_file() => about.len(),
            _ => return Opened::Gone,
        };
        if is_inside(&file, &path, &folder) {
            Opened::File(file, length, path)
        } else {
            Opened::Refused
        }
    }
}

/// Whether an error is about the file, and not about its disk.
fn is_answer(error: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind::{InvalidFilename, NotADirectory, NotFound, PermissionDenied};
    matches!(
        error,
        NotFound | NotADirectory | PermissionDenied | InvalidFilename
    )
}

enum Opened {
    /// Its length, and where it is with every link followed.
    File(File, u64, PathBuf),
    Gone,
    /// It leads out of its folder.
    Refused,
}

/// Whether the open file is in the folder: asked of the system by the file itself where that is
/// possible, else by its path once more.
#[cfg(target_os = "linux")]
fn is_inside(file: &File, path: &Path, folder: &Path) -> bool {
    use std::os::fd::AsRawFd;
    match std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) {
        Ok(place) => place.starts_with(folder),
        Err(_) => std::fs::canonicalize(path).is_ok_and(|now| now == path),
    }
}

#[cfg(not(target_os = "linux"))]
fn is_inside(_: &File, path: &Path, _: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|now| now == path)
}

/// From the root of its disk on, without a step back.
fn is_steady(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

/// Names below a folder, and nothing else.
fn is_plain(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\0')
        && Path::new(rel).components().all(|part| match part {
            // `name:stream`, or a drive.
            Component::Normal(name) => !cfg!(windows) || !name.to_string_lossy().contains(':'),
            Component::CurDir => true,
            _ => false,
        })
}

/// Places for threads, and since when each is at work.
struct Turns {
    free: Arc<Semaphore>,
    began: Mutex<Vec<Option<Instant>>>,
}

impl Turns {
    fn new(places: usize) -> Arc<Turns> {
        Arc::new(Turns {
            free: Arc::new(Semaphore::new(places)),
            began: Mutex::new(vec![None; places]),
        })
    }

    fn began(&self) -> MutexGuard<'_, Vec<Option<Instant>>> {
        self.began.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many threads have waited for a disk longer than it may take.
    fn hung(&self, wait: Duration) -> usize {
        let began = self.began();
        let late = |at: &&Option<Instant>| at.is_some_and(|at| at.elapsed() >= wait);
        began.iter().filter(late).count()
    }

    fn is_full_of_hung(&self, wait: Duration) -> bool {
        self.hung(wait) == self.began().len()
    }

    fn is_idle(&self) -> bool {
        self.free.available_permits() == self.began().len()
    }
}

/// A thread's place in one of them, given back when its work ends.
struct Working {
    turns: Arc<Turns>,
    at: Option<usize>,
    _place: OwnedSemaphorePermit,
}

impl Working {
    fn new(turns: Arc<Turns>, place: OwnedSemaphorePermit) -> Working {
        let mut began = turns.began();
        let at = began.iter().position(Option::is_none);
        if let Some(at) = at {
            began[at] = Some(Instant::now());
        }
        drop(began);
        Working {
            turns,
            at,
            _place: place,
        }
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        if let Some(at) = self.at {
            self.turns.began()[at] = None;
        }
    }
}

/// The disks files are read from, one for each folder, and what they may take together.
struct Disks {
    all: Arc<Turns>,
    disks: Mutex<HashMap<PathBuf, Arc<Disk>>>,
    wait: Duration,
}

impl Disks {
    fn new(wait: Duration) -> Disks {
        Disks {
            all: Turns::new(LIBRARY_THREADS),
            disks: Mutex::default(),
            wait,
        }
    }

    fn of(&self, folder: &Path) -> Arc<Disk> {
        let mut disks = self.disks.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(disk) = disks.get(folder) {
            return disk.clone();
        }
        if disks.len() >= DISKS_MAX {
            // One at work, or hanging, keeps its places.
            disks.retain(|_, disk| Arc::strong_count(disk) > 1 || !disk.own.is_idle());
        }
        let disk = Arc::new(Disk {
            own: Turns::new(DISK_TURNS),
            all: self.all.clone(),
            wait: self.wait,
        });
        disks.insert(folder.to_path_buf(), disk.clone());
        disk
    }
}

struct Disk {
    own: Arc<Turns>,
    all: Arc<Turns>,
    wait: Duration,
}

/// A place in the folder's own turns and one in all of them.
type Places = (OwnedSemaphorePermit, OwnedSemaphorePermit);

impl Disk {
    /// Whether work there has not come back in time, and is still out.
    fn is_silent(&self) -> bool {
        self.own.hung(self.wait) > 0
    }

    async fn places(&self) -> Option<Places> {
        let own = self.own.free.clone().acquire_owned().await.ok()?;
        let all = self.all.free.clone().acquire_owned().await.ok()?;
        Some((own, all))
    }

    /// Runs `work` on a blocking thread. None: the disk does not answer. A disk that starts gets its
    /// time: a place is waited for as long as the work itself may take. Only where work is known to hang,
    /// or hangs on every thread there is, nobody waits.
    async fn run<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let is_hopeless = self.is_silent() || self.all.is_full_of_hung(self.wait);
        let patience = if is_hopeless {
            Duration::ZERO
        } else {
            self.wait
        };
        self.run_within(patience, work).await
    }

    /// The thread goes on alone when it is not waited for any more, and keeps its places.
    async fn run_within<T: Send + 'static>(
        &self,
        patience: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let places = timeout(patience, self.places()).await.ok()??;
        let done = timeout(self.wait, self.begin(places, work)).await;
        if done.is_err() {
            crate::log(json!({ "event": "library_disk_silent" }));
        }
        done.ok()?.ok()
    }

    /// Only with places in hand, so that nothing ever waits in the pool all share.
    fn begin<T: Send + 'static>(
        &self,
        (own, all): Places,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        let (own_turns, all_turns) = (self.own.clone(), self.all.clone());
        tokio::task::spawn_blocking(move || {
            let _own = Working::new(own_turns, own);
            let _all = Working::new(all_turns, all);
            work()
        })
    }
}

/// An open file of the library. It is closed on a thread of its disk too: closing may wait as well.
struct Handle {
    file: Option<File>,
    disk: Arc<Disk>,
    /// Its place among the files open at once.
    place: Option<OwnedSemaphorePermit>,
}

impl Handle {
    fn get(&mut self) -> std::io::Result<&mut File> {
        let closed = || std::io::Error::from(std::io::ErrorKind::NotFound);
        self.file.as_mut().ok_or_else(closed)
    }

    /// For work that is on such a thread already.
    fn close(mut self) {
        self.file = None;
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let (Some(file), Ok(runtime)) = (self.file.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        let (disk, place) = (self.disk.clone(), self.place.take());
        runtime.spawn(async move {
            // However long it takes: nobody waits for this.
            if let Some(places) = disk.places().await {
                disk.begin(places, move || {
                    drop(file);
                    drop(place);
                });
            }
        });
    }
}

/// A file that may be sent.
pub struct OpenFile {
    handle: Handle,
    pub length: u64,
    /// Where it is, with every link followed: what a program is given to read.
    pub path: PathBuf,
}

/// What became of a file that was looked for.
enum Looked {
    File(OpenFile),
    /// Not there, or its disk does not answer.
    Gone,
    Refused,
}

/// A file read whole.
pub enum Whole {
    Bytes(Vec<u8>),
    /// Not there, empty, longer than it may be, or not to be read.
    Gone,
    /// Its disk does not answer, or with an error, or is not mounted.
    Silent,
}

/// `what`: its id.
pub fn log_refused(what: &str) {
    crate::log(json!({ "event": "library_path_refused", "of": what }));
}

impl Library {
    pub fn new(database: PathBuf, resolver: Arc<Resolver>) -> Arc<Library> {
        Self::with(database, Jellyfin::new(resolver))
    }

    fn with(database: PathBuf, jellyfin: Jellyfin) -> Arc<Library> {
        Arc::new(Library {
            database,
            conn: Mutex::default(),
            disks: Disks::new(DISK_WAIT),
            files: Arc::new(Semaphore::new(FILES_MAX)),
            jellyfin,
            logins: Mutex::default(),
            tools: OnceLock::new(),
            pictures: Pictures::new(Programs::default().convert),
        })
    }

    /// From now on ffmpeg's routes are answered here. False: that was done already.
    pub fn use_tools(&self, tools: Tools) -> bool {
        self.tools.set(Arc::new(tools)).is_ok()
    }

    pub fn tools(&self) -> Option<&Arc<Tools>> {
        self.tools.get()
    }

    /// Reads the database on a blocking thread, which waits for no disk of the library.
    pub async fn read<T: Send + 'static>(
        self: &Arc<Self>,
        read: impl FnOnce(&Connection) -> Result<T, Left> + Send + 'static,
    ) -> Result<T, Left> {
        let me = self.clone();
        let read = tokio::task::spawn_blocking(move || {
            let mut held = me.conn.lock().unwrap_or_else(PoisonError::into_inner);
            if held.is_none() {
                let conn = crate::db::open(&me.database).map_err(|_| "database")?;
                // A few rows a request.
                conn.execute_batch("PRAGMA cache_size=-2048")
                    .map_err(|_| "database")?;
                *held = Some(conn);
            }
            let got = read(held.as_ref().ok_or("database")?);
            if matches!(got, Err("database")) {
                *held = None; // opened again the next time
            }
            got
        });
        read.await.map_err(|_| "failed")?
    }

    /// Opens a file by the rules. None: it is gone, may not be sent, or its disk does not answer.
    /// `what`: its id, for the log.
    pub async fn open(&self, place: Option<Place>, what: &str) -> Option<OpenFile> {
        match self.look(place, what).await {
            Looked::File(file) => Some(file),
            Looked::Gone | Looked::Refused => None,
        }
    }

    async fn look(&self, place: Option<Place>, what: &str) -> Looked {
        let Some(place) = place else {
            log_refused(what);
            return Looked::Refused;
        };
        let disk = self.disks.of(&place.folder);
        let own = disk.clone();
        let looked = disk.run(move || match place.open(|| {}) {
            Opened::File(file, length, path) => {
                let handle = Handle {
                    file: Some(file),
                    disk: own,
                    place: None,
                };
                Looked::File(OpenFile {
                    handle,
                    length,
                    path,
                })
            }
            Opened::Gone => Looked::Gone,
            Opened::Refused => Looked::Refused,
        });
        let looked = looked.await.unwrap_or(Looked::Gone);
        if matches!(looked, Looked::Refused) {
            log_refused(what);
        }
        looked
    }

    /// Reads a file of `most` bytes or fewer, by the same rules.
    pub async fn read_whole(&self, place: Option<Place>, what: &str, most: u64) -> Whole {
        let Some(place) = place else {
            log_refused(what);
            return Whole::Gone;
        };
        let disk = self.disks.of(&place.folder);
        let read = disk.run(move || {
            let whole = match place.open(|| {}) {
                Opened::File(file, length, _) if (1..=most).contains(&length) => {
                    let mut bytes = Vec::new();
                    match file.take(most).read_to_end(&mut bytes) {
                        Ok(_) => Whole::Bytes(bytes),
                        Err(_) => Whole::Silent,
                    }
                }
                Opened::Refused => return None,
                _ if place.is_away() => Whole::Silent,
                _ => Whole::Gone,
            };
            Some(whole)
        });
        match read.await {
            Some(Some(whole)) => whole,
            Some(None) => {
                log_refused(what);
                Whole::Gone
            }
            None => Whole::Silent,
        }
    }

    /// Whether a row may name its file, for a link to it. It is asked again when it is opened;
    /// the look goes on when the link has gone out, so a sleeping disk is starting by then.
    async fn is_refused(self: &Arc<Self>, place: Option<Place>, what: String) -> bool {
        let me = self.clone();
        let look =
            tokio::spawn(async move { matches!(me.look(place, &what).await, Looked::Refused) });
        matches!(timeout(LINK_WAIT, look).await, Ok(Ok(true)))
    }

    /// `length` bytes of the file from `from` on, read as they are sent; `broken`: told when they could
    /// not be read to the end.
    pub fn send(
        &self,
        mut file: OpenFile,
        from: u64,
        length: u64,
        broken: impl FnOnce(std::io::ErrorKind) + Send + 'static,
    ) -> Result<Body, Left> {
        let place = self.files.clone().try_acquire_owned().map_err(|_| "busy")?;
        file.handle.place = Some(place);
        let body = Pieces {
            handle: Some(file.handle),
            next: None,
            at: from,
            left: length,
            broken: Some(Box::new(broken)),
        };
        Ok(body.boxed_unsync())
    }

    /// The answer to a request `is_asked` knows, or why it is left to Node.
    pub async fn answer(self: &Arc<Self>, ctx: &Ctx<'_>) -> Result<Answered, Left> {
        let started = Instant::now();
        let route = Route::of(ctx.path).ok_or("shape")?;
        let headers = ctx.request.headers;
        let has_body = headers.contains_key(header::TRANSFER_ENCODING)
            || headers
                .get(header::CONTENT_LENGTH)
                .is_some_and(|v| v.as_bytes() != b"0");
        if has_body || ctx.query.is_some_and(|q| q.contains("__proto__")) {
            return Err("shape");
        }
        if !hapi_bytes::is_readable(headers) {
            return Err("headers");
        }
        let mut answered = if route == Route::Picture {
            Answered {
                response: self.picture(ctx).await?,
                event: None,
            }
        } else {
            self.play(ctx, route).await?
        };
        answered.response = logged(ctx, started, answered.response);
        Ok(answered)
    }

    /// Everything a stream token opens.
    async fn play(self: &Arc<Self>, ctx: &Ctx<'_>, route: Route) -> Result<Answered, Left> {
        let line = RequestLine {
            method: ctx.request.method,
            path: ctx.path,
            query: ctx.query,
        };
        let token = line.token().ok_or("token")?;
        let refused = |found: &Found| refusal(found, ctx.path, ctx.ip, ctx.agent);
        let entry = match ctx.tokens.resolve(&token, ctx.ip, now_ms()) {
            Found::Entry(entry) => entry,
            Found::Unknown => return Err("token"),
            _ if route == Route::Fallback && self.tools.get().is_none() => return Err("ffmpeg"),
            found => {
                let event = refused(&found);
                let response = no_link(ctx, route).await?;
                return Ok(Answered { response, event });
            }
        };
        let file = match file_number(&entry.resource)? {
            Some(id) => self.read(move |conn| FileRow::of(conn, id)).await?,
            None => None,
        };
        let Some(file) = file.filter(|f| !f.is_missing) else {
            if route == Route::Fallback && self.tools.get().is_none() {
                return Err("ffmpeg");
            }
            // A link that was made here is no guess, also when its file is gone.
            return Ok(Answered {
                response: no_link(ctx, route).await?,
                event: None,
            });
        };
        let ids = Ids::of(&file.rel).filter(|_| file.is_jellyfins());
        let response = match (route, ids) {
            (Route::Stream, _) => self.stream(ctx, &entry, &file).await?,
            (Route::Subtitle, _) => self.subtitle(ctx, &file).await?,
            (Route::Playlist, Some(ids)) => {
                let token = token.hex();
                let path = ids.playlist(&session_of(&token));
                let link = Link {
                    ids: &ids,
                    token: &token,
                    secret: ctx.secret,
                };
                let sent = self.jellyfin.playlist(ctx, &path, "", &link);
                let (response, is_there) = sent.await?;
                if is_there {
                    touch(ctx, &entry, &file);
                }
                response
            }
            (Route::Part, Some(ids)) => self.part(ctx, &entry, &file, &ids, &token.hex()).await?,
            (Route::Fallback, _) => self.fallback(ctx, &entry, &file).await?,
            _ => no_link(ctx, route).await?,
        };
        Ok(Answered {
            response,
            event: None,
        })
    }

    async fn stream(
        &self,
        ctx: &Ctx<'_>,
        entry: &Entry,
        file: &FileRow,
    ) -> Result<Response<Body>, Left> {
        if file.is_jellyfins() {
            let Some(ids) = Ids::of(&file.rel) else {
                return no_link(ctx, Route::Stream).await;
            };
            touch(ctx, entry, file);
            let path = ids.stream();
            let pass = Pass {
                path: &path,
                range: true,
                cache: PRIVATE,
                kind: video_kind(&format!(".{}", file.container)),
            };
            return self.jellyfin.pass_on(ctx, pass).await;
        }
        let Some(open) = self.open(file.place(&file.rel), &file.name()).await else {
            return Ok(error(ctx, StatusCode::NOT_FOUND, NOT_REACHABLE));
        };
        let size = open.length;
        let range = ctx.request.headers.get(header::RANGE);
        let range = range.and_then(|r| r.to_str().ok()).unwrap_or("");
        let span = span_of(range, size);
        if size == 0 && span == Span::Whole {
            return Err("empty_file"); // nothing to send: rare enough for Node
        }
        touch(ctx, entry, file);
        let value = |text: String| HeaderValue::from_str(&text).map_err(|_| "headers");
        let (from, count) = match span {
            Span::None => return no_range(ctx, value(format!("bytes */{size}"))?).await,
            Span::Whole => (0, size),
            Span::Part(from, to) => (from, to - from + 1),
        };
        let mut headers = HeaderMap::new();
        // Not the `*` the handlers set: hapi puts the app's origin over it, or nothing when it sent none.
        for (name, value) in [
            (header::CONTENT_TYPE, video_kind(&extension(&file.rel))),
            (header::ACCEPT_RANGES, "bytes"),
            (header::CACHE_CONTROL, PRIVATE),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        headers.insert(header::CONTENT_LENGTH, count.into());
        let mut status = StatusCode::OK;
        if span != Span::Whole {
            status = StatusCode::PARTIAL_CONTENT;
            let place = format!("bytes {from}-{}/{size}", from + count - 1);
            headers.insert(header::CONTENT_RANGE, value(place)?);
        }
        let payload = if *ctx.request.method == Method::HEAD {
            Payload::Bytes(Bytes::new())
        } else {
            let (log, id) = (ctx.access_log.clone(), file.id);
            let body = self.send(open, from, count, move |why| {
                log.line(format!("[local] read error on file {id}: {why}"));
            });
            Payload::Stream(body?)
        };
        let made = Made {
            status,
            fixed: span != Span::Whole,
            headers,
            payload,
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }

    async fn subtitle(&self, ctx: &Ctx<'_>, file: &FileRow) -> Result<Response<Body>, Left> {
        let [index] = values(ctx.query, ["s"])?;
        let index = match index {
            Some(index) => js_number(&index)?,
            None => f64::NAN,
        };
        let sidecars = match &file.sidecars {
            None => Value::Null,
            Some(json) => serde_json::from_str(json).map_err(|_| "odd_value")?,
        };
        let sidecars = match sidecars {
            Value::Null => Vec::new(),
            Value::Array(list) => list,
            _ => return Err("odd_value"),
        };
        let none = || text_answer(ctx, StatusCode::NOT_FOUND, "No such subtitle");
        let is_whole = index >= 0.0 && index.fract() == 0.0;
        let side = is_whole.then_some(index as usize);
        let side = side.and_then(|i| sidecars.get(i)).filter(|s| !s.is_null());
        let Some(side) = side else {
            return none().await;
        };
        let rel = side["relPath"].as_str().ok_or("odd_value")?;
        if file.is_jellyfins() {
            let number = js_number(rel.strip_prefix("jf:").unwrap_or(rel))?;
            let is_stream = (0.0..=999.0).contains(&number) && number.fract() == 0.0;
            let Some(ids) = Ids::of(&file.rel).filter(|_| is_stream) else {
                return none().await;
            };
            let path = ids.subtitle(number as u32);
            let pass = Pass {
                path: &path,
                range: false,
                cache: PRIVATE,
                kind: "text/vtt",
            };
            return self.jellyfin.pass_on(ctx, pass).await;
        }
        let not_readable = || text_answer(ctx, StatusCode::NOT_FOUND, "Subtitle not readable");
        let Some(open) = self.open(file.place(rel), &file.name()).await else {
            return not_readable().await;
        };
        // The same limit for every format, before any program is started.
        if open.length > SUBTITLE_MAX {
            return Err("large");
        }
        if matches!(side["format"].as_str(), Some("ass" | "ssa")) {
            return match self.tools.get().cloned() {
                Some(tools) => tools.subtitle(ctx, open).await,
                None => Err("ffmpeg"),
            };
        }
        let mut handle = open.handle;
        let disk = handle.disk.clone();
        let read = disk.run(move || {
            let mut bytes = Vec::new();
            handle.get()?.take(SUBTITLE_MAX).read_to_end(&mut bytes)?;
            handle.close();
            std::io::Result::Ok(to_vtt(&String::from_utf8_lossy(&bytes)))
        });
        let Some(Ok(vtt)) = read.await else {
            return not_readable().await;
        };
        let Some(vtt) = vtt else {
            let status = StatusCode::UNSUPPORTED_MEDIA_TYPE;
            return text_answer(ctx, status, "Unsupported subtitle file").await;
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/vtt"));
        let made = Made {
            status: StatusCode::OK,
            fixed: false,
            headers,
            payload: Payload::Bytes(vtt.into()),
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }

    /// Something one of Jellyfin's playlists named.
    async fn part(
        &self,
        ctx: &Ctx<'_>,
        entry: &Entry,
        file: &FileRow,
        ids: &Ids<'_>,
        token: &str,
    ) -> Result<Response<Body>, Left> {
        let [part, signature] = values(ctx.query, ["p", "s"])?;
        let part = part.unwrap_or_default();
        let signature = signature.unwrap_or_default();
        if !may_ask(&part, &signature, token, ids, ctx.secret) {
            return text_answer(ctx, StatusCode::NOT_FOUND, "Not found").await;
        }
        let path = ids.part(&part);
        if part.ends_with(".m3u8") || part.contains(".m3u8?") {
            let link = Link {
                ids,
                token,
                secret: ctx.secret,
            };
            let (response, _) = self.jellyfin.playlist(ctx, &path, &part, &link).await?;
            return Ok(response);
        }
        touch(ctx, entry, file);
        let pass = Pass {
            path: &path,
            range: false,
            cache: PRIVATE,
            kind: "video/mp2t",
        };
        self.jellyfin.pass_on(ctx, pass).await
    }

    /// The browser fallback: ffmpeg cuts the file (local_hls.rs), once it has passed the rules here. Without
    /// tools Node does it.
    async fn fallback(
        self: &Arc<Self>,
        ctx: &Ctx<'_>,
        entry: &Entry,
        file: &FileRow,
    ) -> Result<Response<Body>, Left> {
        let Some(tools) = self.tools.get().cloned() else {
            if file.is_jellyfins() {
                return Err("ffmpeg");
            }
            let open = self.open(file.place(&file.rel), &file.name()).await;
            if open.is_some() {
                return Err("ffmpeg");
            }
            let status = StatusCode::UNSUPPORTED_MEDIA_TYPE;
            return text_answer(ctx, status, "This file cannot be prepared for the browser").await;
        };
        // Jellyfin cuts its own.
        if file.is_jellyfins() {
            return local_hls::cannot_prepare(ctx).await;
        }
        let target = local_hls::File {
            id: file.id,
            place: file.place(&file.rel),
            name: file.name(),
        };
        tools
            .answer(self, ctx, target, || touch(ctx, entry, file))
            .await
    }

    /// catalog.ts localPlayLink: the answer of /api/v2/movie-link for a file of the library.
    pub async fn play_link(
        self: &Arc<Self>,
        asked: &LocalPlay<'_>,
        ctx: &LinkCtx<'_>,
    ) -> Result<Response<Body>, Left> {
        if !ctx.links_work {
            return Err("links_in_node");
        }
        let headers = ctx.request.headers;
        // hapi cuts ranges itself.
        if headers.contains_key(header::RANGE) || headers.contains_key(header::IF_RANGE) {
            return Err("range");
        }
        let id = asked.id.strip_prefix("LF").unwrap_or("");
        let id = id.parse::<i64>().ok().filter(|id| *id <= MAX_SAFE);
        let id = id.ok_or("odd_id")?;
        let answer =
            |status, json: Value| api::answer(&ctx.request, ctx.stamp, status, json.to_string());
        let gone = || {
            let json = json!({ "error": "This file is no longer in the library" });
            answer(StatusCode::NOT_FOUND, json)
        };
        let Some(file) = self.read(move |conn| Playable::of(conn, id)).await? else {
            return Ok(gone());
        };
        let is_web = asked.client == Some("web");
        let is_jellyfins = file.root == ROOT;
        if !is_jellyfins {
            let place = Place::of(&file.folders, &file.root, &[&file.rel]);
            if self.is_refused(place, format!("file {id}")).await {
                return Ok(gone());
            }
        }
        // A page opened by https cannot play from an http address: no login is looked at for that.
        let is_https = is_web && ctx.origin.starts_with("https:");
        let is_blocked =
            || is_https && app_base(ctx.config).is_some_and(|base| base.starts_with("http:"));
        let ids = Ids::of(&file.rel)
            .filter(|_| is_jellyfins && ctx.config.direct_streams && !is_blocked());
        // Before a link is made: this may leave the request to Node.
        let login = match &ids {
            Some(_) => self.login_of(ctx).await?,
            None => None,
        };
        let (kind, item_type, item_id) = if file.is_episode {
            (Kind::Series, ItemType::Episode, format!("LF{id}"))
        } else {
            (Kind::Movie, ItemType::Movie, format!("L{}", file.item))
        };
        let about = Arc::new(Meta {
            kind: Some(kind),
            label: asked.title.map(Into::into),
            category: Some(LIBRARY.into()),
            item_type: Some(item_type),
            item_id: Some(item_id.into()),
            hideable: Some(false),
            ..Meta::default()
        });
        let (resource, own) = (format!("local:{id}"), Own::default());
        let token = ctx
            .tokens
            .mint(&resource, ctx.viewer, None, &about, own, now_ms())
            .hex();
        let falls_back = is_web && ctx.config.browser_fallback;
        let is_converted = falls_back && is_jellyfins && file.needs_converting();
        let direct = ids
            .zip(login)
            .and_then(|(ids, login)| direct_link(ctx.config, &ids, &login, &token, is_converted));
        let link = if let Some(direct) = direct {
            direct
        } else if is_converted {
            format!("{PLAYLIST}?t={token}&m3u8=1")
        } else if falls_back && !is_jellyfins && file.needs_fallback() {
            format!("{FALLBACK}?t={token}&m3u8=1")
        } else {
            format!("{STREAM}?t={token}")
        };
        Ok(answer(StatusCode::OK, json!({ "js": { "cmd": link } })))
    }

    /// viewerJellyfinToken: the viewer's own Jellyfin login, when they have one and it works.
    async fn login_of(self: &Arc<Self>, ctx: &LinkCtx<'_>) -> Result<Option<String>, Left> {
        let user = ctx.user;
        let stored = self.read(move |conn| {
            let sql = "SELECT jellyfinTokenEnc FROM users WHERE id = ?1";
            match cells(conn, sql, user)? {
                Some([stored]) => text(stored),
                None => Ok(None),
            }
        });
        let Some(stored) = stored.await?.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if let Some(known) = self.known_login(user, &stored) {
            return Ok(known);
        }
        let opened = crate::crypto::decrypt(&ctx.secret.encryption_key(), &stored);
        let login = match opened.filter(|login| !login.is_empty()) {
            Some(login) => {
                let works = self.jellyfin.login_works(ctx.config, ctx.facts, &login);
                match works.await? {
                    Some(works) => works.then_some(login),
                    // Jellyfin is not there: that says nothing about the login, so it is asked again.
                    None => return Ok(None),
                }
            }
            None => None,
        };
        let known = Login {
            stored,
            since: Instant::now(),
            login: login.clone(),
        };
        let mut logins = self.logins.lock().unwrap_or_else(PoisonError::into_inner);
        if logins.len() >= LOGINS_MAX {
            logins.clear();
        }
        logins.insert(user, known);
        Ok(login)
    }

    /// What was found out about this login a short while ago.
    fn known_login(&self, user: i64, stored: &str) -> Option<Option<String>> {
        let logins = self.logins.lock().unwrap_or_else(PoisonError::into_inner);
        let known = logins.get(&user)?;
        let holds = known.stored == stored && known.since.elapsed() < LOGIN_FOR;
        holds.then(|| known.login.clone())
    }
}

/// A media_files row, as far as its link needs.
struct Playable {
    item: i64,
    root: String,
    rel: String,
    folders: Vec<String>,
    is_episode: bool,
    container: Option<String>,
    video: Option<String>,
    /// The codec of the track played first.
    sound: Option<String>,
    is_probed: bool,
}

impl Playable {
    fn of(conn: &Connection, id: i64) -> Result<Option<Playable>, Left> {
        let sql = "SELECT itemId, root, relPath, episode, missingSince, container, videoCodec, audioTracks, probedAt, probeError, libraryId FROM media_files WHERE id = ?1";
        let Some(cells) = cells(conn, sql, id)? else {
            return Ok(None);
        };
        let [
            item,
            root,
            rel,
            episode,
            missing,
            container,
            video,
            sounds,
            probed,
            error,
            library,
        ] = cells;
        if text(missing)?.is_some() {
            return Ok(None);
        }
        Ok(Some(Playable {
            item: number(&item)?.ok_or("odd_value")?,
            root: text(root)?.ok_or("odd_value")?,
            rel: text(rel)?.ok_or("odd_value")?,
            folders: folders_of(conn, &library)?,
            is_episode: episode != Sql::Null,
            container: text(container)?,
            video: text(video)?,
            sound: first_sound(text(sounds)?.as_deref()).ok_or("odd_value")?,
            is_probed: text(probed)?.is_some() && text(error)?.is_none_or(|e| e.is_empty()),
        }))
    }

    fn needs_converting(&self) -> bool {
        let (video, sound) = (self.video.as_deref(), self.sound.as_deref());
        needs_converting(video, sound, self.container.as_deref())
    }

    /// remux.ts needsBrowserFallback: only H.264 is copied as it is.
    fn needs_fallback(&self) -> bool {
        const NOT_OPENED: [&str; 6] = ["avi", "mpegts", "mpeg", "flv", "asf", "wmv"];
        let container = self.container.as_deref().unwrap_or("").to_lowercase();
        let opens = !NOT_OPENED.contains(&&*container) && extension(&self.rel) != ".avi";
        let is_heard = self.sound.as_deref().is_none_or(plays_sound);
        self.is_probed && self.video.as_deref() == Some("h264") && !(is_heard && opens)
    }
}

/// The number in `local:<number>`; None for a token of something else.
fn file_number(resource: &str) -> Result<Option<i64>, Left> {
    let digits = resource.strip_prefix("local:").unwrap_or("");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let id = digits.parse::<i64>().ok().filter(|id| *id <= MAX_SAFE);
    id.map(Some).ok_or("odd_id")
}

/// "Now watching", as these routes tell it: always as a film.
fn touch(ctx: &Ctx<'_>, entry: &Entry, file: &FileRow) {
    let watched = Entry {
        resource: entry.resource.clone(),
        user: entry.user.clone(),
        referer: None,
        meta: Arc::new(Meta {
            kind: Some(Kind::Movie),
            label: entry.meta.label.clone(),
            category: entry.meta.category.clone(),
            ..Meta::default()
        }),
        own: Own::default(),
        created_at: entry.created_at,
        stable: false,
    };
    let resource = format!("local:{}", file.id);
    ctx.events.touch("vod", ctx.ip, &resource, &watched);
}

/// `{"error": ...}`.
pub fn error(ctx: &Ctx<'_>, status: StatusCode, message: &str) -> Response<Body> {
    let json = json!({ "error": message }).to_string();
    api::answer(&ctx.request, ctx.stamp, status, json)
}

/// A short text: hapi's type for one is HTML.
pub async fn text_answer(
    ctx: &Ctx<'_>,
    status: StatusCode,
    text: &'static str,
) -> Result<Response<Body>, Left> {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    let made = Made {
        status,
        fixed: true,
        headers,
        payload: Payload::Bytes(Bytes::from_static(text.as_bytes())),
    };
    hapi_bytes::send(&ctx.request, ctx.stamp, made).await
}

async fn no_link(ctx: &Ctx<'_>, route: Route) -> Result<Response<Body>, Left> {
    if route == Route::Stream {
        return Ok(error(ctx, StatusCode::FORBIDDEN, NO_LINK));
    }
    text_answer(ctx, StatusCode::FORBIDDEN, NO_LINK).await
}

/// The answer with its access line, written when it has been sent (as stream_relay.rs `logged`).
fn logged(ctx: &Ctx<'_>, started: Instant, response: Response<Body>) -> Response<Body> {
    let status = response.status().as_u16();
    let start = format!(
        "{}: {} {}{} -->",
        ctx.ip,
        ctx.request.method,
        ctx.path,
        logged_query(ctx.query)
    );
    let log = ctx.access_log.clone();
    let is_head = *ctx.request.method == Method::HEAD;
    hapi_bytes::told(response, is_head, move |end| {
        log.line(match end {
            End::Whole => format!("{start} {status} ({} ms)", started.elapsed().as_millis()),
            End::Broken => format!("{start} 500 [aborted]"),
            End::Left => format!("{start} 499"),
        });
    })
}

/// What of a file is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Span {
    Whole,
    /// First and last byte.
    Part(u64, u64),
    /// 416.
    None,
}

/// stream.ts parseRange. A number too large for u64 is as good as the largest: no file is that long.
fn span_of(range: &str, size: u64) -> Span {
    if range.is_empty() {
        return Span::Whole;
    }
    let span = js_trim(range).strip_prefix("bytes=");
    let Some((from, to)) = span.and_then(|s| s.split_once('-')) else {
        return Span::None;
    };
    let is_number = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    if !is_number(from) || !is_number(to) {
        return Span::None;
    }
    let number = |text: &str| text.parse::<u64>().unwrap_or(u64::MAX);
    let last = size.saturating_sub(1);
    let (from, to) = match (from.is_empty(), to.is_empty()) {
        (true, true) => return Span::None,
        (true, false) if number(to) == 0 => return Span::None,
        (true, false) => (size.saturating_sub(number(to)), last),
        (false, true) => (number(from), last),
        (false, false) => (number(from), number(to).min(last)),
    };
    if from > to || from >= size {
        return Span::None;
    }
    Span::Part(from, to)
}

/// `Number(text)`, NaN for what is none. Err: a form this does not read.
pub fn js_number(text: &str) -> Result<f64, Left> {
    let text = js_trim(text);
    if text.is_empty() {
        return Ok(0.0);
    }
    let is_decimal = |b: u8| b.is_ascii_digit() || b".eE+-".contains(&b);
    if text.bytes().all(is_decimal) {
        return Ok(text.parse().unwrap_or(f64::NAN));
    }
    let start = text.get(..2).unwrap_or("").to_ascii_lowercase();
    if matches!(&*start, "0x" | "0o" | "0b") {
        return Err("shape");
    }
    Ok(f64::NAN)
}

/// path.extname in lower case, with its dot; "" for none.
pub fn extension(path: &str) -> String {
    let is_separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    let name = path.rsplit(is_separator).next().unwrap_or("");
    match name.rfind('.') {
        Some(at) if at > 0 => name[at..].to_lowercase(),
        _ => String::new(),
    }
}

/// stream.ts MIME.
fn video_kind(extension: &str) -> &'static str {
    match extension {
        ".mkv" => "video/x-matroska",
        ".mp4" | ".m4v" => "video/mp4",
        ".webm" => "video/webm",
        ".mov" => "video/quicktime",
        ".avi" => "video/x-msvideo",
        ".ts" | ".m2ts" => "video/mp2t",
        ".mpg" | ".mpeg" => "video/mpeg",
        ".wmv" => "video/x-ms-wmv",
        ".flv" => "video/x-flv",
        ".3gp" => "video/3gpp",
        _ => "application/octet-stream",
    }
}

/// subtitleText.ts toVtt: SRT or WebVTT as WebVTT; None for anything else, or with a script in it.
pub fn to_vtt(text: &str) -> Option<String> {
    // JavaScript's `\s`.
    const SPACE: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";
    static CUE: LazyLock<Regex> = LazyLock::new(|| {
        let time = r"(?:[0-9]{1,2}:)?[0-9]{1,2}:[0-9]{2}[.,][0-9]{1,3}";
        // What JavaScript's `^` stands after with the flag `m`.
        let start = r"(?:^|[\n\x{2028}\x{2029}])";
        let cue = format!("{start}{SPACE}*{time}{SPACE}+-->{SPACE}+{time}");
        Regex::new(&cue).expect("cue pattern")
    });
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        let script = format!(r"<{SPACE}*(?i-u:script|iframe|object|embed)(?-u:\b)");
        Regex::new(&script).expect("script pattern")
    });
    static COMMA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"([0-9]{2}:[0-9]{2}:[0-9]{2}),([0-9]{3})").expect("time pattern")
    });
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if !CUE.is_match(&text) || SCRIPT.is_match(&text) {
        return None;
    }
    if text.starts_with("WEBVTT") {
        return Some(text);
    }
    Some(format!("WEBVTT\n\n{}", COMMA.replace_all(&text, "$1.$2")))
}

/// The file for the next piece (None: this was the last one), and the bytes.
type Piece = std::io::Result<(Option<Handle>, Bytes)>;

/// A part of a file, read as it is sent, one piece in memory at a time.
struct Pieces {
    /// None while a piece is read, and at the end.
    handle: Option<Handle>,
    next: Option<Pin<Box<dyn Future<Output = Piece> + Send>>>,
    at: u64,
    left: u64,
    broken: Option<Box<dyn FnOnce(std::io::ErrorKind) + Send>>,
}

/// Waits for its place even where work is overdue: the answer has begun.
async fn read_piece(mut handle: Handle, at: u64, length: u64, is_last: bool) -> Piece {
    let disk = handle.disk.clone();
    let read = disk.run_within(disk.wait, move || {
        let file = handle.get()?;
        file.seek(SeekFrom::Start(at))?;
        let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
        file.take(length).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != length {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if is_last {
            handle.close();
            return Ok((None, Bytes::from(bytes)));
        }
        Piece::Ok((Some(handle), Bytes::from(bytes)))
    });
    let late = || Err(std::io::ErrorKind::TimedOut.into());
    read.await.unwrap_or_else(late)
}

impl hyper::body::Body for Pieces {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let me = self.get_mut();
        if me.next.is_none() {
            let Some(handle) = me.handle.take().filter(|_| me.left > 0) else {
                return Poll::Ready(None);
            };
            let length = me.left.min(PIECE);
            let piece = read_piece(handle, me.at, length, length == me.left);
            me.next = Some(Box::pin(piece));
        }
        let Some(next) = &mut me.next else {
            return Poll::Ready(None);
        };
        let read = std::task::ready!(next.as_mut().poll(cx));
        me.next = None;
        Poll::Ready(Some(match read {
            Ok((handle, bytes)) => {
                me.at += bytes.len() as u64;
                me.left -= bytes.len() as u64;
                me.handle = handle;
                Ok(Frame::data(bytes))
            }
            // All that is left is to break the answer off.
            Err(error) => {
                if let Some(broken) = me.broken.take() {
                    broken(error.kind());
                }
                Err(error.into())
            }
        }))
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

#[cfg(test)]
#[path = "local_files_tests.rs"]
mod tests;
