//! GET /api/v2/download: a film or an episode as a file to keep (src/routes/stalkerV2/downloads.ts). The web
//! app asks `/api/v2/download-link` first (Node, signed in) and opens what it gets, a plain navigation that
//! cannot carry a header: `?t=<token>` is the only way in. rust/tests/cases/leftovers.json is recorded from the
//! Node route (gen-leftovers.ts).
//!
//! What the token stands for is JSON, `{id, series, isSeries, cmd, title}` (or `{path}`, which no route
//! makes any more). Nothing else of the request is read: not a path, not an address.
//!
//! - **A Stalker portal** opens the file by `provider_downloads.rs` (one request to the portal, its own
//!   headers only to its own host); **Xtream and M3U** play the link the token holds (`cmd`), with a player's
//!   name and nothing else of the app's. A playlist is no file to keep: its segments are sent one after the
//!   other as one `.ts` file.
//! - **The file is sent as it arrives**, a few pieces in memory, whatever its size. A resumed download
//!   (`Range: bytes=N-` or `bytes=N-M`, and its `If-Range`) is asked of the provider as it is: one that answers 206
//!   from N on sends no more than is wanted; one that answers 200 sends the whole file, and hapi's rules cut the
//!   part out (hapi_bytes.rs), as Node does for every range. An answer that does not start at N or is of another
//!   file than `If-Range` says, or a 416, is asked for again without a range, once its connection is closed: many
//!   a provider allows one. When the app goes, or takes nothing for `STALLED`, the provider's connection closes at
//!   once (`Leash`).
//! - **The provider's headers**: `PASSED_ON`, with the two a browser needs to go on after a pause (`ETag`,
//!   `Last-Modified`). Node hands on all of them for Xtream and M3U, its cookies and its server's name too.
//! - **The name** is the title, cleaned: no path parts, no control characters, no quotes (`file_name`), and
//!   sent twice, as `filename="` for old apps (ASCII) and as `filename*=` (all of it). Node sent the title with
//!   only its path characters left out, so a title with a letter outside Latin-1 made its answer fail.
//! - Every hop of the provider's redirects is checked (upstream.rs `Reach::Relay`).
//!
//! Left to Node (Err): tokens not known here, a portal that is not asked from here, `{path}` tokens, a link that is
//! no http address or holds an account, TLS or HTTP this cannot speak, and what a provider packs with a coding though
//! it is asked not to. Without Node a playlist packed with gzip or deflate is unpacked here (one with another coding
//! fails), and a file goes to the app as it came, with its coding named. That is for Xtream and M3U.

use crate::api;
use crate::body::{Body, BoxError};
use crate::hapi_bytes::{self, Made, Payload};
use crate::media_probe::{CUT, Leash};
use crate::provider_downloads::{
    ENDING, Lines, PASSED_ON, PLAYLIST_BYTES, PLAYLISTS, ending_of, is_file, lines_of, resume,
};
use crate::provider_stalker::address_alone;
use crate::settings::js_trim;
use crate::stream_events::refusal;
use crate::stream_playlist::{self, Read};
use crate::stream_relay::{Answered, Ctx, Lost, PLAYER, VIDEO, is_packed, logged};
use crate::stream_tokens::{Found, RequestLine};
use crate::time::now_ms;
use crate::upstream::{Ask, Facts, Failed, Got, Limits, Reach, Upstream, environment_is_direct};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Frame;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use url::Url;

/// Why a request is left to Node (left_to_node.rs).
type Left = &'static str;

const PATH: &str = "/api/v2/download";
/// follow-redirects' own limit.
const REDIRECTS: usize = 21;
/// A file's name, in letters (the system's own limit is longer).
const NAME_MAX: usize = 150;
/// Pieces a segment is ahead of the app by.
const AHEAD: usize = 4;
/// The most a segment packed with gzip or deflate may be, before and after: it is held whole, one at a time.
const PACKED_SEGMENT: usize = 32 * 1024 * 1024;
/// What is unpacked goes out in pieces of this size.
const PIECE: usize = 64 * 1024;
/// An app that takes nothing for this long has gone: the relays' limit for a provider that says nothing.
const STALLED: std::time::Duration = VIDEO.silent;
/// A file is kept for a day at most.
const LONGEST: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
/// As a portal's files (provider_downloads.rs): a provider may be slow to begin, and between two pieces; and the names
/// of the headers as a player writes them.
const LIMITS: Limits = Limits {
    first_byte: Duration::from_secs(120),
    silent: Duration::from_secs(120),
    connect: Duration::from_secs(30),
    title_case: true,
    ..Limits::IMAGES
};

