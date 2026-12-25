//! What is inside a video file, and its subtitle tracks as WebVTT (src/routes/streaming/subtitles.ts,
//! finalAddress.ts): ffprobe and ffmpeg, and what they are let read.
//!
//! - **They never get an address that is not ours.** ffmpeg opens whatever it is given, and whatever that
//!   names, past every check here. So each run gets a listener of its own on this machine, and an address
//!   there with a random word, both gone when the run ends. Behind it is one file: the provider's, asked
//!   for through upstream.rs with every hop checked, or one of the library, opened by the rules of
//!   local_files.rs for every read.
//! - **A file cannot make them open another.** They may speak HTTP to that address only, and read only
//!   `FORMATS`: no playlist, no list of files. What begins as a playlist is not passed on at all.
//! - **One connection to the provider for each run.** ffmpeg opens the next before it closes the last;
//!   here the last one ends first. When the provider refuses the next, ffmpeg reads on from the last, which
//!   is asked for again from where it was (`Takeover`). Where the address leads is remembered, so a run
//!   asks once for it; Node asked once more, before.
//! - **They end** when nobody waits any more (the future or the body is dropped), at `PROBE_LIMIT` and
//!   `CONVERT_LIMIT`, and when an app has stopped reading (`Leash`). At most `PROBES` and `CONVERSIONS` run
//!   at once, and for one stream and one viewer fewer: a new one ends their oldest.
//! - They get none of this server's environment, and what they say of errors goes nowhere: it may hold an
//!   address.

use crate::body::{self, Body, BoxError};
use crate::local_files::{Left, Library, Place};
use crate::settings::{js_string, js_trim};
use crate::stream_relay::{PLAYER, VIDEO, is_packed};
use crate::upstream::{Ask, Facts, Failed, Got, Limits, Reach, Upstream};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Frame;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use portalcast_net::outcome::truthy;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use url::Url;

const PROBES: usize = 3;
const CONVERSIONS: usize = 6;
/// Of those, for one stream and for one viewer.
const FOR_A_STREAM: usize = 2;
const FOR_A_VIEWER: usize = 4;
/// How long a run waits for its place.
const TURN: Duration = Duration::from_secs(10);
/// As Node gives ffprobe; here the way to the file is in it.
const PROBE_LIMIT: Duration = Duration::from_secs(15);
/// A track is read as fast as its film arrives. A provider may send that no faster than it plays.
const CONVERT_LIMIT: Duration = Duration::from_secs(4 * 60 * 60);
/// How long an answer waits for a track's first words: then it is known whether there are any.
const FIRST_WORDS: Duration = Duration::from_secs(15);
/// An app that takes nothing for this long has gone.
pub const IDLE: Duration = Duration::from_secs(5 * 60);
/// The waits before a refused read is tried again: a provider may take a moment to see that the
/// connection before has ended.
const AGAIN: [Duration; 2] = [Duration::from_millis(200), Duration::from_millis(800)];
/// The most ffprobe may say (execFile's own limit).
const SAID_MAX: usize = 1024 * 1024;
const REDIRECTS: usize = 21;
/// Connections of one run at once: the one that ends, and the next.
const CONNECTIONS: usize = 8;

/// ffmpeg's names for the containers films come in, and for the text an AVI holds as a file of its own:
/// avidec.c gives that to srt or ass, which read nothing but it.
pub const FORMATS: &str = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,mpegts,mpeg,mpegvideo,m4v,avi,flv,asf,ogg,rm,nut,wtv,mxf,h264,hevc,srt,ass";
/// What a program gets of this server's environment.
pub const ENVIRONMENT: [&str; 3] = ["PATH", "LD_LIBRARY_PATH", "SystemRoot"];

/// For films read here, not by the app. A connection is kept only for the read that comes at once: a
/// provider counts it.
pub const LIMITS: Limits = Limits {
    per_host: 16,
    total: 32,
    idle_per_host: 1,
    idle_for: Duration::from_secs(3),
    connect: Duration::from_secs(10),
    first_byte: Duration::from_secs(15),
    silent: Duration::from_secs(60),
    ..VIDEO
};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ── the provider's file ─────────────────────────────────────────────────────────

