//! Subtitles and what is inside a film (src/routes/streaming/subtitles.ts,
//! src/routes/stalkerV2/subtitles.ts, src/content/subtitleChoices.ts, movieHash.ts).
//! rust/tests/cases/subtitles.json is recorded from Node's routes.
//!
//! | Route | From |
//! |---|---|
//! | GET /api/media/info, /api/media/subtitle | ffprobe and ffmpeg (media_probe.rs), or Jellyfin |
//! | GET /api/v2/subtitles/search, /download | the subtitle sites (subtitle_search.rs), `subtitle_files` |
//! | POST /api/v2/subtitles/kept | `subtitle_choices` |
//!
//! - **What is read is what a stream token names**, never an address or a path from the request.
//! - **The provider is asked no more than Node asks it**: for a film's tracks once however many wait for
//!   them, for its hash two pieces of 64 KB one after the other; both are kept for six hours, also that there
//!   is no hash. Not so for a file of the library, whose disk may only have been asleep.
//! - **What goes to a site goes on when the app has left**, so that a download that was counted there is
//!   stored; one that cannot be is kept in memory. The same work asked for by several at once is done once,
//!   and what comes of it, also a failure, is for all of them.
//! - What is kept has a budget in bytes (subtitle_memory.rs).
//! - Before a site or the provider was asked, a request may be left to Node (Err); after that it is
//!   answered here, but for a film whose server this cannot speak to.
//!
//! Better than Node on purpose (`rust` in the recording): a playlist is not given to ffprobe or ffmpeg,
//! which would open whatever it names; without ffmpeg there is an error, not a broken server.
//!
//! Tables: `subtitle_files` and `subtitle_choices` are read and written, `users`, `media_files`,
//! `libraries` and `config_profiles` read. Node reads the two anew each time, so it is told nothing.

use crate::access_log::logged_query;
use crate::api;
use crate::db::active_profile;
use crate::hapi_bytes::{self, End, Made, Payload};
use crate::jellyfin_relay::{Ids, ROOT};
use crate::js_json::{JsObject, restringify};
use crate::local_files::{
    self, Config, Left, Library, Place, cells, extension, folders_of, text, text_answer, to_vtt,
};
use crate::media_probe::{
    self, Bounds, Failure, Leash, Lost, Prober, Programs, Provider, Remote, Source, Whose,
    metadata_json, track_json,
};
use crate::secret::Secret;
use crate::security::Event;
use crate::settings::js_trim;
use crate::stream_events::refusal;
use crate::stream_relay::Answered;
use crate::stream_tokens::{Entry, Found as Known, StreamTokens, Token};
use crate::subtitle_choices::{Item, choices, js_round, keep, with_choices};
use crate::subtitle_search::{
    self, Account, Fetched, Found, Search, ServerKeys, Wanted, With, film_path,
};
use crate::subtitle_text::{Id, clean_label, language_name};
use crate::time::{now_ms, sequelize_date};
use crate::title_clean::{Rules, RulesCache};
use crate::upstream::{self, Facts, Got, Upstream};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use portalcast_base::js_number::{js_number as number_json, number_of};
use portalcast_base::query::values;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::timeout;

const INFO: &str = "/api/media/info";
const TRACK: &str = "/api/media/subtitle";
const SEARCH: &str = "/api/v2/subtitles/search";
const DOWNLOAD: &str = "/api/v2/subtitles/download";
const KEPT: &str = "/api/v2/subtitles/kept";

/// As Node keeps them.
const PROBED_FOR: Duration = Duration::from_secs(6 * 60 * 60);
const SEARCHED_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// What they may take in memory, in bytes.
const PROBED: usize = 1024 * 1024;
const HASHES: usize = 256 * 1024;
const SEARCHED: usize = 4 * 1024 * 1024;
const UNSTORED: usize = 8 * 1024 * 1024;
/// How long a file that is no subtitle is not asked for again.
const REFUSED_FOR: Duration = Duration::from_secs(60 * 60);
/// How long a request waits for the database before it is left to Node.
const TURN: Duration = Duration::from_secs(5);
const MAX_KEPT_BODY: usize = 2048;
/// An end of a file for its hash, and how long it may take.
const PIECE: usize = 64 * 1024;
const PIECE_LIMIT: Duration = Duration::from_secs(15);
/// Jellyfin's conversion of a track, to its end.
const JELLYFIN_TRACK_LIMIT: Duration = Duration::from_secs(120);
const TRACK_MAX: u32 = 64;
const MAX_SAFE: i64 = (1 << 53) - 1;

#[path = "subtitle_memory.rs"]
pub mod memory;
use memory::{Kept, Shared};

// ── what a token stands for ─────────────────────────────────────────────────────

/// The number in `local:<number>`.
fn local_id(resource: &str) -> Result<Option<i64>, Left> {
    let digits = resource.strip_prefix("local:").unwrap_or("");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let id = digits.parse::<i64>().ok().filter(|id| *id <= MAX_SAFE);
    id.map(Some).ok_or("odd_id")
}

/// A file of the library that is not marked missing.
struct FileRow {
    id: i64,
    root: String,
    rel: String,
    /// None: its row may not name it.
    place: Option<Place>,
    sidecars: Option<String>,
    duration: Sql,
    video: Option<String>,
    audio: Option<String>,
    subtitles: Option<String>,
}

impl FileRow {
    fn of(conn: &Connection, id: i64) -> Result<Option<FileRow>, Left> {
        let sql = "SELECT root, relPath, missingSince, libraryId, sidecars, duration, videoCodec, \
                   audioTracks, subtitleTracks FROM media_files WHERE id = ?1";
        let Some(row) = cells(conn, sql, id)? else {
            return Ok(None);
        };
        let [
            root,
            rel,
            missing,
            library,
            sidecars,
            duration,
            video,
            audio,
            subtitles,
        ] = row;
        if text(missing)?.is_some_and(|since| !since.is_empty()) {
            return Ok(None);
        }
        let root = text(root)?.ok_or("odd_value")?;
        let rel = text(rel)?.ok_or("odd_value")?;
        Ok(Some(FileRow {
            id,
            place: Place::of(&folders_of(conn, &library)?, &root, &[&rel]),
            root,
            rel,
            sidecars: text(sidecars)?,
            duration,
            video: text(video)?,
            audio: text(audio)?,
            subtitles: text(subtitles)?,
        }))
    }