/// Whether a request is for this route; `answer` may still leave it.
pub fn is_asked(method: &Method, path: &str) -> bool {
    (*method == Method::GET || *method == Method::HEAD) && path == PATH
}

/// A Stalker portal's file, as provider_side.rs `Side::download` opens it.
pub trait Portal: Sync {
    /// `{id, series, isSeries, cmd}` or `{path}`. Ok(None): there is no such file. Err: why not.
    fn file(
        &self,
        asked: &Value,
    ) -> impl Future<Output = Result<Option<Response<Body>>, String>> + Send;
}

impl Portal for crate::provider_side::Side {
    async fn file(&self, asked: &Value) -> Result<Option<Response<Body>>, String> {
        self.download(asked).await
    }
}

/// What the portal says when it is not the one to ask now (provider_side.rs, provider_downloads.rs).
fn is_not_asked(why: &str) -> bool {
    matches!(why, "switched off" | "the provider is no portal now")
}

pub struct Downloads {
    upstream: Arc<Upstream>,
    /// This process's environment lets Node connect as this does.
    direct: bool,
    /// There is no Node.
    alone: bool,
}

/// What a token holds.
struct Target {
    id: Option<String>,
    series: Option<String>,
    is_series: bool,
    cmd: Option<String>,
    path: Option<String>,
    title: Option<String>,
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// A text that may be missing; what JavaScript would call false is missing. Err: another kind of value.
fn text_of(value: &Value) -> Result<Option<String>, Left> {
    match value {
        Value::String(s) if !s.is_empty() => Ok(Some(s.clone())),
        _ if !is_truthy(value) => Ok(None),
        _ => Err("odd_value"),
    }
}

impl Target {
    fn of(payload: &Value) -> Result<Target, Left> {
        Ok(Target {
            id: text_of(&payload["id"])?,
            series: text_of(&payload["series"])?,
            is_series: is_truthy(&payload["isSeries"]),
            cmd: text_of(&payload["cmd"])?,
            path: text_of(&payload["path"])?,
            title: text_of(&payload["title"])?,
        })
    }

    /// A portal's own command, not an address a CDN gave earlier (it has ended since).
    fn internal_cmd(&self) -> Option<&str> {
        let cmd = self.cmd.as_deref()?;
        let address = address_alone(cmd).unwrap_or(cmd);
        let head = address.get(..8).unwrap_or(address).to_ascii_lowercase();
        let is_address = head.starts_with("http://") || head.starts_with("https://");
        (!is_address).then_some(cmd)
    }

