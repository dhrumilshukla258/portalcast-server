//! GET and HEAD /api/images/local?a=&s=&w=: My Library's pictures (src/routes/library/stream.ts, with
//! artSizes.ts and customArt.ts customArtPath). `a` is `<whose>.<kind>.<version>` as local_art.rs signs
//! it: a title's number, `f<number>` for an episode's still, or `c<content id>` for a picture chosen in
//! Admin. The rows say which file that is; it is read by the rules in local_files.rs, or asked of Jellyfin.
//!
//! **What is sent is a copy** in the image cache folder (image_cache.rs), named by the signed address and the
//! width `w`: the library's disk may be asleep. While there is a copy, neither the original nor Jellyfin is
//! looked at. Without one the request waits up to `WAIT`, as long as a disk takes to start, `WAITING` of them at
//! once; the others, and those it took too long for, get a 503 that nobody keeps, and the copy is made all the same.
//! A picture chosen in Admin lies in the data folder: it waits for no disk of the library.
//!
//! **Copies ahead**: after each scan `make_ahead` makes those that are missing, in the sizes the apps ask for, so a
//! viewer rarely waits: at night (`is_night`), with `PAUSE` after each original, so that the library's disk stays cool;
//! what is left waits for the next night. Only what a scan has just found new is made at once. Each is made in its
//! turn (heavy_turn.rs), the folders' first, then Jellyfin's. What cannot be made is noted (picture_notes.rs).
//! **One that Jellyfin fails on**, or that is too large for it, is noted for all its widths, and nobody's request asks
//! Jellyfin for it again before its time: after a day when it was gone afterwards, else after a minute, then longer.
//! **A changed picture** has a new version in its address, which the scan writes: nothing here compares files.
//! A copy that was removed to make room is made again when it is asked for, or after the next scan.
//!
//! A copy is scaled with ffmpeg (picture_sizes.rs), by Jellyfin for its own; without a width it is the picture as
//! it is, unless that is large. When ffmpeg fails, the original is sent and not kept, and ffmpeg tried again later. A
//! file it is not given at all (no JPEG, PNG or WebP) is kept as it is, up to `MOST_KEPT`.
//!
//! A picture's length is not among the headers here, as in Node, which sends pictures in chunks (not
//! Jellyfin's); hyper adds it, for it knows how long the body is.

use crate::body::Body;
use crate::hapi_bytes::{self, Made, Payload};
use crate::image_cache::{Fetched, Found as Kept, ImageCache, Key};
use crate::jellyfin_relay::{Drawing, Drawn, Ids, ROOT, Server};
use crate::local_files::{
    Config, Ctx, Left, Library, Place, Whole, cells, error, extension, folders_of, js_number,
    log_refused, text, text_answer,
};
use crate::picture_notes::Notes;
use crate::picture_sizes::{NotMade, WIDTHS, scaled};
use crate::secret::Secret;
use crate::sniff_image::{ImageKind, SVG_POLICY, sniff};
use crate::time::now_ms;
use crate::upstream::Facts;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Response, StatusCode};
use portalcast_base::query::values;
use portalcast_base::{disk, heavy_turn};
use regex::Regex;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::time::timeout;

/// The version in the address changes with the picture.
const YEAR: &str = "public, max-age=31536000, immutable";
/// How often a chosen picture may name another title's before it is none (Node: without end).
const STEPS: usize = 8;
/// How long a request without a copy waits: a disk takes about 11 s to start.
const WAIT: Duration = Duration::from_secs(15);
/// So many requests wait like that at once. A browser has six connections to an address, and the page and the
/// player need some.
const WAITING: usize = 4;
/// How long an app keeps an original that is sent because it could not be scaled.
const PASSING: &str = "public, max-age=600";
/// ffmpeg has no place free.
const BUSY: Left = "scaler_busy";
/// For a copy that is there, and a chosen picture: image_cache.rs and local_files.rs give up earlier.
const LONG: Duration = Duration::from_secs(60);
/// Originals read and scaled at once; each is held in memory meanwhile. Of Jellyfin's only one: it draws them in
/// its own memory, and when it falls over it is clear at which.
const TURNS: usize = 2;
const MOST_READ: u64 = 25 * 1024 * 1024;
/// The largest picture kept as it is.
const MOST_KEPT: usize = 8 * 1024 * 1024;
/// Asked for without a width, a poster, backdrop or still above this is scaled to the largest one.
const AS_IT_IS: usize = 1024 * 1024;
/// Copies held in memory.
const MEMORY: usize = 16 * 1024 * 1024;
/// What the apps show of each kind (webui imageSize.ts, Android ImageUrl.kt), most looked at first. None: no width.
const AHEAD: [(&str, &[Option<u32>]); 4] = [
    ("poster", &[Some(342), Some(780)]),
    ("backdrop", &[Some(780), Some(1280)]),
    ("logo", &[None]),
    ("still", &[Some(342), None]),
];
/// So many originals in a row out of reach: the disk or Jellyfin is away.
const GIVE_UP: usize = 5;
/// After each original.
const PAUSE: Duration = Duration::from_secs(2);
/// How often a long pass says how far it is.
const HOUR: Duration = Duration::from_secs(3600);
/// So many copies of what a scan has just found are made by day.
const NEW_MOST: usize = 100;
/// The notes are written after so many.
const NOTED_EVERY: usize = 20;
/// So often in a row without a place for ffmpeg makes a longer pause; so many of those end the pass.
const BUSY_MOST: usize = 5;
const BUSY_PAUSES: usize = 50;