    fn is_jellyfins(&self) -> bool {
        self.root == ROOT
    }

    /// For the log.
    fn name(&self) -> String {
        format!("file {}", self.id)
    }

    fn source(&self, library: &Arc<Library>) -> Option<Source> {
        Some(Source::Library {
            library: library.clone(),
            place: self.place.clone()?,
            what: self.name(),
            extension: extension(&self.rel),
        })
    }
}

/// A JSON column that is a list, or nothing.
fn list(json: Option<&str>) -> Result<Vec<Value>, Left> {
    match json.map(serde_json::from_str) {
        None | Some(Ok(Value::Null)) => Ok(Vec::new()),
        Some(Ok(Value::Array(list))) => Ok(list),
        Some(_) => Err("odd_value"),
    }
}

/// externalSubtitles: the subtitle files beside a film, as links.
fn external(sidecars: Option<&str>, token: &str) -> Result<String, Left> {
    let mut links = Vec::new();
    for (n, side) in list(sidecars)?.iter().enumerate() {
        let side = side.as_object().ok_or("odd_value")?;
        let given = |name: &str| side.get(name).filter(|v| !v.is_null());
        let language = match given("language") {
            None => None,
            Some(Value::String(language)) => Some(language.as_str()),
            Some(_) => return Err("odd_value"),
        };
        let name = match language.filter(|l| !l.is_empty()) {
            Some(language) => language_name(language).ok_or("language")?,
            None => "Subtitle".into(),
        };
        let is_forced = side
            .get("forced")
            .is_some_and(portalcast_net::outcome::truthy);
        let label = if is_forced {
            format!("{name} · forced")
        } else {
            name
        };
        links.push(api::object(&[
            ("label", Some(label.into())),
            ("language", language.map(Value::from)),
            ("forced", side.get("forced").cloned()),
            (
                "url",
                Some(format!("/api/local/subtitle?t={token}&s={n}").into()),
            ),
        ]));
    }
    Ok(format!("[{}]", links.join(",")))
}

/// jellyfinMetadata: Jellyfin has read the file already.
fn told_by_jellyfin(file: &FileRow) -> Result<String, Left> {
    let tracks = |json: Option<&str>, kind: &str| -> Result<Vec<String>, Left> {
        let mut tracks = Vec::new();
        for track in list(json)? {
            let given = |name: &str| track.get(name).filter(|v| !v.is_null()).cloned();
            let (index, codec) = (track.get("index").cloned(), track.get("codec").cloned());
            let (language, title) = (given("language"), given("title"));
            tracks.push(track_json(index, codec, kind.into(), language, title));
        }
        Ok(tracks)
    };
    let duration = match file.duration {
        Sql::Null => Some("0".into()),
        Sql::Integer(n) => Some(n.to_string()),
        Sql::Real(n) => number_json(n),
        _ => None,
    };
    Ok(metadata_json(
        &duration.ok_or("odd_value")?,
        &file.video.as_deref().unwrap_or("").into(),
        &tracks(file.audio.as_deref(), "audio")?,
        &tracks(file.subtitles.as_deref(), "subtitle")?,
    ))
}

/// `{...metadata, external}`.
fn with_external(metadata: &str, external: &str) -> String {
    let open = metadata.strip_suffix('}').unwrap_or(metadata);
    format!("{open},\"external\":{external}}}")
}

/// `parseInt(text, 10)`, when that is a track's number.
fn track_number(text: &str) -> Option<u32> {
    let text = js_trim(text);
    let text = text.strip_prefix('+').unwrap_or(text);
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let is_zero = |text: &str| {
        let zeros = text.bytes().take_while(|b| *b == b'0').count();
        zeros > 0 && !text.as_bytes().get(zeros).is_some_and(u8::is_ascii_digit)
    };
    if text.strip_prefix('-').is_some_and(is_zero) {
        return Some(0);
    }
    let number = text[..digits].parse().ok();
    number.filter(|n| *n <= TRACK_MAX)
}

/// OpenSubtitles' own hash of a file: its size and its first and last 64 KB as numbers, added up.
fn movie_hash(size: u64, head: &[u8], tail: &[u8]) -> String {
    let words = head
        .as_chunks::<8>()
        .0
        .iter()
        .chain(tail.as_chunks::<8>().0);
    let sum = words.fold(size, |sum, word| {
        sum.wrapping_add(u64::from_le_bytes(*word))
    });
    format!("{sum:016x}")
}

/// The number after the slash of a Content-Range.
fn size_in(headers: &HeaderMap) -> Option<u64> {
    let range = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    let (_, size) = range.trim_ascii_end().rsplit_once('/')?;
    let is_number = !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit());
    is_number.then(|| size.parse().ok()).flatten()
}

/// `bytes=<from>-<to>` of a file, read; None when that is not what came. With it the file's size.
async fn piece_of(got: Option<Got>) -> Option<(u64, Bytes)> {
    let got = got.filter(|got| got.status == StatusCode::PARTIAL_CONTENT)?;
    let size = size_in(&got.headers)?;
    let bytes = Limited::new(got.body, 2 * PIECE).collect().await.ok()?;
    Some((size, bytes.to_bytes()))
}

// ── the tables ──────────────────────────────────────────────────────────────────

fn stored(conn: &Connection, key: &str) -> Result<Option<String>, Left> {
    let sql = "SELECT vtt FROM subtitle_files WHERE key = ?1";
    match cells(conn, sql, key)? {
        Some([vtt]) => text(vtt),
        None => Ok(None),
    }
}

/// What a viewer has set for the sites.
#[derive(Default)]
struct Own {
    account: Option<Account>,
    open_subtitles: Option<String>,
    subdl: Option<String>,
}