    /// What the portal is asked for; `resume`: from where on (`resume_of`).
    fn asked(&self, resume: &HeaderMap) -> Value {
        let text = |name: HeaderName| resume.get(name).and_then(|v: &HeaderValue| v.to_str().ok());
        let (range, if_range) = (text(header::RANGE), text(header::IF_RANGE));
        match &self.id {
            Some(id) => serde_json::json!({
                "id": id, "series": self.series.as_deref().unwrap_or("0"),
                "isSeries": self.is_series, "cmd": self.internal_cmd(), "range": range, "ifRange": if_range,
            }),
            None => serde_json::json!({ "path": self.path, "range": range, "ifRange": if_range }),
        }
    }
}

// ── ranges ──────────────────────────────────────────────────────────────────────

/// Where a resumed download goes on, when the provider may be asked for that (provider_downloads.rs `resume`).
fn resume_of(ctx: &Ctx<'_>) -> HeaderMap {
    if *ctx.request.method != Method::GET {
        return HeaderMap::new();
    }
    let headers = ctx.request.headers;
    let text = |name: HeaderName| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    resume(text(header::RANGE), text(header::IF_RANGE))
}

fn first_of(text: &str) -> Option<u64> {
    text.split('-').next()?.parse().ok()
}

/// The provider's answer to `resume` is no use: a 416, a part that starts elsewhere, or one of another file than the
/// app has the beginning of.
fn must_start_over(status: StatusCode, headers: &HeaderMap, resume: &HeaderMap) -> bool {
    let range = resume.get(header::RANGE).and_then(|v| v.to_str().ok());
    let Some(range) = range.and_then(|r| r.strip_prefix("bytes=")) else {
        return false;
    };
    // An answer that names no file is believed.
    let is_other = resume.get(header::IF_RANGE).is_some_and(|wanted| {
        let of = [header::ETAG, header::LAST_MODIFIED].map(|name| headers.get(name));
        let mut of = of.into_iter().flatten().peekable();
        of.peek().is_some() && !of.any(|name| name == wanted)
    });
    let place = headers
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok());
    let starts = place.and_then(|p| first_of(p.strip_prefix("bytes ")?));
    match status {
        StatusCode::RANGE_NOT_SATISFIABLE => true,
        StatusCode::PARTIAL_CONTENT => is_other || starts.is_none() || starts != first_of(range),
        _ => false,
    }
}

/// What an app that takes nothing for `STALLED` has to do with the provider's connection: nothing. A file that breaks
/// off is logged with why: its answer has begun, so the app only sees it end.
fn leashed(body: Body) -> Body {
    let body = Leash::new(body, LONGEST, STALLED).map_err(|error| {
        let why = error.to_string();
        // Let go on purpose is no fault of the provider's.
        say_failed(if why == CUT { "let_go" } else { "broke_off" }, &why);
        error
    });
    body.boxed_unsync()
}

/// The log line of a download that did not work, without an address or a key. `at`: how far it came.
fn say_failed(at: &str, why: &str) {
    let reason = crate::log::reason_of(None, None, why);
    crate::log::log(serde_json::json!({ "event": "download_failed", "at": at, "reason": reason }));
}

/// A provider that refuses the file: the app gets its answer as it is, the log says so.
fn say_refused(status: StatusCode) {
    if status.is_client_error() || status.is_server_error() {
        say_failed("provider", &format!("HTTP {}", status.as_u16()));
    }
}

// ── names ───────────────────────────────────────────────────────────────────────

/// Characters a file's name does not keep: those of a path or a drive, control and direction characters.
fn is_unsafe(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        || c.is_control()
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// downloads.ts buildFilename, and the header it goes in: `attachment; filename="<ASCII>"; filename*=UTF-8''<all>`.
pub fn disposition(title: Option<&str>, is_series: bool, id: Option<&str>, ending: &str) -> String {
    let clean = |text: &str| -> String { text.chars().filter(|c| !is_unsafe(*c)).collect() };
    let from_title = title.map(|t| js_trim(&clean(t)).to_string());
    let base = match from_title.filter(|base| !base.is_empty()) {
        Some(base) => base,
        None => {
            let kind = if is_series { "episode" } else { "movie" };
            format!("{kind}_{}", clean(id.unwrap_or("undefined")))
        }
    };
    let base: String = base.chars().take(NAME_MAX).collect();
    let name = format!("{}.{}", js_trim(&base), clean(ending));
    // The plain one: what an old app can read, and nothing it would decode as something else.
    let ascii: String = name
        .chars()
        .map(|c| if c.is_ascii() && c != '%' { c } else { '_' })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        let is_kept = byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte);
        if is_kept {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

// ── the provider ────────────────────────────────────────────────────────────────

/// An address as it is asked for: no fragment, no lone `?`.
fn plain(mut url: Url) -> Url {
    url.set_fragment(None);
    if url.query() == Some("") {
        url.set_query(None);
    }
    url
}

/// Location as Node reads it: each byte a character.
fn location(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::LOCATION)?.as_bytes();
    (!value.is_empty()).then(|| value.iter().map(|b| char::from(*b)).collect())
}

/// What a player says: its name, and nothing of the app but where a resumed download goes on (`resume_of`).
fn player(resume: &HeaderMap) -> HeaderMap {
    let mut headers = resume.clone();
    headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(header::USER_AGENT, HeaderValue::from_static(PLAYER));
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    headers
}

/// Requests to the provider, through the redirects, which can go on after the answer's own turn.
#[derive(Clone)]
struct Hops {
    upstream: Arc<Upstream>,
    facts: Arc<Facts>,
    home_network: bool,
}

impl Hops {
    /// The answer at the end of the redirects, and its address.
    async fn follow(&self, from: &Url, headers: &HeaderMap) -> Result<(Got, Url), Lost> {
        let mut url = from.clone();
        for _ in 0..=REDIRECTS {
            let ask = Ask {
                method: Method::GET,
                url: &url,
                headers: headers.clone(),
                body: None,
                reach: Reach::Relay {
                    home_network: self.home_network,
                },
                first_byte: None,
            };
            let got = self.upstream.open(ask, &self.facts).await;
            let got = got.map_err(Lost::Failed)?;
            let next = got
                .status
                .is_redirection()
                .then_some(&got.headers)
                .and_then(location);
            let Some(next) = next else {
                return Ok((got, url));
            };
            // Dropped before the next hop: its connection closes.
            drop(got);
            let next = url.join(&next).map_err(|_| Lost::BadRedirect)?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err(Lost::BadRedirect);
            }
            url = plain(next);
            // Node's redirects never send an account named in one.
            let _ = url.set_username("");
            let _ = url.set_password(None);
        }
        Err(Lost::TooManyRedirects)
    }
}