/// A film at the provider. No Debug: the address holds the account.
#[derive(Clone)]
pub struct Remote {
    url: Url,
    facts: Arc<Facts>,
    /// Setting `homeNetworkStreams`.
    home_network: bool,
}

impl Remote {
    /// None: what a token stands for is no http address. Err: Node reads it better.
    pub fn of(resource: &str, facts: &Facts, home_network: bool) -> Result<Option<Remote>, Left> {
        let Ok(mut url) = Url::parse(resource) else {
            return Ok(None);
        };
        if !matches!(url.scheme(), "http" | "https") {
            return Ok(None);
        }
        if crate::upstream::has_account(&url) && !crate::rust_switch::is_on() {
            return Err("account");
        }
        url.set_fragment(None);
        Ok(Some(Remote {
            url,
            facts: Arc::new(facts.clone()),
            home_network,
        }))
    }

    /// By its name. A playlist has no file to look into.
    pub fn is_playlist(&self) -> bool {
        self.url.path().to_ascii_lowercase().ends_with(".m3u8")
    }
}

/// Why there is no answer of the provider's.
pub enum Lost {
    /// Node may do better.
    Node(Left),
    Gone,
}

pub struct Provider(pub Arc<Upstream>);

impl Provider {
    /// The answer at the end of the redirects from `from` on, and its address.
    async fn follow(
        &self,
        remote: &Remote,
        from: Url,
        range: Option<&HeaderValue>,
    ) -> Result<(Got, Url), Lost> {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        headers.insert(header::USER_AGENT, HeaderValue::from_static(PLAYER));
        let as_they_are = HeaderValue::from_static("identity");
        headers.insert(header::ACCEPT_ENCODING, as_they_are);
        if let Some(range) = range {
            headers.insert(header::RANGE, range.clone());
        }
        let mut url = from;
        for _ in 0..=REDIRECTS {
            let ask = Ask {
                method: Method::GET,
                url: &url,
                headers: headers.clone(),
                body: None,
                reach: Reach::Relay {
                    home_network: remote.home_network,
                },
                first_byte: None,
            };
            let got = self.0.open(ask, &remote.facts).await;
            let got = got.map_err(|failed| match failed {
                Failed::Tls(_) => Lost::Node("tls"),
                Failed::Http => Lost::Node("http"),
                Failed::Busy => Lost::Node("busy"),
                _ => Lost::Gone,
            })?;
            let next = got.headers.get(header::LOCATION);
            let next = next.filter(|n| got.status.is_redirection() && !n.is_empty());
            let Some(next) = next else {
                return Ok((got, url));
            };
            let next: String = next.as_bytes().iter().map(|b| char::from(*b)).collect();
            // Its connection closes before the next one opens.
            drop(got);
            url = url.join(&next).map_err(|_| Lost::Gone)?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(Lost::Gone);
            }
            url.set_fragment(None);
            let _ = url.set_username("");
            let _ = url.set_password(None);
        }
        Err(Lost::Gone)
    }

    /// The film from its own address on.
    pub async fn open(&self, remote: &Remote, range: &HeaderValue) -> Result<Got, Lost> {
        let found = self.follow(remote, remote.url.clone(), Some(range)).await;
        found.map(|(got, _)| got)
    }
}

// ── the address a program gets ──────────────────────────────────────────────────

/// The file a run reads.
#[derive(Clone)]
pub enum Source {
    Provider(Remote),
    Library {
        library: Arc<Library>,
        place: Place,
        /// Its id, for the log.
        what: String,
        /// Its name's end, with the dot: some formats are known by it.
        extension: String,
    },
}

/// What is being sent. A new read takes the place of the one before, whose connection ends with it.
#[derive(Default)]
struct Flow {
    /// The number of the read under way.
    read: u64,
    /// Where in the file it is, and its last byte when it asked for one.
    at: u64,
    last: Option<u64>,
    body: Option<Body>,
    /// A new read is being opened: this one waits to hear what becomes of it.
    is_paused: bool,
    /// Its connection's task.
    waker: Option<Waker>,
}

impl Flow {
    fn wake(&mut self) {
        self.is_paused = false;
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }
}

/// A new read being opened. The one before has lost its connection, and ends when the new one is there.
/// When there is none it goes on from where it was: ffmpeg falls back to it. Dropped, it ends both.
struct Takeover<'a> {
    flow: &'a Mutex<Flow>,
    /// Where the one before was, when it was not at its end.
    before: Option<(u64, Option<u64>)>,
    is_first: bool,
    is_settled: bool,
}