fn own_of(conn: &Connection, user: i64, secret: &Secret) -> Result<Own, Left> {
    let sql = "SELECT openSubtitlesUsername, openSubtitlesPasswordEnc, openSubtitlesApiKeyEnc, \
               subdlApiKeyEnc FROM users WHERE id = ?1";
    let Some([username, password, open_subtitles, subdl]) = cells(conn, sql, user)? else {
        return Ok(Own::default());
    };
    let filled = |cell: Sql| Ok::<_, Left>(text(cell)?.filter(|t| !t.is_empty()));
    let opened = |cell: Sql| {
        let key = filled(cell)?;
        let key = key.and_then(|key| crate::crypto::decrypt(&secret.encryption_key(), &key));
        Ok::<_, Left>(key.filter(|key| !key.is_empty()))
    };
    let account = filled(username)?.zip(filled(password)?);
    Ok(Own {
        account: account.map(|(username, password)| Account { username, password }),
        open_subtitles: opened(open_subtitles)?,
        subdl: opened(subdl)?,
    })
}

// ── the requests ────────────────────────────────────────────────────────────────

/// Whether a request is one of the two that need only a stream token. `media` may still leave it.
pub fn is_media(method: &Method, path: &str) -> bool {
    *method == Method::GET && (path == INFO || path == TRACK)
}

/// The three a signed-in viewer asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Search,
    Download,
    Kept,
}

impl Asked {
    pub fn read(method: &Method, path: &str) -> Option<Asked> {
        Some(match (method.as_str(), path) {
            ("GET", SEARCH) => Asked::Search,
            ("GET", DOWNLOAD) => Asked::Download,
            ("POST", KEPT) => Asked::Kept,
            _ => return None,
        })
    }

    /// Whether it comes in a form read here. Asked before the body is read; `answer` asks again.
    pub fn is_read_here(self, headers: &HeaderMap) -> bool {
        let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
        let has_odd = [header::TRANSFER_ENCODING, header::CONTENT_ENCODING]
            .iter()
            .any(|name| headers.contains_key(name));
        let length = text(header::CONTENT_LENGTH).map_or(Some(0), |n| n.parse::<usize>().ok());
        let is_right = if self == Asked::Kept {
            let kind = text(header::CONTENT_TYPE).unwrap_or("");
            let kind = kind.split(';').next().unwrap_or("").trim();
            kind.eq_ignore_ascii_case("application/json")
                && length.is_some_and(|n| (1..=MAX_KEPT_BODY).contains(&n))
        } else {
            length == Some(0)
        };
        is_right && !has_odd && is_plain(headers)
    }
}

/// hapi cuts ranges by itself, and reads conditions its own way.
fn is_plain(headers: &HeaderMap) -> bool {
    !headers.contains_key(header::RANGE)
        && !headers.contains_key(header::IF_RANGE)
        && hapi_bytes::is_readable(headers)
}

/// What the two routes for players are answered with.
pub struct MediaCtx<'a> {
    /// As for a file of the library (front.rs `library_answer`).
    pub files: local_files::Ctx<'a>,
    /// Setting `homeNetworkStreams`.
    pub home_network: bool,
}

/// What the three for viewers are answered with.
pub struct Ctx<'a> {
    pub request: api::Asked<'a>,
    /// As the client sent them.
    pub path: &'a str,
    pub query: Option<&'a str>,
    /// Security::client_ip.
    pub ip: &'a str,
    pub agent: Option<&'a str>,
    /// The stamp as this viewer's answers carry it (`Stamp::for_viewer`).
    pub stamp: &'a api::Stamp,
    /// The stamp's `upstream`.
    pub facts: &'a Facts,
    pub config: &'a Config,
    /// Setting `homeNetworkStreams`.
    pub home_network: bool,
    pub secret: &'a Secret,
    pub tokens: &'a StreamTokens,
    pub server_keys: ServerKeys,
    /// The account's number, and channel_list::viewer_label.
    pub user: i64,
    pub viewer: &'a str,
}

/// The entry of a request's stream token, and the event to record when it may not be used.
fn entry_of(
    token: Option<&str>,
    tokens: &StreamTokens,
    (path, ip, agent): (&str, &str, Option<&str>),
) -> Result<(Option<Arc<Entry>>, Option<Event>), Left> {
    // A text no token has is none in Node either.
    let Some(token) = token.and_then(Token::parse) else {
        return Ok((None, None));
    };
    match tokens.resolve(&token, ip, now_ms()) {
        Known::Entry(entry) => Ok((Some(entry), None)),
        // Nobody else can know it then: none is playing (subtitles.ts says nothing of it).
        Known::Unknown if tokens.nobody_else() => Ok((None, None)),
        Known::Unknown => Err("token"),
        refused => Ok((None, refusal(&refused, path, ip, agent))),
    }
}

enum Playing {
    Jellyfin(FileRow),
    File(FileRow),
    Remote(Remote),
    /// No file to look into.
    None,
}

/// What an answer for a viewer is, before it is sent.
type Json = (StatusCode, String);

fn refused(status: StatusCode, message: &str) -> Json {
    (status, api::error(message))
}

fn failed(message: &str) -> Json {
    let json = api::object(&[
        ("success", Some(false.into())),
        ("error", Some(message.into())),
    ]);
    (StatusCode::INTERNAL_SERVER_ERROR, json)
}

/// A search's question, on its own way.
struct Question {
    key: String,
    wanted: Wanted,
    open_subtitles: Option<String>,
    subdl: Option<String>,
    /// Jellyfin's item, when one of its files plays.
    item: Option<String>,
    config: Config,
    rules: Arc<Rules>,
}

pub struct Subtitles {
    database: PathBuf,
    /// A connection of its own, one request at a time; waiting for it takes no thread.
    conn: Arc<tokio::sync::Mutex<Option<Connection>>>,
    library: Arc<Library>,
    prober: Prober,
    search: Search,
    /// This process's environment lets Node connect as this does.
    is_direct: bool,
    rules: RulesCache,
    probed: Kept<String>,
    hashes: Kept<Option<String>>,
    searched: Kept<Arc<Vec<Found>>>,
    /// Subtitles the database did not take.
    unstored: Kept<String>,
    /// Files that were none, by id.
    refused: Kept<()>,
    tracks_wanted: Shared<Result<String, Failure>>,
    hashes_wanted: Shared<Result<Option<String>, Left>>,
    searches_wanted: Shared<Arc<Vec<Found>>>,
    files_wanted: Shared<Result<String, Json>>,
}