/// Why there is no answer, for an app (logSafe.ts publicReason): no host, no address.
fn public_reason(lost: &Lost) -> String {
    let code = match lost {
        Lost::Failed(Failed::Timeout(_)) => {
            return "The provider took too long to answer".into();
        }
        Lost::Failed(Failed::Lookup) => "ENOTFOUND",
        Lost::Failed(Failed::Connect(_)) => "ECONNREFUSED",
        Lost::Failed(Failed::Closed) => "ECONNRESET",
        _ => return "Unexpected error".into(),
    };
    format!("The provider could not be reached ({code})")
}

// ── the answer ──────────────────────────────────────────────────────────────────

/// Pieces as they come.
struct Pieces(mpsc::Receiver<Result<Bytes, BoxError>>);

impl hyper::body::Body for Pieces {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let next = self.get_mut().0.poll_recv(cx);
        next.map(|piece| piece.map(|piece| piece.map(Frame::data)))
    }
}

/// The segments of a playlist, one after the other, until the app goes or one fails: that ends the file
/// broken, not as if this were all of it.
async fn pour(hops: Hops, list: Vec<String>, pipe: mpsc::Sender<Result<Bytes, BoxError>>) {
    let headers = player(&HeaderMap::new());
    for text in list {
        let Some(url) = Url::parse(&text).ok().filter(|u| u.has_host()) else {
            let _ = pipe.send(Err("segment: not an address".into())).await;
            return;
        };
        let step = tokio::select! {
            step = hops.follow(&url, &headers) => step,
            () = pipe.closed() => return,
        };
        let mut got = match step {
            Ok((got, _)) if is_file(got.status) => got,
            Ok((got, _)) => {
                let why = format!("segment: status {}", got.status.as_u16());
                let _ = pipe.send(Err(why.into())).await;
                return;
            }
            Err(lost) => {
                let _ = pipe.send(Err(lost.to_string().into())).await;
                return;
            }
        };
        if is_packed(&got.headers) {
            let read = tokio::select! {
                read = stream_playlist::read(got, PACKED_SEGMENT) => read,
                () = pipe.closed() => return,
            };
            let bytes = match read {
                Read::Whole(bytes) => Bytes::from(bytes),
                Read::Cut | Read::Large | Read::Node(_) => {
                    let why =
                        "segment: packed, and cut short, too large or in a way not known here";
                    let _ = pipe.send(Err(why.into())).await;
                    return;
                }
            };
            for from in (0..bytes.len()).step_by(PIECE) {
                let piece = bytes.slice(from..bytes.len().min(from + PIECE));
                if pipe.send(Ok(piece)).await.is_err() {
                    return;
                }
            }
            drop(bytes);
            // Each piece holds the whole segment: the next one comes when the app has taken them all.
            if pipe.reserve_many(AHEAD).await.is_err() {
                return;
            }
            continue;
        }
        loop {
            let frame = tokio::select! {
                frame = got.body.frame() => frame,
                () = pipe.closed() => return,
            };
            match frame {
                None => break,
                Some(Ok(frame)) => {
                    if let Ok(piece) = frame.into_data()
                        && pipe.send(Ok(piece)).await.is_err()
                    {
                        return;
                    }
                }
                Some(Err(error)) => {
                    let _ = pipe.send(Err(error)).await;
                    return;
                }
            }
        }
    }
}