/// Whether the library's disk may be read for copies at this hour of the server's day.
pub fn is_night(hour: i64) -> bool {
    (1..6).contains(&hour)
}

/// Why no copies are made ahead. None: they can be.
pub fn why_not(
    is_cache_on: bool,
    has_scan: bool,
    has_secret: bool,
    has_facts: bool,
) -> Option<&'static str> {
    [
        (is_cache_on, "the image cache is off (imageCacheGb)"),
        (has_scan, "no library was scanned yet"),
        (has_secret, "the server's secret is not known yet"),
        (has_facts, "the provider's facts are not known yet"),
    ]
    .into_iter()
    .find_map(|(is_there, why)| (!is_there).then_some(why))
}

/// What a pass goes by, and where its lines go.
pub struct Pace<'a> {
    pub is_night: &'a (dyn Fn() -> bool + Send + Sync),
    pub say: &'a (dyn Fn(Value) + Send + Sync),
}

/// What the copies are made and kept with.
pub(crate) struct Pictures {
    pub(crate) cache: Arc<ImageCache>,
    /// ffmpeg.
    pub(crate) program: Vec<OsString>,
    /// For the library's folders, for Jellyfin, and for chosen ones: none waits for another's disk.
    folders: Semaphore,
    jellyfin: Semaphore,
    chosen: Semaphore,
    /// Requests that wait for a copy.
    waiting: Semaphore,
    pub(crate) wait: Duration,
    pub(crate) pause: Duration,
    pub(crate) hour: Duration,
    /// What was missing at the last pass. None: there was none since the start.
    missing: Mutex<Option<HashSet<String>>>,
    pub(crate) notes: Notes,
}

impl Pictures {
    pub(crate) fn new(program: Vec<OsString>) -> Pictures {
        Pictures {
            cache: ImageCache::new(MEMORY),
            program,
            folders: Semaphore::new(TURNS),
            jellyfin: Semaphore::new(1),
            chosen: Semaphore::new(TURNS),
            waiting: Semaphore::new(WAITING),
            wait: WAIT,
            pause: PAUSE,
            hour: HOUR,
            missing: Mutex::default(),
            notes: Notes::default(),
        }
    }
}

/// Where an original is.
enum Source {
    There(Drawing),
    Here(Place),
}

/// A copy to be made.
struct Wanted {
    source: Source,
    /// Its address and width.
    name: String,
    /// What the scan saw of it ("": not asked for).
    is: String,
    width: Option<u32>,
    is_logo: bool,
    is_chosen: bool,
    /// Nobody waits for it.
    is_ahead: bool,
}

/// The copy's name in the cache; Node's for the ones it scaled.
fn key_of(config: &Config, address: &str, signature: &str, width: Option<u32>) -> Key {
    let width = width.unwrap_or(0);
    Key::local(
        &config.image_cache,
        &format!("{address}.{signature}|{width}"),
    )
}

/// The name in the notes, and in the log.
fn name_of(address: &str, width: Option<u32>) -> String {
    format!("{address}|{}", width.unwrap_or(0))
}

/// The name in the notes for all widths of a picture; `name`: that of one of them, or its address.
fn whole_name(name: &str) -> String {
    let address = name.split('|').next().unwrap_or("");
    format!("{address}|all")
}

/// The notes' file, beside the copies.
fn notes_file(config: &Config) -> PathBuf {
    config.image_cache.join("local").join("not-made.json")
}

/// One of the library's pictures.
struct Original {
    address: String,
    kind: &'static str,
    /// Name, size and time as the scan saw them ("": not known, or Jellyfin's).
    is: String,
    is_jellyfins: bool,
}

