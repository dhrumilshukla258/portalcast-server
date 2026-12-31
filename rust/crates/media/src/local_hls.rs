//! What My Library needs ffmpeg for (src/routes/library/stream.ts, src/content/library/remux.ts): the
//! browser fallback, `/api/local/hls/index.m3u8` and `/api/local/hls/seg.ts` (the video is copied, cut on
//! the file's own keyframes, only the sound is made AAC), and the styled subtitles (`ass`, `ssa`) of
//! `/api/local/subtitle`, which ffmpeg turns into WebVTT. Pictures are scaled in picture_sizes.rs.
//! rust/tests/cases/leftovers.json is recorded from Node (gen-leftovers.ts).
//!
//! - **ffmpeg and ffprobe get a path local_files.rs opened by its rules** (`OpenFile::path`: inside the
//!   library's folder, links followed, an ordinary file), and numbers this code formats. Nothing of a request
//!   goes into an argument but a segment's number, which picks one of the list. They may read files and
//!   write to the pipe, nothing else (`-protocol_whitelist file,pipe`), and get none of this server's
//!   environment.
//! - **Few at once**: `SEGMENT_PLACES` segments in all, one per link (a token), `TURNS` readings of keyframes
//!   and of subtitles, and all of them within the places every ffmpeg of the program shares (ffmpeg_slots.rs,
//!   viewers before the readings). One that waits longer than `turn` for a place is answered 503 (Node starts
//!   them all).
//! - **A segment is read to its end before it is answered** (ffmpeg copies the video: that takes moments),
//!   into memory, piece by piece as ffmpeg gave it: at most `segment_max` for one and `buffer_total` for all
//!   (a segment that finds none left is answered 503). So ffmpeg's place is free when ffmpeg ends, however
//!   slowly the app takes the bytes, and a segment is sent only when ffmpeg ended well: one that failed or is
//!   empty is answered 500, and only a whole one gets `max-age=3600`. A segment longer than that (few
//!   keyframes) is sent as it comes once the memory is full, with its places held, and for no cache.
//! - **A program ends when nobody waits for it**: its answer is dropped (the app left), or has been taken by
//!   nobody for `idle`; at its limit; and a reading of keyframes when nobody has asked for it for `read_idle`
//!   (a player asks again every 5 s, for some minutes).
//! - **Only checked formats are opened**: `-format_whitelist` (media_probe.rs `FORMATS`): a playlist that is named
//!   `film.mkv` is not followed to other files.
//! - **Keyframes** are read once for a file and kept on its row (`Store` hands them to the writer of titles),
//!   a few of them also here for a short while. They are streamed through, not collected: only the times are
//!   kept, at most `KEYFRAMES_MAX`.
//!
//! Without a `Store` (the titles are Node's to write) a file whose keyframes are not on its row yet is left to Node,
//! which reads and stores them.
//!
//! Where it differs from Node on purpose: a segment's turn is waited for only so long (503), a segment
//! waits for the keyframes `segment_wait` (then 503 "Preparing", as for the playlist), and no program
//! outlives its limit.

use crate::body::{Body, BoxError};
use crate::ffmpeg_slots::{Held, shared};
use crate::hapi_bytes::{self, Made, Payload};
use crate::local_files::{
    Ctx, Left, Library, OpenFile, Place, cells, js_number, text, text_answer,
};
use crate::media_probe::{ENVIRONMENT, FORMATS, Leash, Programs};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Frame;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use portalcast_base::query::values;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::path::Path;
use std::pin::{Pin, pin};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader, ReadBuf};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::{sleep, timeout};

/// remux.ts TARGET_SEGMENT.
const TARGET_SEGMENT: f64 = 6.0;
/// At once: readings of keyframes, and subtitles.
pub const TURNS: usize = 2;
/// Segments at once, in all.
pub const SEGMENT_PLACES: usize = 4;
/// Most links that wait for their segment, or have one.
const LINKS_MAX: usize = 4096;
/// A piece of what ffmpeg wrote.
const PIECE: usize = 64 * 1024;
/// ffprobe's own output limit in Node (maxBuffer).
const READ_BYTES: u64 = 256 * 1024 * 1024;
/// A film has a keyframe every few seconds; this is days of film.
const KEYFRAMES_MAX: usize = 500_000;
/// Readings of keyframes kept apart from the rows, and how many files' keyframes are kept here.
const JOBS_MAX: usize = 64;
const KEPT_MAX: usize = 32;
const ROUTE_LIST: &str = "/api/local/hls/index.m3u8";
const CANNOT: &str = "This file cannot be prepared for the browser";