/// Why a playlist gave no segments.
enum Trouble {
    Node(Left),
    /// For the app, as publicReason says it.
    Said(String),
}

/// shared.ts resolveHlsSegmentUrls: the segments of the playlist at `start`, through the lists it leads to.
async fn segments_of(hops: &Hops, start: &Url, alone: bool) -> Result<Vec<String>, Trouble> {
    let (mut address, mut left) = (start.clone(), PLAYLISTS);
    let headers = player(&HeaderMap::new());
    loop {
        let got = hops.follow(&address, &headers).await;
        let (got, from) = got.map_err(|lost| match lost.for_node() {
            Some(why) => Trouble::Node(why),
            None => Trouble::Said(public_reason(&lost)),
        })?;
        let is_packed = is_packed(&got.headers);
        if is_packed && !alone {
            return Err(Trouble::Node("encoding"));
        }
        if !is_file(got.status) {
            let said = format!("The provider answered HTTP {}", got.status.as_u16());
            return Err(Trouble::Said(said));
        }
        let text = if is_packed {
            match stream_playlist::read(got, PLAYLIST_BYTES).await {
                Read::Whole(bytes) => Bytes::from(bytes),
                Read::Node(why) => return Err(Trouble::Node(why)),
                Read::Cut | Read::Large => return Err(Trouble::Said("Unexpected error".into())),
            }
        } else {
            let text = Limited::new(got.body, PLAYLIST_BYTES).collect().await;
            let text = text.map_err(|_| Trouble::Said("Unexpected error".into()))?;
            text.to_bytes()
        };
        let text = String::from_utf8_lossy(&text).into_owned();
        // Entries are beside where the list came from, after redirects.
        match lines_of(&text, from.as_str()) {
            Lines::Segments(list) => return Ok(list),
            Lines::Another(next) if left > 0 => {
                left -= 1;
                address = Url::parse(&next).map_err(|_| Trouble::Node("command"))?;
            }
            _ => return Err(Trouble::Said("Unexpected error".into())),
        }
    }
}

impl Default for Downloads {
    fn default() -> Downloads {
        Downloads::new()
    }
}

impl Downloads {
    pub fn new() -> Downloads {
        Downloads {
            upstream: Upstream::new(Arc::default(), LIMITS),
            direct: environment_is_direct(),
            alone: crate::rust_switch::is_on(),
        }
    }