/// The library's pictures (art.ts artMarker, with the versions the scan and local_titles.rs give them).
/// `has_jellyfin`: those of Jellyfin too.
fn all_of(conn: &Connection, has_jellyfin: bool) -> rusqlite::Result<Vec<Original>> {
    let mut all = Vec::new();
    let from = if has_jellyfin { "" } else { ROOT };
    let sql = "SELECT id, art, root = ?2 FROM local_items WHERE missingSince IS NULL AND art IS NOT NULL AND root <> ?1 ORDER BY id DESC";
    let mut titles = conn.prepare(sql)?;
    let mut titles = titles.query([from, ROOT])?;
    while let Some(row) = titles.next()? {
        let (id, art): (i64, Sql) = (row.get(0)?, row.get(1)?);
        let art = json_of(art).unwrap_or(Value::Null);
        for (kind, _) in AHEAD {
            if art[kind].as_str().is_none_or(str::is_empty) {
                continue;
            }
            let seen = &art["seen"][kind];
            let version = seen["v"].as_f64().or(art["v"].as_f64()).unwrap_or(0.0);
            all.push(Original {
                address: format!("{id}.{kind}.{}", version as i64),
                kind,
                is: seen["is"].as_str().unwrap_or("").into(),
                is_jellyfins: row.get(2)?,
            });
        }
    }
    let sql = "SELECT id, mtimeMs, thumbSeen, root = ?2 FROM media_files WHERE missingSince IS NULL AND thumb <> '' AND root <> ?1 ORDER BY id DESC";
    let mut files = conn.prepare(sql)?;
    let mut files = files.query([from, ROOT])?;
    while let Some(row) = files.next()? {
        let (id, changed): (i64, Option<f64>) = (row.get(0)?, row.get(1)?);
        let seen = json_of(row.get(2)?).unwrap_or(Value::Null);
        let of_video = (changed.unwrap_or(0.0) / 1000.0).floor();
        let version = seen["v"].as_f64().unwrap_or(of_video);
        all.push(Original {
            address: format!("f{id}.still.{}", version as i64),
            kind: "still",
            is: seen["is"].as_str().unwrap_or("").into(),
            is_jellyfins: row.get(3)?,
        });
    }
    Ok(all)
}

/// What a pass did.
#[derive(Debug)]
pub struct Pass {
    pub made: usize,
    /// Still missing, and may be had later.
    pub left: usize,
    /// A disk or Jellyfin was out of reach.
    pub is_away: bool,
}

/// A copy the pass is to make.
struct Job {
    /// Its place among the originals.
    of: usize,
    width: Option<u32>,
    /// The last pass did not know of it.
    is_new: bool,
}

/// What became of it.
enum Tried {
    Yes,
    /// It cannot be, now or for good: that is noted.
    No,
    Busy,
    /// Its original is out of reach.
    Away,
}

/// The SHA-1 of a text, in hex.
pub fn sha1(text: &str) -> String {
    let hash = Sha1::digest(text.as_bytes());
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// Which picture an address means.
enum Asked {
    Title(i64),
    Still(i64),
    Chosen(String),
}

/// Where it is.
enum Found {
    /// In Jellyfin: the item it belongs to.
    There(String),
    /// Here: its file's name, and where that may be (None: nowhere).
    Here(String, Option<Place>),
    None,
}

/// An address's parts; None for one of another form.
fn read(address: &str) -> Option<(Result<Asked, Left>, &str)> {
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:(f?)([0-9]+)|c((?:movie|series)_[A-Za-z0-9_-]+))\.(poster|backdrop|logo|still)\.[0-9]+$",
        )
        .expect("picture address")
    });
    let parts = ADDRESS.captures(address)?;
    let kind = parts.get(4)?.as_str();
    if let Some(id) = parts.get(3) {
        return Some((Ok(Asked::Chosen(id.as_str().into())), kind));
    }
    let id = parts.get(2)?.as_str().parse::<i64>();
    let id = id.ok().filter(|id| *id < 1 << 53).ok_or("odd_id");
    let is_still = parts.get(1).is_some_and(|f| !f.is_empty());
    let asked = id.map(if is_still { Asked::Still } else { Asked::Title });
    Some((asked, kind))
}

fn picture_kind(name: &str) -> Option<&'static str> {
    Some(match &*extension(name) {
        ".jpg" | ".jpeg" => "image/jpeg",
        ".png" => "image/png",
        ".webp" => "image/webp",
        _ => return None,
    })
}

/// An episode's thumbnail beside it.
fn still(conn: &Connection, id: i64) -> Result<Found, Left> {
    let sql = "SELECT root, relPath, thumb, libraryId FROM media_files WHERE id = ?1";
    let Some([root, rel, thumb, library]) = cells(conn, sql, id)? else {
        return Ok(Found::None);
    };
    let Some(thumb) = text(thumb)?.filter(|t| !t.is_empty()) else {
        return Ok(Found::None);
    };
    let root = text(root)?.ok_or("odd_value")?;
    if root == ROOT {
        let rel = text(rel)?.ok_or("odd_value")?;
        return Ok(Ids::of(&rel).map_or(Found::None, |ids| Found::There(ids.item.into())));
    }
    let place = Place::of(&folders_of(conn, &library)?, &root, &[&thumb]);
    Ok(Found::Here(thumb, place))
}