impl Takeover<'_> {
    fn begin(flow: &Mutex<Flow>) -> Takeover<'_> {
        let mut held = locked(flow);
        let is_running = held.body.take().is_some();
        held.is_paused = true;
        Takeover {
            flow,
            before: is_running.then_some((held.at, held.last)),
            is_first: held.read == 0,
            is_settled: false,
        }
    }

    /// The new read is there; its number.
    fn settle(mut self, at: u64, last: Option<u64>, body: Body) -> u64 {
        self.is_settled = true;
        let mut flow = locked(self.flow);
        flow.read += 1;
        (flow.at, flow.last, flow.body) = (at, last, Some(body));
        flow.wake();
        flow.read
    }

    /// There is none; `body`: what the one before still had to read.
    fn go_on(mut self, body: Body) {
        self.is_settled = true;
        let mut flow = locked(self.flow);
        flow.body = Some(body);
        flow.wake();
    }
}

impl Drop for Takeover<'_> {
    fn drop(&mut self) {
        if !self.is_settled {
            let mut flow = locked(self.flow);
            flow.read += 1;
            flow.wake();
        }
    }
}

struct Served {
    source: Source,
    provider: Arc<Provider>,
    path: String,
    opening: tokio::sync::Mutex<()>,
    /// Where the provider's address led.
    end: Mutex<Option<Url>>,
    flow: Mutex<Flow>,
    /// Why Node may do better.
    trouble: Mutex<Option<Left>>,
}

/// `bytes=5-` or `bytes=5-9`.
fn span_of(range: &HeaderValue) -> Option<(u64, Option<u64>)> {
    let (from, to) = range
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?
        .split_once('-')?;
    let number = |text: &str| {
        let is_number = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        is_number.then(|| text.parse::<u64>().ok()).flatten()
    };
    let to = match to {
        "" => None,
        to => Some(number(to)?),
    };
    Some((number(from)?, to))
}

fn is_playlist(first: &[u8]) -> bool {
    let first = first.strip_prefix(b"\xef\xbb\xbf").unwrap_or(first);
    first.trim_ascii_start().starts_with(b"#EXTM3U")
}

type Sent = (StatusCode, HeaderMap, Body);

/// Where an answer's bytes begin in the file.
fn begins_at(status: StatusCode, headers: &HeaderMap) -> Option<u64> {
    if status != StatusCode::PARTIAL_CONTENT {
        return Some(0);
    }
    let range = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    range
        .strip_prefix("bytes ")?
        .split_once('-')?
        .0
        .parse()
        .ok()
}

/// A refusal that may pass: not one that says there is no such file or place in it.
fn may_pass(status: StatusCode) -> bool {
    let is_error = status.is_client_error() || status.is_server_error();
    is_error && !matches!(status.as_u16(), 404 | 410 | 416)
}

impl Served {
    fn plain(status: StatusCode) -> Response<Body> {
        let mut response = Response::new(body::empty());
        *response.status_mut() = status;
        response
    }

    async fn answer(self: Arc<Self>, is_asked: bool, range: Option<HeaderValue>) -> Response<Body> {
        if !is_asked {
            return Self::plain(StatusCode::NOT_FOUND);
        }
        let range = range.filter(|range| span_of(range).is_some());
        let (from, last) = range.as_ref().and_then(span_of).unwrap_or((0, None));
        let _opening = self.opening.lock().await;
        let takeover = Takeover::begin(&self.flow);
        let sent = self.patiently(range, takeover.is_first).await;
        let (status, headers, body) = match sent {
            Some(sent) if sent.0.is_success() => sent,
            refused => {
                let status = refused.map_or(StatusCode::BAD_GATEWAY, |(status, ..)| status);
                if let Some((at, last)) = takeover.before
                    && let Some(rest) = self.rest(at, last).await
                {
                    takeover.go_on(rest);
                }
                return Self::plain(status);
            }
        };
        let at = begins_at(status, &headers).unwrap_or(from);
        let flowing = Flowing {
            read: takeover.settle(at, last, body),
            served: self.clone(),
            is_start: at == 0,
        };
        let mut response = Response::new(flowing.boxed_unsync());
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        response
    }