type Polled = Poll<Option<Result<Frame<Bytes>, BoxError>>>;

/// What the writer of titles is told when a file's keyframes were read: `{file, size, times}`
/// (title_side.rs `/titles/keyframes`). Not waited for.
pub type Store = Arc<dyn Fn(Value) + Send + Sync>;

/// How long and how much.
#[derive(Clone, Copy)]
pub struct Bounds {
    /// A place among those running.
    pub turn: Duration,
    /// For the playlist: remux.ts waits 25 s, then asks the player to come back.
    pub playlist_wait: Duration,
    pub segment_wait: Duration,
    /// ffprobe's own limit in Node: 10 minutes.
    pub read_limit: Duration,
    pub read_idle: Duration,
    /// How often a reading looks whether it is still asked for.
    pub read_look: Duration,
    pub segment_limit: Duration,
    pub subtitle_limit: Duration,
    /// An app that takes nothing from an answer for this long has gone.
    pub idle: Duration,
    /// One segment, in bytes: ffmpeg's output is read into memory.
    pub segment_max: usize,
    /// All segments together.
    pub buffer_total: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Bounds {
            turn: Duration::from_secs(20),
            playlist_wait: Duration::from_secs(25),
            segment_wait: Duration::from_secs(60),
            read_limit: Duration::from_secs(10 * 60),
            read_idle: Duration::from_secs(2 * 60),
            read_look: Duration::from_secs(5),
            segment_limit: Duration::from_secs(5 * 60),
            subtitle_limit: Duration::from_secs(2 * 60),
            idle: Duration::from_secs(60),
            segment_max: 96 * 1024 * 1024,
            buffer_total: 192 * 1024 * 1024,
        }
    }
}

/// A reading of one file's keyframes, begun by the first who asked.
struct Job {
    /// None: still reading. Some(None): there are none, or it failed.
    done: watch::Receiver<Option<Option<Arc<Vec<f64>>>>>,
    /// When it was last asked for.
    asked: Mutex<Instant>,
}

struct Kept {
    file: i64,
    size: i64,
    times: Arc<Vec<f64>>,
}

/// What a wait for keyframes came to.
#[derive(Debug, PartialEq)]
enum Got {
    /// None: they cannot be read.
    Ready(Option<Arc<Vec<f64>>>),
    /// Not yet.
    Later,
}

/// The programs and what they may do (see the top).
pub struct Tools {
    programs: Programs,
    segments: Arc<Semaphore>,
    subtitles: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    /// Memory for segments, in KiB.
    buffer: Arc<Semaphore>,
    links: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
    jobs: Mutex<HashMap<i64, Arc<Job>>>,
    kept: Mutex<Vec<Kept>>,
    store: Option<Store>,
    bounds: Bounds,
}