/// The picture in a title's folder.
fn of_title(conn: &Connection, id: i64, kind: &str) -> Result<Found, Left> {
    let sql = "SELECT root, relPath, art, libraryId FROM local_items WHERE id = ?1";
    let Some([root, rel, art, library]) = cells(conn, sql, id)? else {
        return Ok(Found::None);
    };
    let art: Value = match text(art)? {
        Some(json) => serde_json::from_str(&json).map_err(|_| "odd_value")?,
        None => Value::Null,
    };
    let name = match art.get(kind) {
        Some(Value::String(name)) if !name.is_empty() => name,
        None | Some(Value::Null | Value::String(_)) => return Ok(Found::None),
        Some(_) => return Err("odd_value"),
    };
    let root = text(root)?.ok_or("odd_value")?;
    let rel = text(rel)?.ok_or("odd_value")?;
    if root == ROOT {
        return Ok(Found::There(rel));
    }
    let place = Place::of(&folders_of(conn, &library)?, &root, &[&rel, name]);
    Ok(Found::Here(name.clone(), place))
}

/// JSON as its column holds it.
fn json_of(cell: Sql) -> Result<Value, Left> {
    match text(cell)? {
        Some(json) => serde_json::from_str(&json).map_err(|_| "odd_value"),
        None => Ok(Value::Null),
    }
}

/// What the admin chose for a title that is hidden now (title_store.rs, customArt.ts readKept): other
/// versions still use its picture.
fn kept_lock(conn: &Connection, id: &str) -> Result<Value, Left> {
    let sql = "SELECT value FROM system_config WHERE key = ?1";
    match cells(conn, sql, format!("kept_title:{id}"))? {
        Some([kept]) => Ok(json_of(kept)?
            .get_mut("artLocked")
            .map_or(Value::Null, Value::take)),
        None => Ok(Value::Null),
    }
}

/// customArtPath: the picture chosen for a title, or for another version of it (`@<content id>`).
fn chosen(conn: &Connection, folder: &Path, id: String, kind: &str) -> Result<Found, Left> {
    let mut id = id;
    for _ in 0..STEPS {
        let sql = "SELECT artLocked FROM content_meta WHERE id = ?1";
        let mut lock = match cells(conn, sql, &id)? {
            Some([lock]) => json_of(lock)?,
            None => kept_lock(conn, &id)?,
        };
        if let Value::String(json) = &lock {
            lock = serde_json::from_str(json).unwrap_or(Value::Null);
        }
        let name = match lock.get(kind) {
            Some(Value::String(name)) if !name.is_empty() => name,
            None | Some(Value::Null | Value::String(_)) => return Ok(Found::None),
            Some(_) => return Err("odd_value"),
        };
        if let Some(other) = name.strip_prefix('@') {
            id = other.to_string();
            continue;
        }
        let is_kept = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
        let own: String = id.chars().filter(is_kept).collect();
        let place = Place::in_folder(folder, &[&own, name]);
        return Ok(Found::Here(name.clone(), place));
    }
    Ok(Found::None)
}