    async fn read(&self, range: Option<HeaderValue>) -> Option<Sent> {
        match &self.source {
            Source::Provider(remote) => self.read_provider(remote, range).await,
            Source::Library {
                library,
                place,
                what,
                ..
            } => from_library(library, place, what, range.as_ref()).await,
        }
    }

    /// Opens a read, again when it is refused right after another one ended (not the run's first).
    async fn patiently(&self, range: Option<HeaderValue>, is_first: bool) -> Option<Sent> {
        let mut waits = AGAIN.iter().filter(|_| !is_first);
        loop {
            let sent = self.read(range.clone()).await;
            if sent.as_ref().is_some_and(|(status, ..)| !may_pass(*status)) {
                return sent;
            }
            let Some(wait) = waits.next() else {
                return sent;
            };
            drop(sent);
            sleep(*wait).await;
        }
    }

    /// The file from there on, for a read that lost its connection.
    async fn rest(&self, at: u64, last: Option<u64>) -> Option<Body> {
        let last = last.map_or(String::new(), |last| last.to_string());
        let range = HeaderValue::from_str(&format!("bytes={at}-{last}")).ok()?;
        let (status, headers, body) = self.patiently(Some(range), false).await?;
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            return Some(body::empty()); // it had it all
        }
        let is_there = status.is_success() && begins_at(status, &headers) == Some(at);
        is_there.then_some(body)
    }

    async fn read_provider(&self, remote: &Remote, range: Option<HeaderValue>) -> Option<Sent> {
        let from = locked(&self.end).clone();
        let from = from.unwrap_or_else(|| remote.url.clone());
        let (got, end) = match self.provider.follow(remote, from, range.as_ref()).await {
            Ok(found) => found,
            Err(lost) => {
                if let Lost::Node(why) = lost {
                    *locked(&self.trouble) = Some(why);
                }
                return None;
            }
        };
        if is_packed(&got.headers) {
            *locked(&self.trouble) = Some("encoding");
            return None;
        }
        *locked(&self.end) = Some(end);
        let in_chunks = got.headers.contains_key(header::TRANSFER_ENCODING);
        let mut headers = HeaderMap::new();
        for name in [
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
        ] {
            if let Some(value) = got.headers.get(&name)
                && !(in_chunks && name == header::CONTENT_LENGTH)
            {
                headers.insert(name, value.clone());
            }
        }
        Some((got.status, headers, got.body.boxed_unsync()))
    }
}

async fn from_library(
    library: &Arc<Library>,
    place: &Place,
    what: &str,
    range: Option<&HeaderValue>,
) -> Option<Sent> {
    let open = library.open(Some(place.clone()), what).await?;
    let all = open.length;
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let (from, to) = range.and_then(span_of).unwrap_or((0, None));
    let last = to.unwrap_or(u64::MAX).min(all.saturating_sub(1));
    if range.is_some() && (from > last || all == 0) {
        let size = HeaderValue::from_str(&format!("bytes */{all}")).ok()?;
        headers.insert(header::CONTENT_RANGE, size);
        return Some((StatusCode::RANGE_NOT_SATISFIABLE, headers, body::empty()));
    }
    let count = if all == 0 { 0 } else { last - from + 1 };
    let mut status = StatusCode::OK;
    if range.is_some() {
        status = StatusCode::PARTIAL_CONTENT;
        let place = HeaderValue::from_str(&format!("bytes {from}-{last}/{all}")).ok()?;
        headers.insert(header::CONTENT_RANGE, place);
    }
    headers.insert(header::CONTENT_LENGTH, count.into());
    let body = library.send(open, from, count, |_| {}).ok()?;
    Some((status, headers, body))
}

/// One read of the file, while no later one has begun.
struct Flowing {
    served: Arc<Served>,
    read: u64,
    /// Nothing of the file's first bytes was looked at yet.
    is_start: bool,
}