    /// The answer to a request `is_asked` knows, or why it is left to Node. `portal`: the provider, when
    /// this process asks it (provider_side.rs).
    pub async fn answer<P: Portal>(
        &self,
        ctx: &Ctx<'_>,
        portal: Option<&P>,
    ) -> Result<Answered, Left> {
        let started = Instant::now();
        let headers = ctx.request.headers;
        let has_body = headers.contains_key(header::TRANSFER_ENCODING)
            || headers
                .get(header::CONTENT_LENGTH)
                .is_some_and(|v| v.as_bytes() != b"0");
        if ctx.path != PATH || has_body || ctx.query.is_some_and(|q| q.contains("__proto__")) {
            return Err("shape");
        }
        if !hapi_bytes::is_readable(headers) {
            return Err("headers");
        }
        // An install behind a proxy, or with its own certificates, reaches the provider as Node does.
        if ctx.direct_links && !(self.direct && ctx.facts.direct) {
            return Err("proxy");
        }
        let line = RequestLine {
            method: ctx.request.method,
            path: ctx.path,
            query: ctx.query,
        };
        let token = line.token().ok_or("token")?;
        let entry = match ctx.tokens.resolve(&token, ctx.ip, now_ms()) {
            Found::Entry(entry) => entry,
            Found::Unknown => return Err("token"),
            refused => {
                let response = error(ctx, StatusCode::UNAUTHORIZED, "Unauthorized");
                return Ok(Answered {
                    response: logged(ctx, started, response),
                    event: refusal(&refused, ctx.path, ctx.ip, ctx.agent),
                });
            }
        };
        let payload = serde_json::from_str::<Value>(&entry.resource);
        let Ok(payload) = payload else {
            let response = error(ctx, StatusCode::BAD_REQUEST, "Invalid token");
            return Ok(done(ctx, started, response));
        };
        // `null` makes Node fail on the first property; any other value has none.
        if payload.is_null() {
            return Err("odd_value");
        }
        let target = Target::of(&payload)?;
        let resume = resume_of(ctx);
        let response = if target.id.is_none() && target.path.is_none() {
            error(ctx, StatusCode::BAD_REQUEST, "Missing path or id parameter")
        } else if !ctx.direct_links {
            // None: a portal this process does not ask.
            let portal = portal.ok_or("provider")?;
            self.open_portal_file(ctx, &target, portal, &resume).await?
        } else if target.path.is_some() {
            // No route makes such a token any more.
            return Err("path");
        } else {
            self.open_link(ctx, &target, &resume).await?
        };
        Ok(done(ctx, started, response))
    }