impl Subtitles {
    pub fn new(database: PathBuf, library: Arc<Library>) -> Arc<Subtitles> {
        let films = Upstream::new(Arc::default(), media_probe::LIMITS);
        let sites = Upstream::new(Arc::default(), subtitle_search::LIMITS);
        let provider = Arc::new(Provider(films));
        let prober = Prober::new(provider, Programs::default(), Bounds::default());
        let is_direct = upstream::environment_is_direct();
        Self::with(database, library, prober, Search::new(sites), is_direct)
    }

    fn with(
        database: PathBuf,
        library: Arc<Library>,
        prober: Prober,
        search: Search,
        is_direct: bool,
    ) -> Arc<Subtitles> {
        Arc::new(Subtitles {
            database,
            conn: Arc::default(),
            library,
            prober,
            search,
            is_direct,
            rules: RulesCache::new(),
            probed: Kept::new(PROBED_FOR, PROBED),
            hashes: Kept::new(PROBED_FOR, HASHES),
            searched: Kept::new(SEARCHED_FOR, SEARCHED),
            unstored: Kept::new(PROBED_FOR, UNSTORED),
            refused: Kept::new(REFUSED_FOR, HASHES),
            tracks_wanted: Shared::default(),
            hashes_wanted: Shared::default(),
            searches_wanted: Shared::default(),
            files_wanted: Shared::default(),
        })
    }

