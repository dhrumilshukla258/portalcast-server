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
//!   here the last one ends first. Where the address leads is remembered, so a run asks once for it; Node
//!   asked once more, before.
//! - **They end** when nobody waits any more (the future or the body is dropped), and at `PROBE_LIMIT`
//!   and `CONVERT_LIMIT`. At most `PROBES` and `CONVERSIONS` run at once.
//! - They get none of this server's environment, and what they say of errors goes nowhere: it may hold an
//!   address.

use crate::auth::truthy;
use crate::body::{self, Body, BoxError};
use crate::local_files::{Left, Library, Place};
use crate::settings::{js_string, js_trim};
use crate::stream_relay::{PLAYER, VIDEO, is_packed};
use crate::upstream::{Ask, Facts, Failed, Got, Limits, Reach, Upstream};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Body as _, Frame};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Sleep, sleep, timeout};
use url::Url;

const PROBES: usize = 3;
const CONVERSIONS: usize = 6;
/// How long a run waits for its place.
const TURN: Duration = Duration::from_secs(10);
/// As Node gives ffprobe; here the way to the file is in it.
const PROBE_LIMIT: Duration = Duration::from_secs(15);
/// A track is read as fast as its film arrives. A provider may send that no faster than it plays.
const CONVERT_LIMIT: Duration = Duration::from_secs(4 * 60 * 60);
/// The most ffprobe may say (execFile's own limit).
const SAID_MAX: usize = 1024 * 1024;
const REDIRECTS: usize = 21;
/// Connections of one run at once: the one that ends, and the next.
const CONNECTIONS: usize = 8;

/// ffmpeg's names for the containers films come in.
const FORMATS: &str = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,mpegts,mpeg,mpegvideo,m4v,avi,flv,asf,ogg,rm,nut,wtv,mxf,h264,hevc";
/// What a program gets of this server's environment.
const ENVIRONMENT: [&str; 3] = ["PATH", "LD_LIBRARY_PATH", "SystemRoot"];

/// For films read here, not by the app. A connection is kept only for the read that comes at once: a
/// provider counts it.
pub(crate) const LIMITS: Limits = Limits {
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
pub(crate) struct Remote {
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
        if !url.username().is_empty() || url.password().is_some() {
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
pub(crate) enum Lost {
    /// Node may do better.
    Node(Left),
    Gone,
}

pub(crate) struct Provider(pub Arc<Upstream>);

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
pub(crate) enum Source {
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
    read: u64,
    body: Option<Body>,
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
        let is_start = range
            .as_ref()
            .and_then(span_of)
            .is_none_or(|(from, _)| from == 0);
        let _opening = self.opening.lock().await;
        let read = {
            let mut flow = locked(&self.flow);
            flow.body = None;
            flow.read += 1;
            flow.read
        };
        let sent = match &self.source {
            Source::Provider(remote) => self.from_provider(remote, range).await,
            Source::Library {
                library,
                place,
                what,
                ..
            } => from_library(library, place, what, range.as_ref()).await,
        };
        let Some((status, headers, body)) = sent else {
            return Self::plain(StatusCode::BAD_GATEWAY);
        };
        locked(&self.flow).body = Some(body);
        let flowing = Flowing {
            served: self.clone(),
            read,
            is_start,
        };
        let mut response = Response::new(flowing.boxed_unsync());
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        response
    }

    async fn from_provider(&self, remote: &Remote, range: Option<HeaderValue>) -> Option<Sent> {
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
        if flow.read != me.read {
            return over();
        }
        let Some(body) = &mut flow.body else {
            return Poll::Ready(None);
        };
        let frame = ready!(Pin::new(body).poll_frame(cx));
        if let Some(Ok(frame)) = &frame
            && let Some(bytes) = frame.data_ref()
            && std::mem::take(&mut me.is_start)
            && is_playlist(bytes)
        {
            flow.body = None;
            return over();
        }
        if frame.is_none() {
            flow.body = None;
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
        let path = format!("/{}/film{extension}", crate::auth::random_uuid());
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
pub(crate) struct Programs {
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
#[derive(Debug, PartialEq)]
pub(crate) enum Failure {
    /// The file cannot be read, or the program is not there.
    Failed,
    /// As many run as may.
    Busy,
    Node(Left),
}

/// How much may run, and how long.
pub(crate) struct Bounds {
    pub probes: usize,
    pub conversions: usize,
    pub turn: Duration,
    pub probe: Duration,
    pub convert: Duration,
}

impl Default for Bounds {
    fn default() -> Self {
        Bounds {
            probes: PROBES,
            conversions: CONVERSIONS,
            turn: TURN,
            probe: PROBE_LIMIT,
            convert: CONVERT_LIMIT,
        }
    }
}

pub(crate) struct Prober {
    pub provider: Arc<Provider>,
    programs: Programs,
    bounds: Bounds,
    probes: Arc<Semaphore>,
    conversions: Arc<Semaphore>,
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
            said_missing: AtomicBool::new(false),
        }
    }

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
                crate::front::log(json!({ "event": "media_program_failed", "error": kind }));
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

    /// One track as WebVTT, as ffmpeg writes it.
    pub async fn convert(&self, source: Source, track: u32) -> Result<Body, Failure> {
        let turn = self.turn(&self.conversions).await?;
        let loopback = Loopback::open(source, self.provider.clone()).await;
        let loopback = loopback.ok_or(Failure::Failed)?;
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
            alarm: Box::pin(sleep(self.bounds.convert)),
            _child: child,
            _loopback: loopback,
            _turn: turn,
        };
        Ok(written.boxed_unsync())
    }
}

/// What a program writes, as it writes it. Dropped, it ends the program and its connection.
struct Written {
    stdout: ChildStdout,
    piece: Vec<u8>,
    alarm: Pin<Box<Sleep>>,
    _child: Child,
    _loopback: Loopback,
    _turn: OwnedSemaphorePermit,
}

impl hyper::body::Body for Written {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let me = self.get_mut();
        if me.alarm.as_mut().poll(cx).is_ready() {
            // Broken off, so that no app takes it for whole.
            return Poll::Ready(Some(Err("the program took too long".into())));
        }
        let mut piece = ReadBuf::new(&mut me.piece);
        let read = ready!(Pin::new(&mut me.stdout).poll_read(cx, &mut piece));
        Poll::Ready(match read {
            Err(error) => Some(Err(error.into())),
            Ok(()) if piece.filled().is_empty() => None,
            Ok(()) => Some(Ok(Frame::data(Bytes::copy_from_slice(piece.filled())))),
        })
    }
}

// ── what ffprobe says ───────────────────────────────────────────────────────────

/// A track of an answer; None: left out.
pub(crate) fn track_json(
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
pub(crate) fn metadata_json(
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
        Ok(seconds) => crate::catalog_page::js_number(seconds),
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