    /// A portal's file: provider_downloads.rs opens it.
    async fn open_portal_file<P: Portal>(
        &self,
        ctx: &Ctx<'_>,
        target: &Target,
        portal: &P,
        resume: &HeaderMap,
    ) -> Result<Response<Body>, Left> {
        let mut found = portal.file(&target.asked(resume)).await;
        let is_no_use =
            |file: &Response<Body>| must_start_over(file.status(), file.headers(), resume);
        if matches!(&found, Ok(Some(file)) if is_no_use(file)) {
            // Its connection ends before the next begins.
            drop(found);
            found = portal.file(&target.asked(&HeaderMap::new())).await;
        }
        let file = match found {
            Ok(Some(file)) => file,
            Ok(None) => {
                let message = "Failed to resolve stream link for download";
                say_failed("start", "the portal has no such file");
                return Ok(error(ctx, StatusCode::NOT_FOUND, message));
            }
            Err(why) if is_not_asked(&why) => return Err("provider"),
            Err(why) => {
                say_failed("start", &why);
                return Ok(failed(ctx, "Unexpected error"));
            }
        };
        say_refused(file.status());
        let (mut parts, body) = file.into_parts();
        let ending = parts.headers.remove(ENDING);
        let ending = ending.and_then(|e| e.to_str().ok().map(String::from));
        let ending = ending.unwrap_or_else(|| "mp4".into());
        let headers = for_app(&parts.headers, target, &ending);
        let made = Made {
            status: parts.status,
            fixed: true,
            headers,
            payload: Payload::Stream(leashed(body)),
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }

    /// Xtream and M3U: the link the token holds.
    async fn open_link(
        &self,
        ctx: &Ctx<'_>,
        target: &Target,
        resume: &HeaderMap,
    ) -> Result<Response<Body>, Left> {
        let Some(cmd) = &target.cmd else {
            say_failed("start", "the link names no file");
            return Ok(error(
                ctx,
                StatusCode::NOT_FOUND,
                "Failed to resolve playUrl",
            ));
        };
        let url = Url::parse(cmd).map_err(|_| "command")?;
        if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
            return Err("command");
        }
        if crate::upstream::has_account(&url) && !crate::rust_switch::is_on() {
            return Err("account");
        }
        let hops = Hops {
            upstream: self.upstream.clone(),
            facts: Arc::new(ctx.facts.clone()),
            home_network: ctx.home_network,
        };
        if cmd.contains(".m3u8") {
            return self.open_playlist(ctx, target, &hops, &url).await;
        }
        let mut found = hops.follow(&url, &player(resume)).await;
        let is_no_use =
            matches!(&found, Ok((got, _)) if must_start_over(got.status, &got.headers, resume));
        if is_no_use {
            // Its connection ends before the next begins.
            drop(found);
            found = hops.follow(&url, &player(&HeaderMap::new())).await;
        }
        let got = match found {
            Ok((got, _)) => got,
            Err(lost) => {
                if let Some(why) = lost.for_node() {
                    return Err(why);
                }
                say_failed("start", &lost.to_string());
                return Ok(failed(ctx, &public_reason(&lost)));
            }
        };
        let has_body = !matches!(
            got.status,
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
        );
        let is_packed = has_body && is_packed(&got.headers);
        if is_packed && !self.alone {
            return Err("encoding");
        }
        if got.headers.contains_key(header::TRANSFER_ENCODING)
            && got.headers.contains_key(header::CONTENT_LENGTH)
        {
            return Err("http");
        }
        say_refused(got.status);
        let ending = ending_of(cmd);
        let ending = ending.to_str().unwrap_or("mp4");
        let mut from = HeaderMap::new();
        for name in PASSED_ON {
            if let Some(value) = got.headers.get(&name).filter(|v| !v.is_empty()) {
                from.insert(name, value.clone());
            }
        }
        let mut headers = for_app(&from, target, ending);
        if is_packed && let Some(coding) = got.headers.get(header::CONTENT_ENCODING) {
            headers.insert(header::CONTENT_ENCODING, coding.clone());
        }
        let made = Made {
            status: got.status,
            fixed: true,
            headers,
            payload: Payload::Stream(leashed(got.body.boxed_unsync())),
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }

    /// An HLS link: its segments, as one file.
    async fn open_playlist(
        &self,
        ctx: &Ctx<'_>,
        target: &Target,
        hops: &Hops,
        url: &Url,
    ) -> Result<Response<Body>, Left> {
        let list = match segments_of(hops, url, self.alone).await {
            Ok(list) => list,
            Err(Trouble::Node(why)) => return Err(why),
            Err(Trouble::Said(said)) => {
                say_failed("start", &said);
                return Ok(failed(ctx, &said));
            }
        };
        let (pipe, pieces) = mpsc::channel(AHEAD);
        tokio::spawn(pour(hops.clone(), list, pipe));
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
        let name = disposition(
            target.title.as_deref(),
            target.is_series,
            target.id.as_deref(),
            "ts",
        );
        if let Ok(value) = HeaderValue::from_str(&name) {
            headers.insert(header::CONTENT_DISPOSITION, value);
        }
        let made = Made {
            status: StatusCode::OK,
            fixed: true,
            headers,
            payload: Payload::Stream(leashed(Pieces(pieces).boxed_unsync())),
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }
}

/// The provider's headers a download keeps (not its own file name: that is often a quality, not the
/// title), and the name made from the title.
fn for_app(from: &HeaderMap, target: &Target, ending: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for name in PASSED_ON {
        if let Some(value) = from.get(&name).filter(|v| !v.is_empty()) {
            headers.insert(name, value.clone());
        }
    }
    let name = disposition(
        target.title.as_deref(),
        target.is_series,
        target.id.as_deref(),
        ending,
    );
    if let Ok(value) = HeaderValue::from_str(&name) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers
}

fn error(ctx: &Ctx<'_>, status: StatusCode, message: &str) -> Response<Body> {
    let json = format!("{{\"error\":{}}}", Value::from(message));
    api::answer(&ctx.request, ctx.stamp, status, json)
}

/// The route's own 500: what went wrong, for the app.
fn failed(ctx: &Ctx<'_>, detail: &str) -> Response<Body> {
    let json = format!(
        "{{\"error\":\"Failed to proxy download\",\"detail\":{}}}",
        Value::from(detail)
    );
    api::answer(
        &ctx.request,
        ctx.stamp,
        StatusCode::INTERNAL_SERVER_ERROR,
        json,
    )
}

fn done(ctx: &Ctx<'_>, started: Instant, response: Response<Body>) -> Answered {
    Answered {
        response: logged(ctx, started, response),
        event: None,
    }
}

#[cfg(test)]
#[path = "downloads_tests.rs"]
mod tests;