    /// Runs `work` on the connection. It goes on when the app hangs up.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, Left> + Send + 'static,
    ) -> Result<T, Left> {
        let turn = timeout(TURN, self.conn.clone().lock_owned()).await;
        let mut held = turn.map_err(|_| "busy")?;
        let path = self.database.clone();
        let done = tokio::task::spawn_blocking(move || {
            if held.is_none() {
                let conn = crate::db::open(&path).map_err(|_| "database")?;
                // A few rows a request.
                conn.execute_batch("PRAGMA cache_size=-2048")
                    .map_err(|_| "database")?;
                *held = Some(conn);
            }
            let done = work((*held).as_mut().ok_or("database")?);
            if matches!(done, Err("database")) {
                *held = None; // opened again the next time
            }
            done
        });
        done.await.map_err(|_| "failed")?
    }

    fn takes(&self, facts: &Facts) -> Result<(), Left> {
        if self.is_direct && facts.direct {
            Ok(())
        } else {
            Err("proxy")
        }
    }

    // ── what is inside a film ──

    async fn playing(&self, resource: &str, ctx: &MediaCtx<'_>) -> Result<Playing, Left> {
        if resource.starts_with("local:") {
            let row = match local_id(resource)? {
                Some(id) => self.run(move |conn| FileRow::of(conn, id)).await?,
                None => None,
            };
            return Ok(match row {
                None => Playing::None,
                Some(row) if row.is_jellyfins() => Playing::Jellyfin(row),
                Some(row) => {
                    // It is there, and may be read; the disk is awake after this.
                    let open = self.library.open(row.place.clone(), &row.name()).await;
                    open.map_or(Playing::None, |_| Playing::File(row))
                }
            });
        }
        let remote = Remote::of(resource, ctx.files.facts, ctx.home_network)?;
        let Some(remote) = remote else {
            return Ok(Playing::None);
        };
        self.takes(ctx.files.facts)?;
        Ok(Playing::Remote(remote))
    }

    /// The file's length and tracks; one look at it, however many wait.
    async fn tracks(&self, key: &str, source: Source) -> Result<String, Failure> {
        if let Some(known) = self.probed.get(key) {
            return Ok(known);
        }
        let look = async {
            if let Some(known) = self.probed.get(key) {
                return Ok(known);
            }
            let found = self.prober.probe(source).await?;
            self.probed.put(key, found.clone(), found.len());
            Ok(found)
        };
        self.tracks_wanted.run(key, look).await
    }

    /// The answer to a request `is_media` knows; it writes its own access line. Err: why it is left to
    /// Node.
    pub async fn media(&self, ctx: &MediaCtx<'_>) -> Result<Answered, Left> {
        let started = Instant::now();
        let files = &ctx.files;
        let headers = files.request.headers;
        let has_body = headers.contains_key(header::TRANSFER_ENCODING)
            || headers
                .get(header::CONTENT_LENGTH)
                .is_some_and(|v| v.as_bytes() != b"0");
        if has_body || files.query.is_some_and(|q| q.contains("__proto__")) {
            return Err("shape");
        }
        if !is_plain(headers) {
            return Err("headers");
        }
        // `v` can make an answer one that is kept (httpCaching.ts).
        let [token, track, version] = values(files.query, ["t", "track", "v"])?;
        if version.is_some() {
            return Err("shape");
        }
        let about = (files.path, files.ip, files.agent);
        let (entry, event) = entry_of(token.as_deref(), files.tokens, about)?;
        let token = token.unwrap_or_default();
        let response = if files.path == INFO {
            let (status, json) = self.info(ctx, entry.as_deref(), &token).await?;
            api::answer(&files.request, files.stamp, status, json)
        } else {
            self.track(ctx, entry.as_deref(), track.as_deref(), &token)
                .await?
        };
        Ok(Answered {
            response: logged(files, started, response),
            event,
        })
    }

    async fn info(
        &self,
        ctx: &MediaCtx<'_>,
        entry: Option<&Entry>,
        token: &str,
    ) -> Result<Json, Left> {
        let Some(entry) = entry else {
            return Ok(refused(StatusCode::UNAUTHORIZED, "Unauthorized"));
        };
        let resource = &*entry.resource;
        let mut beside = None;
        let probed = match self.playing(resource, ctx).await? {
            Playing::None => {
                let message = "This stream has no file to probe";
                return Ok(refused(StatusCode::BAD_REQUEST, message));
            }
            Playing::Jellyfin(file) => {
                beside = Some(external(file.sidecars.as_deref(), token)?);
                Ok(told_by_jellyfin(&file)?)
            }
            Playing::File(file) => {
                beside = Some(external(file.sidecars.as_deref(), token)?);
                let source = file.source(&self.library).ok_or("odd_value")?;
                self.tracks(resource, source).await
            }
            Playing::Remote(remote) if remote.is_playlist() => Err(Failure::Failed),
            Playing::Remote(remote) => self.tracks(resource, Source::Provider(remote)).await,
        };
        let status = match probed {
            Ok(found) => {
                let json = beside.map_or(found.clone(), |beside| with_external(&found, &beside));
                return Ok((StatusCode::OK, json));
            }
            Err(Failure::Node(why)) => return Err(why),
            Err(Failure::Failed) => StatusCode::INTERNAL_SERVER_ERROR,
            Err(Failure::Busy) => StatusCode::SERVICE_UNAVAILABLE,
        };
        Ok(refused(status, "Probe failed"))
    }

    async fn track(
        &self,
        ctx: &MediaCtx<'_>,
        entry: Option<&Entry>,
        track: Option<&str>,
        token: &str,
    ) -> Result<Response<crate::body::Body>, Left> {
        let files = &ctx.files;
        let say = |status, message| text_answer(files, status, message);
        let Some(entry) = entry else {
            return say(StatusCode::UNAUTHORIZED, "Unauthorized").await;
        };
        let Some(track) = track else {
            return say(StatusCode::BAD_REQUEST, "Missing params").await;
        };
        let Some(track) = track_number(track) else {
            return say(StatusCode::BAD_REQUEST, "Bad track").await;
        };
        let source = match self.playing(&entry.resource, ctx).await? {
            Playing::None => {
                return say(StatusCode::BAD_REQUEST, "This stream has no file").await;
            }
            Playing::Jellyfin(file) => {
                let Some(path) = Ids::of(&file.rel).map(|ids| ids.subtitle(track)) else {
                    return say(StatusCode::BAD_REQUEST, "Bad track").await;
                };
                self.takes(files.facts)?;
                let asked = self.search.open_jellyfin(files.config, &path, None);
                let got = timeout(JELLYFIN_TRACK_LIMIT, asked).await.ok().flatten();
                let Some(got) = got else {
                    return say(StatusCode::BAD_GATEWAY, "Jellyfin is not reachable").await;
                };
                let is_packed = got.headers.contains_key(header::CONTENT_ENCODING);
                if !got.status.is_success() || is_packed {
                    let message = "Jellyfin could not send this subtitle";
                    return say(StatusCode::BAD_GATEWAY, message).await;
                }
                let body = got.body.boxed_unsync();
                let leash = Leash::new(body, JELLYFIN_TRACK_LIMIT, media_probe::IDLE);
                return vtt_stream(files, leash.boxed_unsync()).await;
            }
            Playing::File(file) => file.source(&self.library).ok_or("odd_value")?,
            Playing::Remote(remote) if remote.is_playlist() => {
                return say(StatusCode::INTERNAL_SERVER_ERROR, "Failed").await;
            }
            Playing::Remote(remote) => Source::Provider(remote),
        };
        let whose = Whose {
            stream: token.into(),
            viewer: entry.user.to_string(),
        };
        match self.prober.convert(source, track, whose).await {
            Ok(written) => vtt_stream(files, written).await,
            Err(Failure::Node(why)) => Err(why),
            Err(Failure::Busy) => say(StatusCode::SERVICE_UNAVAILABLE, "Failed").await,
            Err(Failure::Failed) => say(StatusCode::INTERNAL_SERVER_ERROR, "Failed").await,
        }
    }

    // ── for a viewer ──

    /// The answer to one of these requests; its access line is the caller's. `body` is read by then
    /// (`Asked::is_read_here`). Err: why it is left to Node, with nothing written and no download asked
    /// for.
    pub async fn answer(
        self: &Arc<Self>,
        asked: Asked,
        body: &Bytes,
        ctx: &Ctx<'_>,
    ) -> Result<Answered, Left> {
        let is_odd = ctx.query.is_some_and(|q| q.contains("__proto__"));
        if is_odd || !asked.is_read_here(ctx.request.headers) {
            return Err("shape");
        }
        let mut event = None;
        let (status, json) = match asked {
            Asked::Search => self.search(ctx, &mut event).await?,
            Asked::Kept => self.keep(ctx, body, &mut event).await?,
            Asked::Download => match self.download(ctx).await? {
                Err(json) => json,
                Ok(vtt) => {
                    let mut headers = HeaderMap::new();
                    let kind = HeaderValue::from_static("text/vtt; charset=utf-8");
                    headers.insert(header::CONTENT_TYPE, kind);
                    let made = Made {
                        status: StatusCode::OK,
                        fixed: false,
                        headers,
                        payload: Payload::Bytes(vtt.into()),
                    };
                    let response = hapi_bytes::send(&ctx.request, Some(ctx.stamp), made).await?;
                    return Ok(Answered { response, event });
                }
            },
        };
        let response = api::answer(&ctx.request, Some(ctx.stamp), status, json);
        Ok(Answered { response, event })
    }

    /// The hash of the file playing, or none (a playlist, a server that gives no pieces of a file).
    async fn hash_of(
        &self,
        resource: &str,
        file: Option<&FileRow>,
        ctx: &Ctx<'_>,
    ) -> Result<Option<String>, Left> {
        let address = resource.to_ascii_lowercase();
        if address.is_empty() || address.ends_with(".m3u8") || address.contains(".m3u8?") {
            return Ok(None);
        }
        if let Some(known) = self.hashes.get(resource) {
            return Ok(known);
        }
        let work = async {
            if let Some(known) = self.hashes.get(resource) {
                return Ok(known);
            }
            let hash = match file {
                Some(file) if file.is_jellyfins() => match film_path(&file.rel) {
                    Some(path) => self.hash_in_jellyfin(ctx.config, &path).await,
                    None => None,
                },
                Some(file) => self.hash_on_disk(file).await,
                None => match Remote::of(resource, ctx.facts, ctx.home_network)? {
                    Some(remote) => self.hash_at_provider(&remote).await?,
                    None => None,
                },
            };
            // Also one marked missing (`file` is None then): it may be back.
            if hash.is_some() || !resource.starts_with("local:") {
                let size = hash.as_ref().map_or(0, String::len);
                self.hashes.put(resource, hash.clone(), size);
            }
            Ok(hash)
        };
        self.hashes_wanted.run(resource, work).await
    }

    async fn hash_at_provider(&self, remote: &Remote) -> Result<Option<String>, Left> {
        let Some((size, head)) = self.piece_at_provider(remote, first_piece()).await? else {
            return Ok(None);
        };
        let Some(last) = last_piece(size) else {
            return Ok(None);
        };
        let tail = self.piece_at_provider(remote, last).await?;
        Ok(tail.and_then(|(_, tail)| hash_from(size, &head, &tail)))
    }

    async fn piece_at_provider(
        &self,
        remote: &Remote,
        range: String,
    ) -> Result<Option<(u64, Bytes)>, Left> {
        let range = HeaderValue::from_str(&range).map_err(|_| "headers")?;
        let read = async {
            match self.prober.provider.open(remote, &range).await {
                Ok(got) => Ok(piece_of(Some(got)).await),
                Err(Lost::Gone) => Ok(None),
                Err(Lost::Node(why)) => Err(why),
            }
        };
        timeout(PIECE_LIMIT, read).await.unwrap_or(Ok(None))
    }

    async fn hash_in_jellyfin(&self, config: &Config, path: &str) -> Option<String> {
        let first = self.piece_in_jellyfin(config, path, first_piece());
        let (size, head) = first.await?;
        let last = self.piece_in_jellyfin(config, path, last_piece(size)?);
        let (_, tail) = last.await?;
        hash_from(size, &head, &tail)
    }

    async fn piece_in_jellyfin(
        &self,
        config: &Config,
        path: &str,
        range: String,
    ) -> Option<(u64, Bytes)> {
        let read = async {
            let got = self.search.open_jellyfin(config, path, Some(&range)).await;
            piece_of(got).await
        };
        timeout(PIECE_LIMIT, read).await.ok().flatten()
    }

    async fn hash_on_disk(&self, file: &FileRow) -> Option<String> {
        let (size, head) = self.piece_on_disk(file, false).await?;
        let (_, tail) = self.piece_on_disk(file, true).await?;
        hash_from(size, &head, &tail)
    }

    async fn piece_on_disk(&self, file: &FileRow, is_last: bool) -> Option<(u64, Bytes)> {
        let what = file.name();
        let open = self.library.open(file.place.clone(), &what).await?;
        let size = open.length;
        last_piece(size)?; // long enough
        let from = if is_last { size - PIECE as u64 } else { 0 };
        let body = self.library.send(open, from, PIECE as u64, |_| {}).ok()?;
        Some((size, body.collect().await.ok()?.to_bytes()))
    }

    async fn search(
        self: &Arc<Self>,
        ctx: &Ctx<'_>,
        event: &mut Option<Event>,
    ) -> Result<Json, Left> {
        let names = ["t", "title", "year", "season", "episode", "lang", "v"];
        let [token, title, year, season, episode, language, version] = values(ctx.query, names)?;
        if version.is_some() {
            return Err("shape");
        }
        let about = (ctx.path, ctx.ip, ctx.agent);
        let (entry, noted) = entry_of(token.as_deref(), ctx.tokens, about)?;
        *event = noted;
        let bad = |message| Ok(refused(StatusCode::BAD_REQUEST, message));
        let title = title.unwrap_or_default();
        if title.is_empty() || title.encode_utf16().count() > 200 {
            return bad("Missing or too long title");
        }
        let is_number =
            |n: &String| (1..=4).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit());
        if ![&year, &season, &episode]
            .into_iter()
            .flatten()
            .all(is_number)
        {
            return bad("Invalid number");
        }
        if !language.as_deref().is_none_or(is_language) {
            return bad("Invalid language");
        }
        self.takes(ctx.facts)?;
        let words = ctx.stamp.title_words.as_ref().ok_or("no_stamp")?;
        let rules = self.rules.get(words.as_ref());

        let kept_language = language.as_deref().unwrap_or("en").to_ascii_lowercase();
        let (user, secret, playing) = (ctx.user, ctx.secret.clone(), entry.clone());
        let of = kept_language.clone();
        let read = self.run(move |conn| {
            let own = own_of(conn, user, &secret)?;
            let Some(entry) = playing else {
                return Ok((own, None, Vec::new()));
            };
            let file = match local_id(&entry.resource)? {
                Some(id) => FileRow::of(conn, id)?,
                None => None,
            };
            let active = active_profile(conn).ok_or("database")?.unwrap_or(0);
            let chosen = match Item::of(&entry, active) {
                Some(item) => choices(conn, &item, &of).unwrap_or_default(),
                None => Vec::new(),
            };
            Ok((own, file, chosen))
        });
        let (own, file, chosen) = read.await?;
        let open_subtitles = ctx.server_keys.open_subtitles.or_own(own.open_subtitles)?;
        let subdl = ctx.server_keys.subdl.or_own(own.subdl)?;
        let hash = match &entry {
            Some(entry) => self.hash_of(&entry.resource, file.as_ref(), ctx).await?,
            None => None,
        };
        let item = file.filter(FileRow::is_jellyfins);
        let item = item.and_then(|file| Ids::of(&file.rel).map(|ids| ids.item.to_string()));

        let sources = format!("{}+{}", open_subtitles.is_some(), subdl.is_some());
        let key = json!([
            js_trim(&title).to_lowercase(),
            &year,
            &season,
            &episode,
            &language,
            &hash,
            &item,
            sources
        ]);
        let number = |n: Option<String>| n.and_then(|n| n.parse().ok());
        let question = Question {
            key: key.to_string(),
            wanted: Wanted {
                title: rules.strip_release_noise(&title),
                year,
                season: number(season),
                episode: number(episode),
                language,
                hash,
            },
            open_subtitles,
            subdl,
            item,
            config: ctx.config.clone(),
            rules,
        };
        let me = self.clone();
        let found = tokio::spawn(async move { me.ask_sites(question).await });
        let Ok(found) = found.await else {
            return Ok(failed("Subtitle search failed."));
        };
        let mut found = found.to_vec();
        if self.search.is_down(now_ms()) {
            // The sort is stable: the order stays otherwise.
            found.sort_by_key(|f| f.source == "opensubtitles");
        }
        let found = with_choices(found, &chosen, &kept_language);
        let found: Vec<String> = found.iter().map(Found::json).collect();
        let json = format!("{{\"success\":true,\"results\":[{}]}}", found.join(","));
        Ok((StatusCode::OK, json))
    }

    /// Every site at once; what they found is kept for a day, but not that they found nothing.
    async fn ask_sites(&self, question: Question) -> Arc<Vec<Found>> {
        if let Some(known) = self.searched.get(&question.key) {
            return known;
        }
        let work = self.ask_sites_now(&question);
        self.searches_wanted.run(&question.key, work).await
    }

    async fn ask_sites_now(&self, question: &Question) -> Arc<Vec<Found>> {
        if let Some(known) = self.searched.get(&question.key) {
            return known;
        }
        let (search, wanted) = (&self.search, &question.wanted);
        let in_jellyfin = async {
            match &question.item {
                Some(item) => search.in_jellyfin(wanted, &question.config, item).await,
                None => Vec::new(),
            }
        };
        let (open_subtitles, subdl, gestdown, jellyfin) = tokio::join!(
            search.in_open_subtitles(wanted, question.open_subtitles.as_deref()),
            search.in_subdl(wanted, question.subdl.as_deref()),
            search.in_gestdown(wanted, &question.rules),
            in_jellyfin,
        );
        // How many each gave: shows at once whether a key works.
        let given = |has_key: bool, found: &[Found]| {
            if has_key {
                json!(found.len())
            } else {
                json!("no key")
            }
        };
        crate::log(json!({
            "event": "subtitle_search",
            "opensubtitles": given(question.open_subtitles.is_some(), &open_subtitles),
            "subdl": given(question.subdl.is_some(), &subdl),
            "gestdown": gestdown.len(),
            "jellyfin": jellyfin.len(),
        }));
        let mut all = [jellyfin, open_subtitles, subdl, gestdown].concat();
        // Made for this very file first, wherever they come from.
        all.sort_by_key(|f| f.is_exact != Some(true));
        let all = Arc::new(all);
        if !all.is_empty() {
            let size = all.iter().map(Found::size).sum();
            self.searched.put(&question.key, all.clone(), size);
        }
        all
    }

    async fn download(self: &Arc<Self>, ctx: &Ctx<'_>) -> Result<Result<String, Json>, Left> {
        let [id, file] = values(ctx.query, ["id", "fileId"])?;
        let file = file.filter(|f| !f.is_empty());
        let key = id.or_else(|| file.map(|file| format!("os:{file}")));
        let key = key.unwrap_or_default();
        let Some(id) = Id::of(&key) else {
            let message = "Missing or invalid subtitle id";
            return Ok(Err(refused(StatusCode::BAD_REQUEST, message)));
        };
        let (user, secret, of) = (ctx.user, ctx.secret.clone(), key.clone());
        let read = self.run(move |conn| match stored(conn, &of)? {
            Some(vtt) => Ok(Err(vtt)),
            None => Ok(Ok(own_of(conn, user, &secret)?)),
        });
        let own = match read.await? {
            Err(vtt) => return Ok(Ok(vtt)),
            Ok(own) => own,
        };
        self.takes(ctx.facts)?;
        let keys = &ctx.server_keys;
        let with = With {
            key: match id {
                Id::OpenSubtitles(_) => keys.open_subtitles.or_own(own.open_subtitles)?,
                Id::Subdl(_) => keys.subdl.or_own(own.subdl)?,
                Id::Gestdown(_) | Id::Jellyfin(_) => None,
            },
            login: own.account.map(|account| (user, account)),
            secret: ctx.secret.clone(),
            config: ctx.config.clone(),
        };
        let me = self.clone();
        let fetched = tokio::spawn(async move { me.fetch(key, with).await }).await;
        Ok(fetched.unwrap_or_else(|_| Err(failed("Subtitle download failed."))))
    }

    /// A subtitle from its site, stored as WebVTT: each is downloaded once.
    async fn fetch(&self, key: String, with: With) -> Result<String, Json> {
        let work = self.fetch_now(&key, with);
        self.files_wanted.run(&key, work).await
    }

    async fn fetch_now(&self, key: &str, with: With) -> Result<String, Json> {
        const NONE: &str = "That file is not a subtitle";
        let bad = |message| Err(refused(StatusCode::BAD_GATEWAY, message));
        let broken = || Err(failed("Subtitle download failed."));
        if self.refused.get(key).is_some() {
            return bad(NONE);
        }
        let of = key.to_string();
        match self.run(move |conn| stored(conn, &of)).await {
            Ok(Some(vtt)) => return Ok(vtt),
            Ok(None) => {}
            // It may be there: a download is not spent on it.
            Err(_) => return broken(),
        }
        if let Some(vtt) = self.unstored.get(key) {
            self.store(key, &vtt).await;
            return Ok(vtt);
        }
        let fetched = match Id::of(key) {
            Some(id) => self.search.download(id, &with).await,
            None => Fetched::Nothing,
        };
        let text = match fetched {
            Fetched::Text(text) if !js_trim(&text).is_empty() => text,
            Fetched::Text(_) | Fetched::Nothing => return bad("Subtitle download failed"),
            Fetched::NoLink => return bad("Failed to resolve subtitle download link"),
            Fetched::Broken => return broken(),
        };
        let vtt = tokio::task::spawn_blocking(move || to_vtt(&text)).await;
        let Some(vtt) = vtt.ok().flatten() else {
            self.refused.put(key, (), 0);
            return bad(NONE);
        };
        self.store(key, &vtt).await;
        Ok(vtt)
    }

    /// Keeps a subtitle in the database; in memory while that does not take it.
    async fn store(&self, key: &str, vtt: &str) {
        let (of, text) = (key.to_string(), vtt.to_string());
        let put = self.run(move |conn| {
            let now = sequelize_date(now_ms());
            let sql = "INSERT INTO subtitle_files (key, vtt, createdAt, updatedAt) \
                       VALUES (?1, ?2, ?3, ?3) \
                       ON CONFLICT (key) DO UPDATE SET vtt = excluded.vtt, updatedAt = excluded.updatedAt";
            conn.execute(sql, params![of, text, now])
                .map_err(|_| "database")
        });
        match put.await {
            Ok(_) => self.unstored.forget(key),
            Err(why) => {
                crate::log(json!({ "event": "subtitle_not_stored", "error": why }));
                self.unstored.put(key, vtt.into(), vtt.len());
            }
        }
    }

    async fn keep(
        &self,
        ctx: &Ctx<'_>,
        body: &Bytes,
        event: &mut Option<Event>,
    ) -> Result<Json, Left> {
        if body.len() > MAX_KEPT_BODY {
            return Err("shape");
        }
        let given = std::str::from_utf8(body).map_err(|_| "shape")?;
        let given = restringify(given).ok_or("shape")?;
        // hapi refuses it anywhere, however it was spelt.
        if given.contains("__proto__") {
            return Err("shape");
        }
        let given = JsObject::from_js(&given).ok_or("shape")?;
        let written = |name: &str| given.get(name).filter(|v| *v != "null");
        let string = |raw: &str| serde_json::from_str::<String>(raw).ok();
        let bad = |message| Ok(refused(StatusCode::BAD_REQUEST, message));

        let key = written("id").and_then(string).unwrap_or_default();
        if Id::of(&key).is_none() {
            return bad("Invalid subtitle id");
        }
        let language = match written("lang") {
            None => "en".into(),
            // A list of one is that one in JavaScript.
            Some(raw) if raw.starts_with(['[', '{']) => return Err("shape"),
            Some(raw) => string(raw).unwrap_or_default(),
        };
        if !is_language(&language) {
            return bad("Invalid language");
        }
        let delay = number_of(Some(written("delayMs").unwrap_or("0"))).ok_or("shape")?;
        if !delay.is_finite() || delay.abs() > 60_000.0 {
            return bad("Invalid delay");
        }

        let [token] = values(ctx.query, ["t"])?;
        let about = (ctx.path, ctx.ip, ctx.agent);
        let (entry, noted) = entry_of(token.as_deref(), ctx.tokens, about)?;
        *event = noted;
        let Some(entry) = entry else {
            return bad("Not playing anything");
        };
        // Only the viewer the stream was opened for: a choice changes the order for everyone.
        if *entry.user != *ctx.viewer {
            *event = Some(Event {
                kind: "forbidden".into(),
                ip: ctx.ip.into(),
                user_id: Some(ctx.user).filter(|user| *user != 0),
                path: Some(ctx.path.into()),
                detail: Some("subtitle kept for another viewer's stream".into()),
                user_agent: ctx.agent.map(String::from),
            });
            return Ok(refused(StatusCode::FORBIDDEN, "Forbidden"));
        }
        let label = given.get("label").and_then(string);
        let label = label.map_or(Some(None), |label| clean_label(&label));
        let label = label.ok_or("odd_value")?;
        let (user, language) = (ctx.user, language.to_ascii_lowercase());
        let kept = self.run(move |conn| {
            let wrong = |_| "database";
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate);
            let tx = tx.map_err(wrong)?;
            let active = active_profile(&tx).ok_or("database")?.unwrap_or(0);
            let Some(item) = Item::of(&entry, active) else {
                return Ok(Err((StatusCode::BAD_REQUEST, "Not a movie or an episode")));
            };
            // Only a file this server served, and stored: it is real, and it loads.
            if stored(&tx, &key)?.is_none() {
                return Ok(Err((StatusCode::NOT_FOUND, "Subtitle not downloaded here")));
            }
            let choice = (key.as_str(), js_round(delay) as i64, label);
            let now = sequelize_date(now_ms());
            keep(&tx, &item, user, &language, choice, &now).map_err(wrong)?;
            tx.commit().map_err(wrong)?;
            Ok(Ok(()))
        });
        Ok(match kept.await? {
            Ok(()) => (StatusCode::OK, r#"{"success":true}"#.into()),
            Err((status, message)) => refused(status, message),
        })
    }
}