/// A library file as a request names it.
pub struct File {
    pub id: i64,
    /// Where the rules of local_files.rs let it be; None: nowhere.
    pub place: Option<Place>,
    /// For the log.
    pub name: String,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A program as it is started: nobody hears its errors, it gets nothing of this server's environment, and
/// it ends when it is dropped. The caller says where its output goes.
pub(crate) fn command(program: &[OsString], arguments: &[OsString]) -> Option<Command> {
    let (name, first) = program.split_first()?;
    let mut command = Command::new(name);
    command
        .args(first)
        .args(arguments)
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for name in ENVIRONMENT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    Some(command)
}

fn words(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

// ── what Node computes ──────────────────────────────────────────────────────────

/// `Math.round`: halves go up.
fn js_round(x: f64) -> f64 {
    let below = x.floor();
    if x - below >= 0.5 { below + 1.0 } else { below }
}

/// `x.toFixed(3)`: from the exact value, halves go up (Rust's own rounding goes to the even one).
pub fn to_fixed(x: f64) -> String {
    let sign = if x < 0.0 { "-" } else { "" };
    // More digits than the value has that matter: the fourth is the one after the exact value's third.
    let exact = format!("{:.60}", x.abs());
    let (whole, fraction) = exact.split_once('.').unwrap_or((&exact, "000"));
    let digits: u128 = format!("{whole}{}", fraction.get(..3).unwrap_or("000"))
        .parse()
        .unwrap_or(0);
    let next = fraction.as_bytes().get(3);
    let digits = digits + u128::from(next.is_some_and(|digit| *digit >= b'5'));
    format!("{sign}{}.{:03}", digits / 1000, digits % 1000)
}

/// One line of ffprobe's `pts_time,flags`: the time of a keyframe.
fn keyframe_of(line: &str) -> Option<f64> {
    let mut parts = line.split(',');
    let (pts, flags) = (parts.next()?, parts.next()?);
    if !flags.contains('K') {
        return None;
    }
    let pts = pts.trim();
    let time = if pts.is_empty() {
        0.0
    } else {
        pts.parse::<f64>().ok()?
    };
    time.is_finite().then(|| js_round(time * 1000.0) / 1000.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub duration: f64,
}

/// remux.ts segmentsFor: segments of about 6 s, each starting on a keyframe.
pub fn segments_for(keyframes: &[f64], total: f64) -> Vec<Segment> {
    let mut starts: Vec<f64> = Vec::new();
    let mut last = f64::NEG_INFINITY;
    for &keyframe in keyframes {
        if keyframe - last >= TARGET_SEGMENT || starts.is_empty() {
            starts.push(if starts.is_empty() { 0.0 } else { keyframe });
            last = if starts.len() == 1 { 0.0 } else { keyframe };
        }
    }
    let ends = starts.iter().skip(1).copied().chain(Some(total));
    let pairs = starts.iter().zip(ends);
    pairs
        .map(|(&start, end)| Segment {
            start,
            duration: (end - start).max(0.1),
        })
        .collect()
}

/// remux.ts playlistFor.
pub fn playlist_for(segments: &[Segment], token: &str) -> String {
    let longest = segments.iter().map(|s| s.duration);
    let target = longest.fold(f64::NEG_INFINITY, f64::max).ceil();
    let mut lines = vec![
        "#EXTM3U".to_string(),
        "#EXT-X-VERSION:3".into(),
        format!("#EXT-X-TARGETDURATION:{target}"),
        "#EXT-X-MEDIA-SEQUENCE:0".into(),
        "#EXT-X-PLAYLIST-TYPE:VOD".into(),
    ];
    for (i, segment) in segments.iter().enumerate() {
        lines.push(format!("#EXTINF:{},", to_fixed(segment.duration)));
        lines.push(format!("seg.ts?t={token}&i={i}"));
    }
    lines.push("#EXT-X-ENDLIST".into());
    lines.push(String::new());
    lines.join("\n")
}

/// remux.ts segmentProcess, as arguments: one segment as MPEG-TS, the video copied, the sound AAC stereo.
/// `audio`: the stream number of the track played.
fn segment_arguments(path: &Path, segment: &Segment, audio: Option<u64>) -> Vec<OsString> {
    let start = to_fixed(segment.start);
    let mut arguments = words(&[
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "file,pipe",
        "-format_whitelist",
        FORMATS,
    ]);
    arguments.extend(words(&["-ss", &start, "-i"]));
    arguments.push(path.as_os_str().to_os_string());
    arguments.extend(words(&["-t", &to_fixed(segment.duration)]));
    arguments.extend(words(&["-map", "0:v:0"]));
    if let Some(track) = audio {
        arguments.extend(words(&["-map", &format!("0:{track}")]));
    }
    arguments.extend(words(&["-c:v", "copy"]));
    if audio.is_some() {
        arguments.extend(words(&["-c:a", "aac", "-ac", "2", "-b:a", "192k"]));
    }
    arguments.extend(words(&["-sn", "-dn", "-output_ts_offset", &start]));
    arguments.extend(words(&["-muxdelay", "0", "-f", "mpegts", "pipe:1"]));
    arguments
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// remux.ts defaultAudio: the track marked default, else the first.
fn audio_of(tracks: &[Value]) -> Result<Option<u64>, Left> {
    if !tracks.iter().all(Value::is_object) {
        return Err("odd_value");
    }
    let chosen = tracks.iter().find(|t| is_truthy(&t["default"]));
    let Some(track) = chosen.or(tracks.first()) else {
        return Ok(None);
    };
    track["index"].as_u64().map(Some).ok_or("odd_value")
}

/// The cells of a `media_files` row that these routes read.
struct Row {
    size: i64,
    duration: Option<f64>,
    audio: Vec<Value>,
    keyframes: Option<Vec<f64>>,
}

fn read_row(conn: &Connection, id: i64) -> Result<Option<Row>, Left> {
    let sql = "SELECT size, duration, audioTracks, keyframes FROM media_files WHERE id = ?1";
    let Some([size, duration, audio, keyframes]) = cells(conn, sql, id)? else {
        return Ok(None);
    };
    let size = match size {
        Sql::Integer(n) => n,
        Sql::Real(n) if n.fract() == 0.0 && n.abs() < 9e15 => n as i64,
        _ => return Err("odd_value"),
    };
    let duration = match duration {
        Sql::Null => None,
        Sql::Integer(n) => Some(n as f64),
        Sql::Real(n) => Some(n),
        _ => return Err("odd_value"),
    };
    let json = |cell: Sql| -> Result<Value, Left> {
        match text(cell)? {
            Some(json) => serde_json::from_str(&json).map_err(|_| "odd_value"),
            None => Ok(Value::Null),
        }
    };
    let audio = match json(audio)? {
        Value::Null => Vec::new(),
        Value::Array(list) => list,
        _ => return Err("odd_value"),
    };
    let keyframes = match json(keyframes)? {
        Value::Null => None,
        Value::Array(list) if list.is_empty() => None,
        Value::Array(list) => {
            let times: Option<Vec<f64>> = list.iter().map(Value::as_f64).collect();
            Some(times.ok_or("odd_value")?)
        }
        _ => return Err("odd_value"),
    };
    Ok(Some(Row {
        size,
        duration,
        audio,
        keyframes,
    }))
}

/// A time as JavaScript writes it into JSON.
fn js_value(time: f64) -> Value {
    if time.fract() == 0.0 && time.abs() < 1e15 {
        json!(time as i64)
    } else {
        json!(time)
    }
}

// ── answers ─────────────────────────────────────────────────────────────────────

/// A short text, as hapi sends one, with the headers it has besides.
async fn said(
    ctx: &Ctx<'_>,
    status: StatusCode,
    text: &'static str,
    retry: Option<&'static str>,
) -> Result<Response<Body>, Left> {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    if let Some(seconds) = retry {
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static(seconds));
    }
    let made = Made {
        status,
        fixed: true,
        headers,
        payload: Payload::Bytes(Bytes::from_static(text.as_bytes())),
    };
    hapi_bytes::send(&ctx.request, ctx.stamp, made).await
}

/// 415: nothing here can be played in a browser (a file of Jellyfin's, a missing one, keyframes that cannot be read).
pub async fn cannot_prepare(ctx: &Ctx<'_>) -> Result<Response<Body>, Left> {
    text_answer(ctx, StatusCode::UNSUPPORTED_MEDIA_TYPE, CANNOT).await
}

async fn preparing(ctx: &Ctx<'_>) -> Result<Response<Body>, Left> {
    said(ctx, StatusCode::SERVICE_UNAVAILABLE, "Preparing", Some("5")).await
}

/// Why a segment was not made.
enum Cut {
    /// No memory left for it now.
    Busy,
    Failed,
}

/// A segment's place among those of its link. Dropped, it is free for the next.
struct Link {
    links: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
    token: String,
    sem: Arc<Semaphore>,
    permit: Option<OwnedSemaphorePermit>,
}

impl Drop for Link {
    fn drop(&mut self) {
        drop(self.permit.take());
        let mut links = locked(&self.links);
        // The map's and this one's: nobody else waits.
        if Arc::strong_count(&self.sem) <= 2 {
            links.remove(&self.token);
        }
    }
}

/// What a segment came to.
enum Out {
    Whole(Whole),
    Live(Box<Live>),
}

/// A whole segment as ffmpeg gave it, piece by piece. Its memory is counted until the last piece is taken.
struct Whole {
    len: u64,
    pieces: VecDeque<Bytes>,
    grant: Option<OwnedSemaphorePermit>,
}

fn next_piece(
    pieces: &mut VecDeque<Bytes>,
    grant: &mut Option<OwnedSemaphorePermit>,
) -> Option<Bytes> {
    let piece = pieces.pop_front()?;
    if pieces.is_empty() {
        drop(grant.take());
    }
    Some(piece)
}

impl hyper::body::Body for Whole {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Polled {
        let me = self.get_mut();
        let piece = next_piece(&mut me.pieces, &mut me.grant);
        Poll::Ready(piece.map(|bytes| Ok(Frame::data(bytes))))
    }
}

/// A segment too long to keep: what was kept, then what ffmpeg writes now. Holds its places until it ends. A
/// failure of ffmpeg at the end breaks the answer off.
struct Live {
    pieces: VecDeque<Bytes>,
    grant: Option<OwnedSemaphorePermit>,
    stdout: ChildStdout,
    child: Child,
    piece: Vec<u8>,
    _keep: Box<dyn Send>,
}

impl hyper::body::Body for Live {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Polled {
        let me = self.get_mut();
        if let Some(bytes) = next_piece(&mut me.pieces, &mut me.grant) {
            return Poll::Ready(Some(Ok(Frame::data(bytes))));
        }
        let mut piece = ReadBuf::new(&mut me.piece);
        let read = ready!(Pin::new(&mut me.stdout).poll_read(cx, &mut piece));
        Poll::Ready(match read {
            Err(error) => Some(Err(error.into())),
            // The end of what it writes comes before its status: waited for, or a failure
            // could end the answer as a whole segment.
            Ok(()) if piece.filled().is_empty() => match ready!(pin!(me.child.wait()).poll(cx)) {
                Ok(status) if status.success() => None,
                _ => Some(Err("ffmpeg ended badly".into())),
            },
            Ok(()) => Some(Ok(Frame::data(Bytes::copy_from_slice(piece.filled())))),
        })
    }
}

/// What a program writes, as it writes it. Dropped, it ends the program, and gives back its place.
struct Output {
    stdout: ChildStdout,
    piece: Vec<u8>,
    _child: Child,
    _keep: Box<dyn Send>,
}

impl hyper::body::Body for Output {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Polled {
        let me = self.get_mut();
        let mut piece = ReadBuf::new(&mut me.piece);
        let read = ready!(Pin::new(&mut me.stdout).poll_read(cx, &mut piece));
        Poll::Ready(match read {
            Err(error) => Some(Err(error.into())),
            Ok(()) if piece.filled().is_empty() => None,
            Ok(()) => Some(Ok(Frame::data(Bytes::copy_from_slice(piece.filled())))),
        })
    }
}

impl Tools {
    pub fn new(programs: Programs, store: Option<Store>) -> Tools {
        Tools::with(programs, store, Bounds::default())
    }

    pub fn with(programs: Programs, store: Option<Store>, bounds: Bounds) -> Tools {
        Tools {
            programs,
            segments: Arc::new(Semaphore::new(SEGMENT_PLACES)),
            subtitles: Arc::new(Semaphore::new(TURNS)),
            reads: Arc::new(Semaphore::new(TURNS)),
            buffer: Arc::new(Semaphore::new(bounds.buffer_total / 1024)),
            links: Arc::default(),
            jobs: Mutex::default(),
            kept: Mutex::default(),
            store,
            bounds,
        }
    }

    /// The answer to `/api/local/hls/index.m3u8` or `/api/local/hls/seg.ts` for a file of the library.
    /// `touch`: "Now watching", told for a segment that is sent.
    pub async fn answer(
        self: &Arc<Self>,
        library: &Arc<Library>,
        ctx: &Ctx<'_>,
        file: File,
        touch: impl FnOnce(),
    ) -> Result<Response<Body>, Left> {
        let [token, index] = values(ctx.query, ["t", "i"])?;
        let is_list = ctx.path == ROUTE_LIST;
        let Some(open) = library.open(file.place, &file.name).await else {
            return cannot_prepare(ctx).await;
        };
        let id = file.id;
        let row = library.read(move |conn| read_row(conn, id)).await?;
        let Some(row) = row else {
            return cannot_prepare(ctx).await;
        };
        if self.store.is_none() && row.keyframes.is_none() {
            return Err("ffmpeg");
        }
        let wait = if is_list {
            self.bounds.playlist_wait
        } else {
            self.bounds.segment_wait
        };
        let stored = row.keyframes.clone();
        let got = self.keyframes(id, row.size, stored, &open.path, wait).await;
        let times = match got {
            Got::Later => return preparing(ctx).await,
            Got::Ready(times) => times,
        };
        let total = |times: &[f64]| {
            row.duration
                .unwrap_or_else(|| times.last().copied().unwrap_or(0.0) + TARGET_SEGMENT)
        };
        if is_list {
            let Some(times) = times else {
                return cannot_prepare(ctx).await;
            };
            let segments = segments_for(&times, total(&times));
            let list = playlist_for(&segments, &token.unwrap_or_default());
            let mut headers = HeaderMap::new();
            let kind = HeaderValue::from_static("application/vnd.apple.mpegurl");
            headers.insert(header::CONTENT_TYPE, kind);
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            let made = Made {
                status: StatusCode::OK,
                fixed: false,
                headers,
                payload: Payload::Bytes(list.into()),
            };
            return hapi_bytes::send(&ctx.request, ctx.stamp, made).await;
        }
        let segments = times.map_or_else(Vec::new, |t| segments_for(&t, total(&t)));
        let number = match index {
            Some(index) => js_number(&index)?,
            None => f64::NAN,
        };
        let is_whole = number >= 0.0 && number.fract() == 0.0;
        let segment = is_whole.then(|| segments.get(number as usize)).flatten();
        let Some(segment) = segment else {
            return text_answer(ctx, StatusCode::NOT_FOUND, "No such segment").await;
        };
        touch();
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
        let kept = HeaderValue::from_static("private, max-age=3600");
        if *ctx.request.method == Method::HEAD {
            let made = Made {
                status: StatusCode::OK,
                fixed: true,
                headers,
                payload: Payload::Bytes(Bytes::new()),
            };
            return hapi_bytes::send(&ctx.request, ctx.stamp, made).await;
        }
        let arguments = segment_arguments(&open.path, segment, audio_of(&row.audio)?);
        let busy = || said(ctx, StatusCode::SERVICE_UNAVAILABLE, "Busy", Some("2"));
        let places = self.places(&token.unwrap_or_default()).await;
        let Some((shared_place, place, link)) = places else {
            return busy().await;
        };
        // All held while ffmpeg runs, also by an answer that goes out as it writes.
        let keep: Box<dyn Send> = Box::new((shared_place, place, link, open));
        let made = match self.segment(&arguments, keep).await {
            Ok(made) => made,
            Err(Cut::Busy) => return busy().await,
            Err(Cut::Failed) => {
                let text = "Could not prepare the segment";
                return text_answer(ctx, StatusCode::INTERNAL_SERVER_ERROR, text).await;
            }
        };
        let body = match made {
            Out::Whole(whole) => {
                headers.insert(header::CACHE_CONTROL, kept);
                headers.insert(header::CONTENT_LENGTH, HeaderValue::from(whole.len));
                whole.boxed_unsync()
            }
            // Too long to keep: sent as ffmpeg writes it, and not for a cache.
            Out::Live(live) => live.boxed_unsync(),
        };
        let limit = self.bounds.segment_limit;
        let body = Leash::new(body, limit, self.bounds.idle);
        let made = Made {
            status: StatusCode::OK,
            fixed: false,
            headers,
            payload: Payload::Stream(body.boxed_unsync()),
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }

    /// `/api/local/subtitle` for a file of format `ass` or `ssa`: WebVTT as ffmpeg writes it. `open`: the
    /// subtitle file, opened by the rules of local_files.rs.
    pub async fn subtitle(
        self: &Arc<Self>,
        ctx: &Ctx<'_>,
        open: OpenFile,
    ) -> Result<Response<Body>, Left> {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/vtt"));
        if *ctx.request.method == Method::HEAD {
            let made = Made {
                status: StatusCode::OK,
                fixed: true,
                headers,
                payload: Payload::Bytes(Bytes::new()),
            };
            return hapi_bytes::send(&ctx.request, ctx.stamp, made).await;
        }
        let mut arguments = words(&["-nostdin", "-v", "error", "-protocol_whitelist"]);
        arguments.extend(words(&[
            "file,pipe",
            "-f",
            "ass",
            "-format_whitelist",
            "ass",
            "-i",
        ]));
        arguments.push(open.path.as_os_str().to_os_string());
        arguments.extend(words(&["-f", "webvtt", "pipe:1"]));
        let places = async {
            let turn = self.turn(&self.subtitles).await?;
            Some((turn, shared().viewer(self.bounds.turn).await?))
        };
        let places = timeout(self.bounds.turn, places).await.ok().flatten();
        let Some((turn, shared)) = places else {
            return said(ctx, StatusCode::SERVICE_UNAVAILABLE, "Busy", Some("2")).await;
        };
        let limit = self.bounds.subtitle_limit;
        let Some(body) = self.run(&arguments, (turn, shared, open), limit) else {
            return text_answer(ctx, StatusCode::NOT_FOUND, "Subtitle not readable").await;
        };
        let made = Made {
            status: StatusCode::OK,
            fixed: false,
            headers,
            payload: Payload::Stream(body),
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }

    /// What a segment of this link needs to run, all of it within `turn`: one at a time for a link, so that one
    /// that waits for its link holds no place of the others.
    async fn places(&self, token: &str) -> Option<(Held, OwnedSemaphorePermit, Link)> {
        let places = async {
            let link = self.link(token).await?;
            let place = self.turn(&self.segments).await?;
            Some((shared().viewer(self.bounds.turn).await?, place, link))
        };
        timeout(self.bounds.turn, places).await.ok().flatten()
    }

    async fn turn(&self, of: &Arc<Semaphore>) -> Option<OwnedSemaphorePermit> {
        let turn = timeout(self.bounds.turn, of.clone().acquire_owned()).await;
        turn.ok()?.ok()
    }

    /// The one place a link has: a player's next segment waits for the one before.
    async fn link(&self, token: &str) -> Option<Link> {
        let sem = {
            let mut links = locked(&self.links);
            if !links.contains_key(token) && links.len() >= LINKS_MAX {
                return None;
            }
            links
                .entry(token.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(1)))
                .clone()
        };
        let mut link = Link {
            links: self.links.clone(),
            token: token.to_string(),
            sem,
            permit: None,
        };
        let turn = timeout(self.bounds.turn, link.sem.clone().acquire_owned()).await;
        link.permit = Some(turn.ok()?.ok()?);
        Some(link)
    }

    /// One segment, as ffmpeg wrote it: whole, when it ended well within `segment_max` and the memory for
    /// segments; else, as soon as that is full, what there is and the rest as it comes (`keep` is held until
    /// then). Busy: not even a first piece found room.
    async fn segment(&self, arguments: &[OsString], keep: Box<dyn Send>) -> Result<Out, Cut> {
        let mut command = command(&self.programs.convert, arguments).ok_or(Cut::Failed)?;
        command.stdout(Stdio::piped());
        let mut child = command.spawn().map_err(|_| Cut::Failed)?;
        let mut stdout = child.stdout.take().ok_or(Cut::Failed)?;
        let work = async move {
            let mut pieces: VecDeque<Bytes> = VecDeque::new();
            let (mut total, mut grant) = (0, None::<OwnedSemaphorePermit>);
            let mut piece = vec![0; PIECE];
            loop {
                let read = stdout.read(&mut piece).await.map_err(|_| Cut::Failed)?;
                if read == 0 {
                    break;
                }
                let bytes = Bytes::copy_from_slice(&piece[..read]);
                let more = u32::try_from(read.div_ceil(1024)).map_err(|_| Cut::Failed)?;
                let is_full = total + read > self.bounds.segment_max;
                let room = (!is_full)
                    .then(|| self.buffer.clone().try_acquire_many_owned(more).ok())
                    .flatten();
                let Some(room) = room else {
                    if pieces.is_empty() && !is_full {
                        return Err(Cut::Busy);
                    }
                    pieces.push_back(bytes);
                    return Ok(Out::Live(Box::new(Live {
                        pieces,
                        grant,
                        stdout,
                        child,
                        piece,
                        _keep: keep,
                    })));
                };
                match &mut grant {
                    Some(grant) => grant.merge(room),
                    None => grant = Some(room),
                }
                total += read;
                pieces.push_back(bytes);
            }
            let status = child.wait().await.map_err(|_| Cut::Failed)?;
            if !status.success() || pieces.is_empty() {
                return Err(Cut::Failed);
            }
            // ffmpeg has ended: its places are free, however slowly the app takes the bytes.
            drop(keep);
            Ok(Out::Whole(Whole {
                len: total as u64,
                pieces,
                grant,
            }))
        };
        // At its limit the child is dropped with the future, and ends.
        timeout(self.bounds.segment_limit, work)
            .await
            .map_err(|_| Cut::Failed)?
    }

    /// Starts ffmpeg; what it writes is the body, which ends with the program, at `limit`, and when nobody takes it.
    fn run(
        &self,
        arguments: &[OsString],
        keep: impl Send + 'static,
        limit: Duration,
    ) -> Option<Body> {
        let mut command = command(&self.programs.convert, arguments)?;
        command.stdout(Stdio::piped());
        let mut child = command.spawn().ok()?;
        let stdout = child.stdout.take()?;
        let output = Output {
            stdout,
            piece: vec![0; 16 * 1024],
            _child: child,
            _keep: Box::new(keep),
        };
        let body = Leash::new(output.boxed_unsync(), limit, self.bounds.idle);
        Some(body.boxed_unsync())
    }

    // ── keyframes ───────────────────────────────────────────────────────────────

    fn kept_of(&self, file: i64, size: i64) -> Option<Arc<Vec<f64>>> {
        let kept = locked(&self.kept);
        let found = kept.iter().find(|k| k.file == file && k.size == size);
        found.map(|k| k.times.clone())
    }

    fn remember(&self, file: i64, size: i64, times: Arc<Vec<f64>>) {
        let mut kept = locked(&self.kept);
        kept.retain(|k| k.file != file);
        if kept.len() >= KEPT_MAX {
            kept.remove(0);
        }
        kept.push(Kept { file, size, times });
    }

    /// remux.ts keyframesFor, waited for `wait` at most. The reading goes on without those who wait, for as
    /// long as anyone asks for it.
    async fn keyframes(
        self: &Arc<Self>,
        file: i64,
        size: i64,
        stored: Option<Vec<f64>>,
        path: &Path,
        wait: Duration,
    ) -> Got {
        if let Some(stored) = stored {
            return Got::Ready(Some(Arc::new(stored)));
        }
        if let Some(kept) = self.kept_of(file, size) {
            return Got::Ready(Some(kept));
        }
        let job = self.job(file, size, path);
        *locked(&job.asked) = Instant::now();
        let mut done = job.done.clone();
        match timeout(wait, done.wait_for(Option::is_some)).await {
            Ok(Ok(done)) => Got::Ready((*done).clone().flatten()),
            Ok(Err(_)) => Got::Ready(None),
            Err(_) => Got::Later,
        }
    }

    fn job(self: &Arc<Self>, file: i64, size: i64, path: &Path) -> Arc<Job> {
        let mut jobs = locked(&self.jobs);
        if let Some(job) = jobs.get(&file) {
            return job.clone();
        }
        let (sender, done) = watch::channel(None);
        let job = Arc::new(Job {
            done,
            asked: Mutex::new(Instant::now()),
        });
        if jobs.len() >= JOBS_MAX {
            // Too many files being read: this one is not.
            let _ = sender.send(Some(None));
            return job;
        }
        jobs.insert(file, job.clone());
        let (me, path, watched) = (self.clone(), path.to_path_buf(), job.clone());
        tokio::spawn(async move {
            let found = me.read_times(&path, &watched).await.map(Arc::new);
            if let Some(times) = &found {
                me.remember(file, size, times.clone());
                let times: Vec<Value> = times.iter().map(|t| js_value(*t)).collect();
                if let Some(store) = &me.store {
                    store(json!({ "file": file, "size": size, "times": times }));
                }
            }
            locked(&me.jobs).remove(&file);
            let _ = sender.send(Some(found));
        });
        job
    }

    /// ffprobe's keyframes of the file's first video stream, in order. None: there are none, or it failed, or
    /// nobody asks for them any more.
    async fn read_times(&self, path: &Path, job: &Job) -> Option<Vec<f64>> {
        let work = async {
            let _turn = self.reads.clone().acquire_owned().await.ok()?;
            let _shared = shared().background(self.bounds.read_limit).await?;
            let mut arguments = words(&["-v", "error", "-protocol_whitelist", "file"]);
            arguments.extend(words(&["-format_whitelist", FORMATS]));
            arguments.extend(words(&["-select_streams", "v:0", "-show_entries"]));
            arguments.extend(words(&["packet=pts_time,flags", "-of", "csv=p=0"]));
            arguments.push(path.as_os_str().to_os_string());
            let mut command = command(&self.programs.probe, &arguments)?;
            command.stdout(Stdio::piped());
            let mut child = command.spawn().ok()?;
            let stdout = child.stdout.take()?;
            let mut lines = BufReader::new(stdout.take(READ_BYTES)).lines();
            let mut times: Vec<f64> = Vec::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(time) = keyframe_of(&line) {
                    if times.len() >= KEYFRAMES_MAX {
                        return None;
                    }
                    times.push(time);
                }
            }
            if !child.wait().await.ok()?.success() {
                return None;
            }
            times.sort_by(f64::total_cmp);
            (!times.is_empty()).then_some(times)
        };
        let nobody_asks = async {
            loop {
                sleep(self.bounds.read_look).await;
                if locked(&job.asked).elapsed() >= self.bounds.read_idle {
                    return;
                }
            }
        };
        tokio::select! {
            found = timeout(self.bounds.read_limit, work) => found.ok().flatten(),
            () = nobody_asks => None,
        }
    }
}

#[cfg(test)]
#[path = "local_hls_tests.rs"]
mod tests;