impl Library {
    pub async fn picture(self: &Arc<Self>, ctx: &Ctx<'_>) -> Result<Response<Body>, Left> {
        let [address, signature, width] = values(ctx.query, ["a", "s", "w"])?;
        let address = address.unwrap_or_default();
        let signature = signature.unwrap_or_default();
        let not_found = || text_answer(ctx, StatusCode::NOT_FOUND, "Not found");
        let Some((asked, kind)) = read(&address) else {
            return not_found().await;
        };
        if !is_same(&ctx.secret.local_art_signature(&address), &signature) {
            return not_found().await;
        }
        let width = match width {
            Some(width) => js_number(&width)?,
            None => f64::NAN,
        };
        let width = WIDTHS.into_iter().find(|w| f64::from(*w) == width);
        let is_chosen = matches!(asked, Ok(Asked::Chosen(_)));
        let found = self.find(asked?, kind, ctx.config).await?;
        let is_jellyfins = matches!(found, Found::There(_));
        let mut by_name = Some("image/jpeg");
        let source = match found {
            Found::There(item) => Drawing::of(&item, kind, width).map(Source::There),
            Found::Here(name, place) => {
                by_name = picture_kind(&name);
                if place.is_none() {
                    log_refused(&format!("picture {address}"));
                }
                place.map(Source::Here)
            }
            Found::None => None,
        };
        let (Some(source), Some(by_name)) = (source, by_name) else {
            return not_found().await;
        };
        let key = key_of(ctx.config, &address, &signature, width);
        let wanted = Wanted {
            source,
            name: name_of(&address, width),
            is: String::new(),
            width,
            is_logo: kind == "logo",
            is_chosen,
            is_ahead: false,
        };
        let cache = &self.pictures.cache;
        let (body, length, head) = match self.copy(key, wanted, ctx.config, ctx.facts).await {
            Some(Kept::Bytes(bytes)) => {
                let (length, head) = (bytes.len() as u64, sniff(&bytes));
                (cache.send_bytes(bytes), length, head)
            }
            Some(Kept::File(file)) => match cache.send_file(&file, 0, file.length).await {
                Some(body) => (body, file.length, sniff(&file.head)),
                None => return not_yet(ctx).await,
            },
            Some(Kept::Missing) if is_jellyfins => {
                let status = StatusCode::NOT_FOUND;
                return Ok(error(ctx, status, "Jellyfin no longer has this file"));
            }
            Some(Kept::Missing) => return not_found().await,
            Some(Kept::Unreachable) if is_jellyfins => {
                let status = StatusCode::BAD_GATEWAY;
                return Ok(error(ctx, status, "Jellyfin is not reachable"));
            }
            Some(Kept::Unreachable | Kept::Node(BUSY)) | None => return not_yet(ctx).await,
            Some(Kept::Node(why)) => return Err(why),
        };
        let mut headers = HeaderMap::new();
        let by_name = if width.is_some() {
            "image/jpeg"
        } else {
            by_name
        };
        let kind = head.map_or(by_name, ImageKind::mime);
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
        let name = name_of(&address, width);
        let is_passing = self.pictures.notes.is_paused(&name, now_ms());
        let keep = if is_passing { PASSING } else { YEAR };
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(keep));
        if head == Some(ImageKind::Svg) {
            let policy = HeaderValue::from_static(SVG_POLICY);
            headers.insert(header::CONTENT_SECURITY_POLICY, policy);
        }
        if is_jellyfins {
            headers.insert(header::CONTENT_LENGTH, length.into());
        }
        let made = Made {
            status: StatusCode::OK,
            fixed: is_jellyfins,
            headers,
            payload: Payload::Stream(body),
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }

    async fn find(
        self: &Arc<Self>,
        asked: Asked,
        kind: &str,
        config: &Config,
    ) -> Result<Found, Left> {
        let (kind, folder) = (kind.to_string(), config.custom_art.clone());
        self.read(move |conn| match asked {
            Asked::Title(id) => of_title(conn, id, &kind),
            Asked::Still(id) => still(conn, id),
            Asked::Chosen(id) => chosen(conn, &folder, id, &kind),
        })
        .await
    }

    /// The copy, made when there is none. None: a viewer waits no longer, and it goes on being made.
    async fn copy(
        self: &Arc<Self>,
        key: Key,
        wanted: Wanted,
        config: &Config,
        facts: &Facts,
    ) -> Option<Kept> {
        let pictures = &self.pictures;
        // Ahead of time it takes as long as it takes: every step has its own limit.
        let is_ahead = wanted.is_ahead;
        let is_sure = wanted.is_chosen || pictures.cache.has(&key).await;
        let (me, config, facts) = (self.clone(), config.clone(), facts.clone());
        let got = pictures
            .cache
            .get(key, move || me.original(wanted, config, facts));
        if is_ahead {
            return Some(got.await);
        }
        if is_sure {
            return timeout(LONG, got).await.ok();
        }
        // Without a place it is begun all the same.
        let place = pictures.waiting.try_acquire();
        let patience = place.as_ref().map_or(Duration::ZERO, |_| pictures.wait);
        timeout(patience, got).await.ok()
    }