/// `/^[a-z]{2,3}(-[a-z]{2})?$/i`.
fn is_language(text: &str) -> bool {
    let (language, country) = match text.split_once('-') {
        Some((language, country)) => (language, Some(country)),
        None => (text, None),
    };
    let is_letters = |text: &str| text.bytes().all(|b| b.is_ascii_alphabetic());
    matches!(language.len(), 2 | 3)
        && is_letters(language)
        && country.is_none_or(|c| c.len() == 2 && is_letters(c))
}

fn first_piece() -> String {
    format!("bytes=0-{}", PIECE - 1)
}

/// None: the file is too short for a hash.
fn last_piece(size: u64) -> Option<String> {
    let is_long = size >= 2 * PIECE as u64;
    is_long.then(|| format!("bytes={}-{}", size - PIECE as u64, size - 1))
}

fn hash_from(size: u64, head: &[u8], tail: &[u8]) -> Option<String> {
    let is_whole = head.len() == PIECE && tail.len() == PIECE;
    is_whole.then(|| movie_hash(size, head, tail))
}

/// WebVTT as it is made. Unlike hapi, never packed (hapi_bytes.rs).
async fn vtt_stream(
    ctx: &local_files::Ctx<'_>,
    body: crate::body::Body,
) -> Result<Response<crate::body::Body>, Left> {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/vtt"));
    let made = Made {
        status: StatusCode::OK,
        fixed: false,
        headers,
        payload: Payload::Stream(body),
    };
    hapi_bytes::send(&ctx.request, ctx.stamp, made).await
}

/// The answer with its access line, written when it has been sent (as stream_relay.rs `logged`).
fn logged(
    ctx: &local_files::Ctx<'_>,
    started: Instant,
    response: Response<crate::body::Body>,
) -> Response<crate::body::Body> {
    let status = response.status().as_u16();
    let query = logged_query(ctx.query);
    let start = format!("{}: GET {}{query} -->", ctx.ip, ctx.path);
    let log = ctx.access_log.clone();
    hapi_bytes::told(response, false, move |end| {
        log.line(match end {
            End::Whole => format!("{start} {status} ({} ms)", started.elapsed().as_millis()),
            End::Broken => format!("{start} 500 [aborted]"),
            End::Left => format!("{start} 499"),
        });
    })
}

#[cfg(test)]
#[path = "subtitles_tests.rs"]
mod tests;