impl hyper::body::Body for Flowing {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let me = self.get_mut();
        let over = || Poll::Ready(Some(Err("this read is over".into())));
        let mut flow = locked(&me.served.flow);
        let flow = &mut *flow;
        if flow.read != me.read {
            return over();
        }
        let polled = match &mut flow.body {
            Some(body) => Pin::new(body).poll_frame(cx),
            None if flow.is_paused => Poll::Pending,
            None => return Poll::Ready(None),
        };
        let Poll::Ready(frame) = polled else {
            flow.waker = Some(cx.waker().clone());
            return Poll::Pending;
        };
        match &frame {
            Some(Ok(frame)) => {
                let bytes: &[u8] = frame.data_ref().map_or(&[], |bytes| &bytes[..]);
                flow.at += bytes.len() as u64;
                if !bytes.is_empty() && std::mem::take(&mut me.is_start) && is_playlist(bytes) {
                    flow.body = None;
                    return over();
                }
            }
            Some(Err(_)) | None => flow.body = None,
        }
        Poll::Ready(frame)
    }
}

/// A run's own address, as long as this is held.
struct Loopback {
    address: String,
    served: Arc<Served>,
    task: AbortHandle,
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.task.abort();
        locked(&self.served.flow).body = None;
    }
}

impl Loopback {
    async fn open(source: Source, provider: Arc<Provider>) -> Option<Loopback> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.ok()?;
        let port = listener.local_addr().ok()?.port();
        let extension = match &source {
            Source::Provider(remote) => {
                let name = remote.url.path().rsplit('/').next().unwrap_or("");
                name.rfind('.').map_or("", |at| &name[at..])
            }
            Source::Library { extension, .. } => extension,
        };
        let end = extension.strip_prefix('.').unwrap_or("");
        let is_plain =
            (1..=5).contains(&end.len()) && end.bytes().all(|b| b.is_ascii_alphanumeric());
        let extension = if is_plain { extension } else { "" };
        let path = format!(
            "/{}/film{extension}",
            portalcast_net::outcome::random_uuid()
        );
        let served = Arc::new(Served {
            source,
            provider,
            path,
            opening: tokio::sync::Mutex::default(),
            end: Mutex::default(),
            flow: Mutex::default(),
            trouble: Mutex::default(),
        });
        let task = tokio::spawn(serve(listener, served.clone())).abort_handle();
        Some(Loopback {
            address: format!("http://127.0.0.1:{port}{}", served.path),
            served,
            task,
        })
    }

    fn trouble(&self) -> Option<Left> {
        *locked(&self.served.trouble)
    }
}

/// The connections end with this task: they are in its set.
async fn serve(listener: TcpListener, served: Arc<Served>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = connections.join_next() => {}
            accepted = listener.accept(), if connections.len() < CONNECTIONS => {
                let Ok((tcp, _)) = accepted else { return };
                let served = served.clone();
                connections.spawn(async move {
                    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                        let is_asked = *request.method() == Method::GET
                            && request.uri().path() == served.path;
                        let range = request.headers().get(header::RANGE).cloned();
                        let answer = served.clone().answer(is_asked, range);
                        async move { Ok::<_, Infallible>(answer.await) }
                    });
                    let http = hyper::server::conn::http1::Builder::new();
                    let _ = http.serve_connection(TokioIo::new(tcp), service).await;
                });
            }
        }
    }
}

// ── the programs ────────────────────────────────────────────────────────────────

/// Each program with the first of its arguments (tests put a script there).
pub struct Programs {
    pub probe: Vec<OsString>,
    pub convert: Vec<OsString>,
}

impl Default for Programs {
    fn default() -> Self {
        Programs {
            probe: vec!["ffprobe".into()],
            convert: vec!["ffmpeg".into()],
        }
    }
}

/// Why there is no answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The file cannot be read, or the program is not there.
    Failed,
    /// As many run as may.
    Busy,
    Node(Left),
}

/// How much may run, and how long.
pub struct Bounds {
    pub probes: usize,
    pub conversions: usize,
    pub turn: Duration,
    pub probe: Duration,
    pub convert: Duration,
    pub first_words: Duration,
    pub idle: Duration,
}

impl Default for Bounds {
    fn default() -> Self {
        Bounds {
            probes: PROBES,
            conversions: CONVERSIONS,
            turn: TURN,
            probe: PROBE_LIMIT,
            convert: CONVERT_LIMIT,
            first_words: FIRST_WORDS,
            idle: IDLE,
        }
    }
}

/// Whose track it is.
#[derive(Clone, PartialEq)]
pub struct Whose {
    /// The stream token's text: one playback.
    pub stream: String,
    pub viewer: String,
}