    /// Makes a copy from the original. The one place here that reads the library's disk or asks Jellyfin.
    async fn original(self: Arc<Self>, wanted: Wanted, config: Config, facts: Facts) -> Fetched {
        let pictures = &self.pictures;
        let turns = match &wanted.source {
            Source::There(_) => &pictures.jellyfin,
            Source::Here(_) if wanted.is_chosen => &pictures.chosen,
            Source::Here(_) => &pictures.folders,
        };
        let Ok(_turn) = turns.acquire().await else {
            return Fetched::Unreachable;
        };
        let place = match wanted.source {
            Source::There(drawing) => {
                return self.drawn(&drawing, &wanted.name, &config, &facts).await;
            }
            Source::Here(place) => place,
        };
        let what = format!("picture {}", wanted.name);
        let bytes = match self.read_whole(Some(place), &what, MOST_READ).await {
            Whole::Bytes(bytes) => bytes,
            Whole::Gone => return Fetched::Missing,
            Whole::Silent => return Fetched::Unreachable,
        };
        let is_large = !wanted.is_logo && bytes.len() > AS_IT_IS;
        let width = wanted.width.or(is_large.then_some(WIDTHS[2]));
        if let Some(width) = width {
            let (notes, name) = (&pictures.notes, &wanted.name);
            let made = if notes.is_paused(name, now_ms()) {
                Err(NotMade::Failed)
            } else {
                let made = scaled(&pictures.program, &bytes, width, wanted.is_ahead).await;
                if made == Err(NotMade::Failed) {
                    notes.failed(name, &wanted.is, now_ms());
                }
                made
            };
            match made {
                Ok(small) => {
                    notes.made(name);
                    return Fetched::Image(small, Vec::new());
                }
                Err(NotMade::Busy) => return Fetched::Node(BUSY),
                // Kept, it would stand for the small one for good.
                Err(NotMade::Failed) => return Fetched::Passing(bytes),
                Err(NotMade::Never) => {}
            }
        }
        if bytes.len() > MOST_KEPT {
            return Fetched::Missing;
        }
        pictures.notes.made(&wanted.name);
        Fetched::Image(bytes, Vec::new())
    }

    /// A picture of Jellyfin's, unless it failed on it before.
    async fn drawn(
        &self,
        drawing: &Drawing,
        name: &str,
        config: &Config,
        facts: &Facts,
    ) -> Fetched {
        let (notes, whole) = (&self.pictures.notes, whole_name(name));
        let file = notes_file(config);
        notes.read(&file).await;
        if notes.is_left(&whole, "", now_ms()) {
            let is_paused = notes.is_paused(&whole, now_ms());
            return if is_paused {
                Fetched::Unreachable
            } else {
                Fetched::Missing
            };
        }
        match self.jellyfin.picture(config, facts, drawing, name).await {
            Drawn::Picture(bytes) => {
                notes.made(&whole);
                Fetched::Image(bytes, Vec::new())
            }
            Drawn::Missing => Fetched::Missing,
            Drawn::TooLarge => {
                notes.gone(&whole, "");
                notes.write(&file).await;
                Fetched::Missing
            }
            // Of all pictures perhaps (its disk is full): soon again.
            Drawn::Failed => {
                notes.failed(&whole, "", now_ms());
                Fetched::Unreachable
            }
            Drawn::Broke => {
                notes.broke(&whole, now_ms());
                notes.write(&file).await;
                Fetched::Unreachable
            }
            Drawn::Away => Fetched::Unreachable,
            Drawn::Node(why) => Fetched::Node(why),
        }
    }

    /// When a library was last read, by whichever program.
    pub async fn last_scan(self: &Arc<Self>) -> Result<Option<String>, Left> {
        self.read(|conn| {
            let sql = "SELECT MAX(lastScanAt) FROM libraries";
            conn.query_row(sql, [], |row| row.get(0))
                .map_err(|_| "database")
        })
        .await
    }

    /// Makes the copies that are missing: at night all of them, by day the new ones.
    pub async fn make_ahead(
        self: &Arc<Self>,
        config: &Config,
        facts: &Facts,
        secret: &Secret,
        pace: &Pace<'_>,
    ) -> Result<Pass, Left> {
        let has_jellyfin = Server::of(config).is_some();
        let all = self.read(move |conn| all_of(conn, has_jellyfin).map_err(|_| "database"));
        let all = all.await?;
        let notes = &self.pictures.notes;
        let file = notes_file(config);
        notes.read(&file).await;
        let known: HashSet<&str> = all.iter().map(|o| o.address.as_str()).collect();
        // A chosen one (`c...`) is none of the library's.
        notes.keep(|name| {
            let address = name.split('|').next().unwrap_or("");
            name.starts_with('c') || known.contains(address)
        });
        // The folders', then Jellyfin's: one that hangs holds up none of the folders'.
        let mut lists = [VecDeque::new(), VecDeque::new()];
        let mut missing = HashSet::new();
        for (kind, widths) in AHEAD {
            for (of, original) in all.iter().enumerate().filter(|(_, o)| o.kind == kind) {
                if notes.is_left(&whole_name(&original.address), "", now_ms()) {
                    continue;
                }
                for width in widths.iter().copied() {
                    let name = name_of(&original.address, width);
                    let key = key_with(config, secret, &original.address, width);
                    if !notes.is_left(&name, &original.is, now_ms())
                        && !self.pictures.cache.has(&key).await
                    {
                        let is_new = false;
                        lists[usize::from(original.is_jellyfins)].push_back(Job {
                            of,
                            width,
                            is_new,
                        });
                        missing.insert(name);
                    }
                }
            }
        }
        let total = missing.len();
        let before = {
            let known = self.pictures.missing.lock();
            known
                .unwrap_or_else(PoisonError::into_inner)
                .replace(missing)
        };
        let mut new = 0;
        if let Some(before) = &before {
            for job in lists.iter_mut().flatten() {
                let name = name_of(&all[job.of].address, job.width);
                job.is_new = new < NEW_MOST && !before.contains(&name);
                new += usize::from(job.is_new);
            }
        }
        if before.is_none() || total > 0 {
            (pace.say)(json!({
                "event": "library_pictures_missing", "missing": total, "folder": file.parent(),
                "now": if (pace.is_night)() { total } else { new },
            }));
        }

        let (mut made, mut failed, mut is_away) = (0, 0, false);
        let (mut why, mut said) = ("done", Instant::now());
        for list in &mut lists {
            let (mut away, mut busy, mut busy_pauses, mut last) = (0, 0, 0, None);
            while let Some(job) = list.pop_front() {
                if !job.is_new && !(pace.is_night)() {
                    why = "the night is over, or not there yet";
                    continue;
                }
                if disk::PICTURES.is_low() {
                    why = "the disk with the copies is nearly full";
                    break;
                }
                // Jellyfin has just failed on its other width: it is not asked, and that says nothing of the next.
                if notes.is_left(&whole_name(&all[job.of].address), "", now_ms()) {
                    failed += 1;
                    continue;
                }
                // Its other width is read from the system's memory.
                if last.is_some_and(|of| of != job.of) {
                    tokio::time::sleep(self.pictures.pause).await;
                }
                last = Some(job.of);
                let turn = heavy_turn::take("pictures").await;
                let done = self.make_one(&all[job.of], job.width, config, facts, secret);
                let done = done.await;
                drop(turn);
                match done {
                    Tried::Yes => (made, away, busy) = (made + 1, 0, 0),
                    Tried::No => (failed, away, busy) = (failed + 1, 0, 0),
                    Tried::Away => {
                        (is_away, away) = (true, away + 1);
                        why = "a disk or Jellyfin is away";
                        if away == GIVE_UP {
                            break;
                        }
                    }
                    Tried::Busy => {
                        list.push_back(job);
                        busy += 1;
                        if busy == BUSY_MOST {
                            (busy, busy_pauses) = (0, busy_pauses + 1);
                            if busy_pauses == BUSY_PAUSES {
                                why = "ffmpeg had no place";
                                break;
                            }
                            tokio::time::sleep(self.pictures.pause * 5).await;
                        }
                    }
                }
                if (made + failed) % NOTED_EVERY == 0 {
                    notes.write(&file).await;
                }
                if said.elapsed() >= self.pictures.hour {
                    said = Instant::now();
                    (pace.say)(json!({
                        "event": "library_pictures_going", "made": made,
                        "left": total - made - failed,
                    }));
                }
            }
        }
        notes.write(&file).await;
        let left = total - made - failed;
        if total > 0 {
            (pace.say)(json!({
                "event": "library_pictures_made", "made": made, "failed": failed, "left": left,
                "why": if left == 0 { "done" } else { why },
            }));
        }
        Ok(Pass {
            made,
            left,
            is_away,
        })
    }

    async fn make_one(
        self: &Arc<Self>,
        original: &Original,
        width: Option<u32>,
        config: &Config,
        facts: &Facts,
        secret: &Secret,
    ) -> Tried {
        let (address, kind) = (original.address.as_str(), original.kind);
        let Some((Ok(asked), _)) = read(address) else {
            return Tried::No;
        };
        let source = match self.find(asked, kind, config).await {
            Ok(Found::There(item)) => Drawing::of(&item, kind, width).map(Source::There),
            Ok(Found::Here(name, place)) => {
                let place = place.filter(|_| picture_kind(&name).is_some());
                place.map(Source::Here)
            }
            Ok(Found::None) => None,
            Err(_) => return Tried::Away,
        };
        let name = name_of(address, width);
        let Some(source) = source else {
            // Out of the library, or of no kind that is sent.
            self.pictures.notes.gone(&name, &original.is);
            return Tried::No;
        };
        let wanted = Wanted {
            source,
            name: name.clone(),
            is: original.is.clone(),
            width,
            is_logo: kind == "logo",
            is_chosen: false,
            is_ahead: true,
        };
        let notes = &self.pictures.notes;
        let key = key_with(config, secret, address, width);
        match self.copy(key, wanted, config, facts).await {
            // The original was given for it.
            Some(Kept::Bytes(_)) if notes.is_paused(&name, now_ms()) => Tried::No,
            Some(Kept::Bytes(_) | Kept::File(_)) => Tried::Yes,
            Some(Kept::Missing) => {
                notes.gone(&name, &original.is);
                Tried::No
            }
            Some(Kept::Node(BUSY)) => Tried::Busy,
            _ => Tried::Away,
        }
    }
}