/// A track being made.
struct Run {
    whose: Whose,
    held: Weak<Mutex<Held>>,
}

impl Run {
    fn is_on(&self) -> bool {
        let held = self.held.upgrade();
        held.is_some_and(|held| locked(&held).body.is_some())
    }

    fn end(&self) {
        if let Some(held) = self.held.upgrade() {
            locked(&held).cut();
        }
    }
}

fn end_oldest(runs: &mut Vec<Run>, more: usize, most: usize, is_same: impl Fn(&Run) -> bool) {
    while runs.iter().filter(|run| is_same(run)).count() + more > most {
        let Some(oldest) = runs.iter().position(&is_same) else {
            return;
        };
        runs.remove(oldest).end();
    }
}

pub struct Prober {
    pub provider: Arc<Provider>,
    programs: Programs,
    bounds: Bounds,
    probes: Arc<Semaphore>,
    conversions: Arc<Semaphore>,
    /// Oldest first.
    runs: Mutex<Vec<Run>>,
    /// It was said that a program is not there.
    said_missing: AtomicBool,
}

impl Prober {
    pub fn new(provider: Arc<Provider>, programs: Programs, bounds: Bounds) -> Prober {
        Prober {
            provider,
            programs,
            probes: Arc::new(Semaphore::new(bounds.probes)),
            conversions: Arc::new(Semaphore::new(bounds.conversions)),
            bounds,
            runs: Mutex::default(),
            said_missing: AtomicBool::new(false),
        }
    }

    /// A place of its own kind. Conversions of a stream last for hours, so they keep to their own limit and
    /// take none of the places every ffmpeg shares (ffmpeg_slots.rs).
    async fn turn(&self, of: &Arc<Semaphore>) -> Result<OwnedSemaphorePermit, Failure> {
        let turn = timeout(self.bounds.turn, of.clone().acquire_owned()).await;
        turn.ok().and_then(Result::ok).ok_or(Failure::Busy)
    }