/// `key_of` an address this server signs.
fn key_with(config: &Config, secret: &Secret, address: &str, width: Option<u32>) -> Key {
    key_of(config, address, &secret.local_art_signature(address), width)
}

/// The copy is being made: no picture for now, and nobody keeps this answer.
async fn not_yet(ctx: &Ctx<'_>) -> Result<Response<Body>, Left> {
    let status = StatusCode::SERVICE_UNAVAILABLE;
    let mut answer = text_answer(ctx, status, "Not ready yet").await?;
    let headers = answer.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("15"));
    Ok(answer)
}

/// Equal, in a time that does not tell where they differ.
pub fn is_same(a: &str, b: &str) -> bool {
    let pairs = a.bytes().zip(b.bytes());
    a.len() == b.len() && pairs.fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_night_is_from_one_to_six() {
        let night: Vec<i64> = (0..24).filter(|hour| is_night(*hour)).collect();
        assert_eq!(night, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn what_keeps_a_pass_from_beginning_is_said() {
        assert_eq!(why_not(true, true, true, true), None);
        let whys = [
            why_not(false, true, true, true),
            why_not(true, false, true, true),
            why_not(true, true, false, true),
            why_not(true, true, true, false),
        ];
        let said: HashSet<&str> = whys.into_iter().flatten().collect();
        assert_eq!(said.len(), 4);
    }

    #[test]
    fn an_address_is_one_of_three_forms() {
        let of = |text: &str| {
            read(text).map(|(asked, kind)| {
                let whose = match asked {
                    Ok(Asked::Title(id)) => format!("title {id}"),
                    Ok(Asked::Still(id)) => format!("still {id}"),
                    Ok(Asked::Chosen(id)) => format!("chosen {id}"),
                    Err(why) => why.into(),
                };
                format!("{whose} {kind}")
            })
        };
        assert_eq!(of("12.poster.5").as_deref(), Some("title 12 poster"));
        assert_eq!(of("f12.still.0").as_deref(), Some("still 12 still"));
        assert_eq!(
            of("cseries_5-a.logo.1").as_deref(),
            Some("chosen series_5-a logo")
        );
        let long = "99999999999999999999.poster.1";
        assert_eq!(of(long).as_deref(), Some("odd_id poster"));
        for text in [
            "",
            "12.poster",
            "12.poster.x",
            "12.fanart.1",
            "c12.poster.1",
            "cmovie_../x.poster.1",
            "cmovie_é.poster.1",
            "../12.poster.1",
            "12.poster.1\n",
            "g12.poster.1",
        ] {
            assert_eq!(of(text), None, "{text}");
        }
    }

    /// Written from customArtPath, not recorded.
    #[test]
    fn a_hidden_titles_picture_is_still_found() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(crate::schema::prepare(&conn).failures.is_empty());
        conn.execute_batch(
            r#"INSERT INTO content_meta (id, artLocked, createdAt, updatedAt) VALUES
                 ('movie_2', '{"poster":"@movie_1","logo":"@movie_3","v":3}', '', ''), ('movie_4', NULL, '', '');
               INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES
                 ('kept_title:movie_1', '{"artLocked":{"poster":"poster.png","v":3},"tmdbIdLocked":9,"poster":"p"}', '', ''),
                 ('kept_title:movie_4', '{"artLocked":{"poster":"old.png"}}', '', ''),
                 ('kept_title:movie_5', 'null', '', ''), ('kept_title:movie_6', '{"artLocked":null}', '', '');"#,
        )
        .unwrap();
        let name = |id: &str, kind: &str| match chosen(
            &conn,
            Path::new("/custom"),
            id.to_string(),
            kind,
        ) {
            Ok(Found::Here(name, _)) => Some(name),
            Ok(_) => None,
            Err(why) => panic!("{id}: {why}"),
        };
        assert_eq!(name("movie_2", "poster").as_deref(), Some("poster.png"));
        assert_eq!(name("movie_1", "poster").as_deref(), Some("poster.png"));
        // Kept without this picture, not kept at all, or the title has a row: that one counts.
        for (id, kind) in [
            ("movie_1", "logo"),
            ("movie_2", "logo"),
            ("movie_3", "poster"),
            ("movie_4", "poster"),
            ("movie_5", "poster"),
            ("movie_6", "poster"),
        ] {
            assert_eq!(name(id, kind), None, "{id} {kind}");
        }
    }
}