    /// Starts a program: nobody hears its errors, and it ends when it is dropped.
    fn start(&self, program: &[OsString], more: &[&str]) -> Result<(Child, ChildStdout), Failure> {
        let (name, first) = program.split_first().ok_or(Failure::Failed)?;
        let mut command = Command::new(name);
        command
            .args(first)
            .args(more)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for name in ENVIRONMENT {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut child = command.spawn().map_err(|error| {
            if !self.said_missing.swap(true, Ordering::Relaxed) {
                let kind = error.kind().to_string();
                crate::log(json!({ "event": "media_program_failed", "error": kind }));
            }
            Failure::Failed
        })?;
        let stdout = child.stdout.take().ok_or(Failure::Failed)?;
        Ok((child, stdout))
    }

    /// probeMetadata: the file's length and tracks, as the route answers with them.
    pub async fn probe(&self, source: Source) -> Result<String, Failure> {
        let _turn = self.turn(&self.probes).await?;
        let loopback = Loopback::open(source, self.provider.clone()).await;
        let loopback = loopback.ok_or(Failure::Failed)?;
        let arguments = [
            "-protocol_whitelist",
            "http,tcp",
            "-format_whitelist",
            FORMATS,
            "-probesize",
            "5000000",
            "-analyzeduration",
            "2000000",
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            &loopback.address,
        ];
        let (mut child, stdout) = self.start(&self.programs.probe, &arguments)?;
        let said = async {
            let mut said = Vec::new();
            let mut stdout = stdout.take(SAID_MAX as u64 + 1);
            stdout.read_to_end(&mut said).await.ok()?;
            if said.len() > SAID_MAX {
                return None;
            }
            child.wait().await.ok()?.success().then_some(said)
        };
        let said = timeout(self.bounds.probe, said).await.ok().flatten();
        let said = said.and_then(|said| read_probe(&said));
        said.ok_or_else(|| loopback.trouble().map_or(Failure::Failed, Failure::Node))
    }

    /// Ends the oldest tracks of a stream and of a viewer, so that `more` can begin.
    fn make_room(&self, whose: &Whose, more: usize) {
        let mut runs = locked(&self.runs);
        runs.retain(Run::is_on);
        end_oldest(&mut runs, more, FOR_A_STREAM, |run| {
            run.whose.stream == whose.stream
        });
        end_oldest(&mut runs, more, FOR_A_VIEWER, |run| {
            run.whose.viewer == whose.viewer
        });
    }

    /// One track as WebVTT, as ffmpeg writes it. Comes back when there is something, or it is clear that
    /// there is nothing: a film without that track gives an empty text, as in Node.
    pub async fn convert(&self, source: Source, track: u32, whose: Whose) -> Result<Body, Failure> {
        self.make_room(&whose, 1);
        let turn = self.turn(&self.conversions).await?;
        let loopback = Loopback::open(source, self.provider.clone()).await;
        let loopback = loopback.ok_or(Failure::Failed)?;
        let served = loopback.served.clone();
        let map = format!("0:{track}");
        let arguments = [
            "-nostdin",
            "-v",
            "quiet",
            "-protocol_whitelist",
            "http,tcp",
            "-format_whitelist",
            FORMATS,
            "-i",
            &loopback.address,
            "-map",
            &map,
            "-f",
            "webvtt",
            "pipe:1",
        ];
        let (child, stdout) = self.start(&self.programs.convert, &arguments)?;
        let written = Written {
            stdout,
            piece: vec![0; 16 * 1024],
            _child: child,
            _loopback: loopback,
            _turn: turn,
        };
        let Bounds { convert, idle, .. } = self.bounds;
        let leash = Leash::new(written.boxed_unsync(), convert, idle);
        let held = Arc::downgrade(&leash.0);
        let run = Run {
            whose: whose.clone(),
            held,
        };
        locked(&self.runs).push(run);
        self.make_room(&whose, 0);
        let mut body = leash.boxed_unsync();
        let first = match timeout(self.bounds.first_words, body.frame()).await {
            Ok(Some(Ok(first))) => Some(first),
            Ok(Some(Err(_))) => return Err(Failure::Failed),
            Ok(None) => {
                let trouble = *locked(&served.trouble);
                return trouble.map_or_else(|| Ok(body::empty()), |why| Err(Failure::Node(why)));
            }
            // It takes its time: the app waits for the words, not for the answer.
            Err(_) => None,
        };
        Ok(Begun { first, body }.boxed_unsync())
    }
}

/// What a program writes, as it writes it. Dropped, it ends the program and its connection.
struct Written {
    stdout: ChildStdout,
    piece: Vec<u8>,
    _child: Child,
    _loopback: Loopback,
    _turn: OwnedSemaphorePermit,
}

type Polled = Poll<Option<Result<Frame<Bytes>, BoxError>>>;

impl hyper::body::Body for Written {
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

/// A body whose first piece was read already.
struct Begun {
    first: Option<Frame<Bytes>>,
    body: Body,
}

impl hyper::body::Body for Begun {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Polled {
        match self.first.take() {
            Some(first) => Poll::Ready(Some(Ok(first))),
            None => Pin::new(&mut self.body).poll_frame(cx),
        }
    }
}

// ── the end of what an app does not end ─────────────────────────────────────────

struct Held {
    /// None: it is over.
    body: Option<Body>,
    /// It was ended before its own end, and the app does not know yet.
    is_cut: bool,
    /// The app waits for more; else it has something to take.
    is_waiting: bool,
    /// When it last got something.
    since: Instant,
    waker: Option<Waker>,
}

impl Held {
    /// Lets go of everything behind it, now.
    fn cut(&mut self) {
        if self.body.take().is_some() {
            self.is_cut = true;
            if let Some(waker) = self.waker.take() {
                waker.wake();
            }
        }
    }
}

/// A body that ends at its limit, and when the app has taken nothing for a while. A task of its own looks:
/// nobody asks the body of an app that has stopped reading. It is broken off then, so that no app takes
/// it for whole.
pub struct Leash(Arc<Mutex<Held>>);

/// What a body ends with that its `Leash` cut.
pub const CUT: &str = "it was ended";

impl Leash {
    pub fn new(body: Body, limit: Duration, idle: Duration) -> Leash {
        let held = Arc::new(Mutex::new(Held {
            body: Some(body),
            is_cut: false,
            is_waiting: false,
            since: Instant::now(),
            waker: None,
        }));
        let watched = Arc::downgrade(&held);
        let end = Instant::now() + limit;
        tokio::spawn(async move {
            loop {
                sleep_until(end.min(Instant::now() + idle / 4)).await;
                let Some(held) = watched.upgrade() else {
                    return;
                };
                let mut held = locked(&held);
                let is_idle = !held.is_waiting && held.since.elapsed() >= idle;
                if is_idle || Instant::now() >= end {
                    held.cut();
                }
                if held.body.is_none() {
                    return;
                }
            }
        });
        Leash(held)
    }
}

impl hyper::body::Body for Leash {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Polled {
        let mut held = locked(&self.0);
        let Some(body) = &mut held.body else {
            let is_cut = std::mem::take(&mut held.is_cut);
            return Poll::Ready(is_cut.then(|| Err(CUT.into())));
        };
        let polled = Pin::new(body).poll_frame(cx);
        held.is_waiting = polled.is_pending();
        match &polled {
            Poll::Pending => held.waker = Some(cx.waker().clone()),
            Poll::Ready(Some(Ok(_))) => held.since = Instant::now(),
            Poll::Ready(_) => held.body = None,
        }
        polled
    }
}

// ── what ffprobe says ───────────────────────────────────────────────────────────

/// A track of an answer; None: left out.
pub fn track_json(
    index: Option<Value>,
    codec: Option<Value>,
    kind: Value,
    language: Option<Value>,
    title: Option<Value>,
) -> String {
    crate::api::object(&[
        ("index", index),
        ("codec_name", codec),
        ("codec_type", Some(kind)),
        ("language", language),
        ("title", title),
    ])
}

/// The answer; `duration` as JavaScript writes it.
pub fn metadata_json(
    duration: &str,
    video: &Value,
    audio: &[String],
    subtitles: &[String],
) -> String {
    format!(
        "{{\"duration\":{duration},\"videoCodec\":{video},\"audio\":[{}],\"subtitles\":[{}]}}",
        audio.join(","),
        subtitles.join(",")
    )
}

/// `a || b || c` of these members.
fn first_true(of: &Value, names: &[&str]) -> Option<Value> {
    let mut last = None;
    for name in names {
        last = of.get(name);
        if last.is_some_and(truthy) {
            break;
        }
    }
    last.cloned()
}

/// `parseFloat(text)`, written as JSON.stringify writes it.
fn duration_json(text: &str) -> Option<String> {
    let text = js_trim(text);
    let mut end = usize::from(text.starts_with(['-', '+']));
    let mut has_dot = false;
    for b in text.bytes().skip(end) {
        match b {
            b'0'..=b'9' => {}
            b'.' if !has_dot => has_dot = true,
            _ => break,
        }
        end += 1;
    }
    match text[..end].parse::<f64>() {
        Ok(seconds) => portalcast_base::js_number::js_number(seconds),
        Err(_) => Some("null".into()),
    }
}

fn read_probe(said: &[u8]) -> Option<String> {
    let said: Value = serde_json::from_slice(said).ok()?;
    let length = said.get("format").and_then(|f| f.get("duration"));
    let length = length.filter(|d| truthy(d)).map_or("0".into(), js_string);
    let mut video = Value::from("");
    let (mut audio, mut subtitles) = (Vec::new(), Vec::new());
    let none = Vec::new();
    let streams = match said.get("streams") {
        Some(Value::Array(streams)) => streams,
        Some(odd) if truthy(odd) => return None,
        _ => &none,
    };
    for stream in streams {
        let or_empty = |name| {
            first_true(stream, &[name])
                .filter(truthy)
                .unwrap_or("".into())
        };
        let kind = or_empty("codec_type");
        if kind == "video" && !truthy(&video) {
            video = or_empty("codec_name");
        }
        let list = match kind.as_str() {
            Some("audio") => &mut audio,
            Some("subtitle") => &mut subtitles,
            _ => continue,
        };
        let tags = stream.get("tags").unwrap_or(&Value::Null);
        list.push(track_json(
            stream.get("index").cloned(),
            Some(or_empty("codec_name")),
            kind.clone(),
            first_true(tags, &["language", "LANGUAGE"]),
            first_true(tags, &["title", "TITLE", "name", "NAME"]),
        ));
    }
    Some(metadata_json(
        &duration_json(&length)?,
        &video,
        &audio,
        &subtitles,
    ))
}

#[cfg(test)]
#[path = "media_probe_tests.rs"]
mod tests;
