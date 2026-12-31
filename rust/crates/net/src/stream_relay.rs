//! The byte relays: GET and HEAD /api/proxy/stream and /api/proxy (routes/streaming/proxy.ts), the
//! routes films, episodes, segments and keys are played through. What a playlist holds is rewritten
//! in stream_playlist.rs. rust/tests/cases/stream-relay.json is recorded from the Node routes.
//!
//! What must stay true:
//! - **Nothing is collected.** A body goes on as it arrives and is asked for more only when the app
//!   takes it; one stream holds a few buffers of `VIDEO.buffer` bytes, whatever its size.
//! - **When the app leaves, the provider's connection closes at once** (the answer's body is
//!   dropped): providers count connections. A part cut out of a longer body closes it as well.
//! - **Every hop is checked** (upstream.rs `Reach::Relay`), and gets the same headers. The app's own
//!   headers stay here, except its Range.
//! - **The provider is not named to the app.** Node hands on every header of the provider's answer
//!   (hapi does, whatever proxy.ts lists): cookies, `Location`, `Alt-Svc`. Here only KEPT go on.
//! - The log and Node's counts get a host, never an address. "Now watching", played and failed go
//!   through stream_events.rs, the log lines through access_log.rs in Node's words; the access line
//!   comes when the stream has ended, as Node's does.
//!
//! Left to Node: a token not known here, a portal command, an account in the address, bodies packed
//! with a coding (Node unpacks them), TLS or HTTP this cannot speak, conditions and ranges hapi reads
//! in its own way (hapi_bytes.rs), installs with an outbound proxy. Where that is known only after
//! the provider answered, its host is remembered for that kind of file, so that the next
//! requests are not made twice.

use crate::access_log::{AccessLog, logged_query};
use crate::api::{self, Stamp};
use crate::body::Body;
use crate::env_file::is_alone;
use crate::hapi_bytes::{self, End, Made, Payload};
use crate::security::Event;
use crate::stream_events::{StreamEvents, refusal};
use crate::stream_tokens::{Entry, Found, Part, RequestLine, StreamTokens, Token};
use crate::time::now_ms;
use crate::upstream::{Ask, Facts, Failed, Got, Limits, Reach, Resolver, Upstream};
use http_body_util::BodyExt;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use url::Url;

/// A viewer who watches slowly, or pauses, holds a place for hours, so there are many. Node has no
/// limits here: these only stop a runaway, and past them a request is Node's.
pub const VIDEO: Limits = Limits {
    per_host: 512,
    total: 1024,
    title_case: true,
    idle_per_host: 8,
    // Longer than a segment lasts: the next one finds the connection.
    idle_for: Duration::from_secs(15),
    turn: Duration::from_secs(5),
    connect: Duration::from_secs(60),
    // Node waits for ever. The app gives up, and leaves, long before.
    first_byte: Duration::from_secs(600),
    silent: Duration::from_secs(900),
    buffer: 64 * 1024,
};

/// follow-redirects' own limit, which axios leaves as it is.
const REDIRECTS: usize = 21;
/// How long a host is left to Node for one kind of file, and how many are remembered.
const ODD_FOR: Duration = Duration::from_secs(600);
const ODD_MAX: usize = 256;
/// How long, and how many of, the films that only their size told are remembered.
const FILM_FOR: Duration = Duration::from_secs(600);
const FILMS_MAX: usize = 200;

pub const PLAYER: &str = "VLC/3.0.16 LibVLC/3.0.16";
/// What axios offers (for playlists; bytes are asked for as they are).
pub const CODINGS: &str = "gzip, compress, deflate, br";

/// The provider's headers an app gets.
const KEPT: [HeaderName; 16] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONTENT_RANGE,
    header::ACCEPT_RANGES,
    header::DATE,
    header::LAST_MODIFIED,
    header::ETAG,
    header::CACHE_CONTROL,
    header::EXPIRES,
    header::AGE,
    header::VARY,
    header::PRAGMA,
    header::CONTENT_DISPOSITION,
    header::CONTENT_LANGUAGE,
    header::CONTENT_ENCODING,
    header::RETRY_AFTER,
];
/// Of these Node keeps the first; the others it joins.
const FIRST: [HeaderName; 7] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::LAST_MODIFIED,
    header::ETAG,
    header::EXPIRES,
    header::AGE,
    header::RETRY_AFTER,
];

/// Names /api/proxy relays without asking what they are.
const FILES: [&str; 15] = [
    ".mp4", ".mkv", ".ts", ".avi", ".mov", ".flv", ".wmv", ".m4v", ".3gp", ".mpg", ".mpeg",
    ".m2ts", ".mp3", ".aac", ".m4a",
];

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
    /// config/server.ts directLinks(): the stamp's `isPortal` is false.
    pub direct_links: bool,
    /// Setting `homeNetworkStreams`.
    pub home_network: bool,
    /// Settings `apiRetries` and `apiTimeoutMs`.
    pub retries: u32,
    pub timeout: Duration,
    pub tokens: &'a StreamTokens,
    pub events: &'a StreamEvents,
    pub access_log: &'a Arc<AccessLog>,
}

impl Ctx<'_> {
    /// `timeout` as axios reads it: 0 is no limit.
    pub fn limit(&self) -> Duration {
        if self.timeout.is_zero() {
            VIDEO.first_byte
        } else {
            self.timeout
        }
    }
}

pub struct Answered {
    /// Logs itself when it has been sent.
    pub response: Response<Body>,
    /// The security event to record.
    pub event: Option<Event>,
}

pub struct Relays {
    upstream: Arc<Upstream>,
    /// This process's environment lets Node connect as this does.
    direct: bool,
    /// Playlists are rewritten here too (else only bytes are relayed).
    playlists: bool,
    odd: Mutex<HashMap<String, Odd>>,
    /// Addresses that are films though nothing but their size says so, and since when that is known.
    films: Mutex<HashMap<String, Instant>>,
    asked: Mutex<Outbound>,
    /// The first wait before a retry.
    pub pace: Duration,
}

/// A host that gave, for one kind of file, what Node reads better.
struct Odd {
    since: Instant,
    /// Else it takes a second time: one answer that is not HTTP may be an accident.
    is_sure: bool,
}

/// Requests made since Node was last told (services/outboundTraffic.ts, RequestMetrics.ts).
#[derive(Default)]
struct Outbound {
    /// To the portal's own host, and to others.
    portal: u64,
    other: u64,
    /// When the portal last answered (0: not since).
    portal_answered: u64,
    /// For a live channel, by whether there was an answer and its status.
    live: BTreeMap<(bool, Option<u16>), u64>,
}

/// What an address is asked for as. What Node reads better is remembered for each apart: a film's
/// playlist says nothing about a live channel or a segment on the same host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// Bytes of a film, or a part of a stream.
    File,
    /// A film's playlist.
    Film,
    /// A live channel's second playlist: remembered by its whole address, so no other channel moves.
    Nested,
    /// A live channel's own playlists.
    Live,
    /// A live channel's segments.
    Segment,
}

/// Whether a request is for one of the two routes; `answer` may still leave it.
pub fn is_asked(method: &Method, path: &str) -> bool {
    (*method == Method::GET || *method == Method::HEAD)
        && (path == "/api/proxy/stream" || path == "/api/proxy")
}

/// One request, from its token on.
pub struct Play<'a> {
    pub ctx: &'a Ctx<'a>,
    pub token: Token,
    pub entry: Arc<Entry>,
    /// The entry's resource.
    pub url: Url,
    pub used_as: Use,
    /// The route's name in Node's log.
    pub route: &'static str,
    started: Instant,
}

/// Why there is no answer from the provider.
pub enum Lost {
    Failed(Failed),
    TooManyRedirects,
    /// A redirect to something else than an http address.
    BadRedirect,
}

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Lost::Failed(failed) => write!(f, "{failed}"),
            Lost::TooManyRedirects => f.write_str("Maximum number of redirects exceeded"),
            Lost::BadRedirect => f.write_str("redirected to no http address"),
        }
    }
}

impl Lost {
    /// Node may do better: why the request is left to it.
    pub fn for_node(&self) -> Option<&'static str> {
        match self {
            Lost::Failed(Failed::Tls(_)) => Some("tls"),
            Lost::Failed(Failed::Http) => Some("http"),
            Lost::Failed(Failed::Busy) => Some("busy"),
            Lost::Failed(Failed::Address(_)) => Some("address"),
            _ => None,
        }
    }
}

/// proxy.ts assertHttpUrl.
fn is_address(resource: &str) -> bool {
    Url::parse(resource).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// proxy.ts: a portal's command ("ffmpeg http://localhost/…") is no address. The live route plays it, by a link of its
/// own that counts as the same play.
fn live_link(tokens: &StreamTokens, token: &Token, entry: &Entry) -> String {
    let meta = tokens.child(token, entry);
    let own = crate::stream_tokens::Own::default();
    let link = tokens.mint(&entry.resource, &entry.user, None, &meta, own, now_ms());
    format!("/live.m3u8?t={}", link.hex())
}

/// An address as it is asked for: no fragment, no lone `?`.
fn plain(mut url: Url) -> Url {
    url.set_fragment(None);
    if url.query() == Some("") {
        url.set_query(None);
    }
    url
}

/// Host and port, as Node's hostLabel names an address.
pub fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

/// "Now watching"'s key for a stream: its folder (segments lie side by side in one).
fn folder_of(url: &Url) -> String {
    let path = url.path();
    let folder = path.rfind('/').map_or(path, |at| &path[..at]);
    format!("{}{folder}", url.origin().ascii_serialization())
}

/// Location as Node reads it: each byte a character. None when it is absent or empty.
fn location(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::LOCATION)?.as_bytes();
    (!value.is_empty()).then(|| value.iter().map(|b| char::from(*b)).collect())
}

/// Codings axios unpacks.
pub fn is_packed(headers: &HeaderMap) -> bool {
    let coding = headers.get(header::CONTENT_ENCODING);
    let coding = coding.and_then(|v| v.to_str().ok()).unwrap_or("");
    [
        "gzip",
        "x-gzip",
        "compress",
        "x-compress",
        "deflate",
        "br",
        "zstd",
    ]
    .iter()
    .any(|c| coding.eq_ignore_ascii_case(c))
}

/// The provider's headers for the app; `part`: what the token is for.
fn kept(from: &HeaderMap, part: Option<Part>) -> HeaderMap {
    let mut headers = HeaderMap::with_capacity(KEPT.len() + 2);
    for name in KEPT {
        let mut values = from.get_all(&name).iter().filter(|v| !v.is_empty());
        let Some(first) = values.next() else {
            continue;
        };
        let mut value = first.clone();
        if !FIRST.contains(&name) {
            for more in values {
                let joined = [value.as_bytes(), b", ", more.as_bytes()].concat();
                value = HeaderValue::from_bytes(&joined).unwrap_or(value);
            }
        }
        headers.insert(name, value);
    }
    // A provider may change the key behind the same address, so no copy of it is kept.
    if part == Some(Part::Key) {
        let kind = HeaderValue::from_static("application/octet-stream");
        headers.insert(header::CONTENT_TYPE, kind);
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type, Range"),
    );
    headers
}

impl Relays {
    /// `playlists`: false leaves them, and all that is not known to be a file, to Node.
    pub fn new(resolver: Arc<Resolver>, playlists: bool) -> Self {
        let upstream = Upstream::new(resolver, VIDEO);
        Self::with(
            upstream,
            crate::upstream::environment_is_direct(),
            playlists,
        )
    }

    pub fn with(upstream: Arc<Upstream>, direct: bool, playlists: bool) -> Self {
        Relays {
            upstream,
            direct,
            playlists,
            odd: Mutex::default(),
            films: Mutex::default(),
            asked: Mutex::default(),
            pace: Duration::from_secs(1),
        }
    }

    /// Its connections, for others who ask for a stream.
    pub fn upstream(&self) -> Arc<Upstream> {
        self.upstream.clone()
    }

    /// For Node's `POST /__front/outbound`: `{counts: {<kind>: n}, portalAnsweredAt: ms | null, live:
    /// [{ok, status: n | null, n}]}` since the last call; None when nothing happened.
    pub fn outbound(&self) -> Option<serde_json::Value> {
        let asked = std::mem::take(&mut *self.outbound_so_far());
        // What was asked before the last call may have been answered since.
        let is_quiet = asked.portal + asked.other + asked.portal_answered == 0;
        if is_quiet && asked.live.is_empty() {
            return None;
        }
        let mut counts = serde_json::Map::new();
        for (kind, count) in [
            ("portal other", asked.portal),
            ("stream or other", asked.other),
        ] {
            if count > 0 {
                counts.insert(kind.into(), count.into());
            }
        }
        let live = asked
            .live
            .iter()
            .map(|((ok, status), n)| serde_json::json!({ "ok": ok, "status": status, "n": n }));
        Some(serde_json::json!({
            "counts": counts,
            "portalAnsweredAt": (asked.portal_answered > 0).then_some(asked.portal_answered),
            "live": live.collect::<Vec<_>>(),
        }))
    }

    fn outbound_so_far(&self) -> MutexGuard<'_, Outbound> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A request for a live channel's playlist or segment ended (RequestMetrics.ts).
    pub fn count_live(&self, ok: bool, status: Option<u16>) {
        *self.outbound_so_far().live.entry((ok, status)).or_default() += 1;
    }

    /// Whether requests of this form can be answered here at all, before their token is looked at.
    pub fn takes(&self, ctx: &Ctx<'_>) -> Result<(), &'static str> {
        let headers = ctx.request.headers;
        if !self.direct || !ctx.facts.direct {
            return Err("proxy");
        }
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
        Ok(())
    }

    /// The address a token stands for, when it is one that is asked for here.
    pub fn address_of(
        &self,
        resource: &str,
        used_as: impl FnOnce(&Url) -> Use,
    ) -> Result<Url, &'static str> {
        let url = plain(Url::parse(resource).map_err(|_| "command")?);
        if !matches!(url.scheme(), "http" | "https") {
            return Err("command");
        }
        if crate::upstream::has_account(&url) && !is_alone() {
            return Err("account");
        }
        if self.is_odd(&url, used_as(&url)) {
            return Err("odd_host");
        }
        Ok(url)
    }

    /// The answer to a request `is_asked` knows, or why it is left to Node (left_to_node.rs).
    pub async fn answer(&self, ctx: &Ctx<'_>) -> Result<Answered, &'static str> {
        let started = Instant::now();
        self.takes(ctx)?;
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
                let json = r#"{"error":"Unauthorized"}"#.to_string();
                let response = api::answer(&ctx.request, ctx.stamp, StatusCode::UNAUTHORIZED, json);
                return Ok(Answered {
                    response: logged(ctx, started, response),
                    event: refusal(&refused, ctx.path, ctx.ip, ctx.agent),
                });
            }
        };
        let is_stream = ctx.path == "/api/proxy/stream";
        let is_nested = entry.own.part == Some(Part::Playlist);
        let used_as = |url: &Url| {
            let name = url.path().to_ascii_lowercase();
            if is_stream || FILES.iter().any(|f| name.ends_with(f)) {
                Use::File
            } else if is_nested {
                Use::Nested
            } else {
                Use::Film
            }
        };
        if !is_stream && is_alone() && !is_address(&entry.resource) {
            // Node sends the app on itself, where there is one.
            let place = live_link(ctx.tokens, &token, &entry);
            let response = api::moved(&ctx.request, ctx.stamp, &place);
            return Ok(Answered {
                response: logged(ctx, started, response),
                event: None,
            });
        }
        let url = self.address_of(&entry.resource, used_as)?;
        let play = Play {
            ctx,
            token,
            entry,
            used_as: used_as(&url),
            url,
            route: if is_stream { "/proxy/stream" } else { "/proxy" },
            started,
        };
        let response = if play.used_as == Use::File {
            self.bytes(&play, vec![play.arrow()]).await?
        } else if self.playlists {
            crate::stream_playlist::answer(self, &play).await?
        } else {
            return Err("playlist");
        };
        Ok(Answered {
            response,
            event: None,
        })
    }

    /// proxy.ts handleProxyStream. `lines`: what the log says before the answer; they are written
    /// once it is certain that the answer is made here.
    pub async fn bytes(
        &self,
        play: &Play<'_>,
        lines: Vec<String>,
    ) -> Result<Response<Body>, &'static str> {
        let ctx = play.ctx;
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        headers.insert(header::USER_AGENT, HeaderValue::from_static(PLAYER));
        play.add_referer(&mut headers)?;
        if let Some(range) = ctx.request.headers.get(header::RANGE)
            && !range.is_empty()
        {
            headers.insert(header::RANGE, range.clone());
        }
        // Not as Node, which offers what axios unpacks (but for a key): packed bytes would have to be
        // asked for again there, and some links work once.
        let as_they_are = HeaderValue::from_static("identity");
        headers.insert(header::ACCEPT_ENCODING, as_they_are);
        play.touch();
        let got = match self
            .follow(ctx, Method::GET, &play.url, &headers, VIDEO.first_byte)
            .await
        {
            Ok((got, _)) => got,
            Err(lost) => {
                if let Some(why) = lost.for_node() {
                    self.leave(play, why);
                    return Err(why);
                }
                play.say(lines);
                return Ok(play.failed(None, &lost.to_string(), &lost.to_string()));
            }
        };
        self.passed(play, got, lines).await
    }

    /// The same once the provider has answered.
    pub async fn passed(
        &self,
        play: &Play<'_>,
        got: Got,
        lines: Vec<String>,
    ) -> Result<Response<Body>, &'static str> {
        let Play { ctx, entry, .. } = play;
        let part = entry.own.part;
        let status = got.status;
        let is_error = status.as_u16() >= 400;
        let made = self.pass_on(&play.url, play.used_as, got, part)?;
        let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
        // Before the body: that it plays, or fails, is known by now.
        if is_error {
            let error = format!("Upstream returned HTTP {}", status.as_u16());
            let status = Some(status.as_u16());
            let asked = Some(&*entry.resource);
            ctx.events
                .failed(&play.token, entry, status, &error, asked, now_ms());
        } else if part.is_none() {
            ctx.events.succeeded(&play.token, entry, now_ms());
        }
        play.say(lines);
        Ok(play.logged(response))
    }

    /// The provider's answer as it goes on to the app; `url`: what was asked first.
    pub fn pass_on(
        &self,
        url: &Url,
        used_as: Use,
        got: Got,
        part: Option<Part>,
    ) -> Result<Made, &'static str> {
        let status = got.status;
        let has_body = !matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED);
        let is_error = status.as_u16() >= 400;
        let is_packed = has_body && is_packed(&got.headers);
        let odd = if is_packed && !is_error {
            Some("encoding")
        } else if got.headers.contains_key(header::TRANSFER_ENCODING)
            && got.headers.contains_key(header::CONTENT_LENGTH)
        {
            Some("http") // Node refuses such an answer.
        } else {
            None
        };
        if let Some(why) = odd {
            // An error page says nothing about the host's files.
            if status.is_success() {
                self.leave_host(url, used_as, why);
            }
            return Err(why);
        }
        self.reads_well(url, used_as);
        let mut headers = kept(&got.headers, part);
        let payload = if is_packed {
            // An error page no player shows: without it, rather than ask a provider that refuses again.
            for name in [header::CONTENT_ENCODING, header::CONTENT_LENGTH] {
                headers.remove(name);
            }
            drop(got.body);
            Payload::Stream(crate::body::empty())
        } else {
            Payload::Stream(got.body.boxed_unsync())
        };
        Ok(Made {
            status,
            fixed: true,
            headers,
            payload,
        })
    }

    /// The answer at the end of the redirects, and its address. `first_byte` is for each hop.
    pub async fn follow(
        &self,
        ctx: &Ctx<'_>,
        method: Method,
        url: &Url,
        headers: &HeaderMap,
        first_byte: Duration,
    ) -> Result<(Got, Url), Lost> {
        let portal = Url::parse(&ctx.facts.base).ok();
        let is_portal = portal.is_some_and(|portal| portal.host() == url.host());
        {
            let mut asked = self.outbound_so_far();
            let count = if is_portal {
                &mut asked.portal
            } else {
                &mut asked.other
            };
            *count += 1;
        }
        let found = self
            .follow_from(ctx, method, url, headers, first_byte)
            .await;
        if is_portal && found.is_ok() {
            self.outbound_so_far().portal_answered = now_ms();
        }
        found
    }

    async fn follow_from(
        &self,
        ctx: &Ctx<'_>,
        method: Method,
        url: &Url,
        headers: &HeaderMap,
        first_byte: Duration,
    ) -> Result<(Got, Url), Lost> {
        let mut url = url.clone();
        for _ in 0..=REDIRECTS {
            let ask = Ask {
                method: method.clone(),
                url: &url,
                headers: headers.clone(),
                body: None,
                reach: Reach::Relay {
                    home_network: ctx.home_network,
                },
                first_byte: Some(first_byte),
            };
            let got = self.upstream.open(ask, ctx.facts).await;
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

    /// A host, for one use and one kind of file.
    fn kind_of(url: &Url, used_as: Use) -> String {
        if used_as == Use::Nested {
            return url.to_string();
        }
        let file = url.path().rsplit('/').next().unwrap_or("");
        let end = file.rsplit_once('.').map_or("", |(_, end)| end);
        let end: String = end.chars().take(8).collect();
        format!("{used_as:?} {} {end}", host_of(url))
    }

    /// Remembers that Node answers better for this, unless it passes by itself.
    pub fn leave(&self, play: &Play<'_>, why: &'static str) {
        self.leave_host(&play.url, play.used_as, why);
    }

    pub fn leave_host(&self, url: &Url, used_as: Use, why: &'static str) {
        // Without Node nobody else reads it better: the next request tries again.
        if is_alone() || matches!(why, "busy" | "address") {
            return;
        }
        let mut odd = self.odd.lock().unwrap_or_else(PoisonError::into_inner);
        if odd.len() >= ODD_MAX {
            odd.retain(|_, odd| odd.since.elapsed() < ODD_FOR);
        }
        let kind = Self::kind_of(url, used_as);
        let is_second = odd.get(&kind).is_some_and(|o| o.since.elapsed() < ODD_FOR);
        if odd.len() < ODD_MAX || is_second {
            let since = Instant::now();
            let is_sure = why != "http" || is_second;
            odd.insert(kind, Odd { since, is_sure });
        }
    }

    /// An answer that could be read: what went wrong once before was an accident.
    pub fn reads_well(&self, url: &Url, used_as: Use) {
        let mut odd = self.odd.lock().unwrap_or_else(PoisonError::into_inner);
        if !odd.is_empty() {
            let kind = Self::kind_of(url, used_as);
            if odd.get(&kind).is_some_and(|o| !o.is_sure) {
                odd.remove(&kind);
            }
        }
    }

    /// Remembers for a while that this address is a film: who seeks in it asks for its bytes at once.
    pub fn keep_film(&self, url: &Url) {
        let mut films = self.films.lock().unwrap_or_else(PoisonError::into_inner);
        if films.len() >= FILMS_MAX {
            films.retain(|_, since| since.elapsed() < FILM_FOR);
        }
        if films.len() < FILMS_MAX {
            films.insert(url.to_string(), Instant::now());
        }
    }

    /// It answered with something else.
    pub fn forget_film(&self, url: &Url) {
        let mut films = self.films.lock().unwrap_or_else(PoisonError::into_inner);
        films.remove(url.as_str());
    }

    pub fn is_film(&self, url: &Url) -> bool {
        let films = self.films.lock().unwrap_or_else(PoisonError::into_inner);
        !films.is_empty()
            && films
                .get(url.as_str())
                .is_some_and(|since| since.elapsed() < FILM_FOR)
    }

    fn is_odd(&self, url: &Url, used_as: Use) -> bool {
        let odd = self.odd.lock().unwrap_or_else(PoisonError::into_inner);
        !odd.is_empty()
            && odd
                .get(&Self::kind_of(url, used_as))
                .is_some_and(|o| o.is_sure && o.since.elapsed() < ODD_FOR)
    }
}

impl Play<'_> {
    /// "Now watching". A key or an init segment belongs to a stream that is seen by its own parts.
    pub fn touch(&self) {
        if self.entry.own.part.is_none() {
            let resource = folder_of(&self.url);
            let ctx = self.ctx;
            ctx.events.touch("proxy", ctx.ip, &resource, &self.entry);
        }
    }

    /// The line both routes start with.
    pub fn arrow(&self) -> String {
        let host = host_of(&self.url);
        format!("[{}] {} → {host}", self.route, self.ctx.ip)
    }

    pub fn say(&self, lines: Vec<String>) {
        for line in lines {
            self.ctx.access_log.line(line);
        }
    }

    /// The token's referer. Node could not send one that is no header, and answers with an error.
    pub fn add_referer(&self, headers: &mut HeaderMap) -> Result<(), &'static str> {
        if let Some(referer) = self.entry.referer.as_deref().filter(|r| !r.is_empty()) {
            let value = HeaderValue::from_str(referer).map_err(|_| "referer")?;
            headers.insert(header::REFERER, value);
        }
        Ok(())
    }

    /// The route's own error: counted, logged, and answered without a reason. `status`: the
    /// provider's, when it answered; `reason`: for the log.
    pub fn failed(&self, status: Option<u16>, error: &str, reason: &str) -> Response<Body> {
        let host = host_of(&self.url);
        self.say(vec![format!("[{}] {host} failed: {reason}", self.route)]);
        let asked = Some(&*self.entry.resource);
        self.ctx
            .events
            .failed(&self.token, &self.entry, status, error, asked, now_ms());
        let message = if self.route == "/proxy/stream" {
            "Internal Server Error"
        } else {
            "Failed to proxy playlist"
        };
        self.error(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    pub fn error(&self, status: StatusCode, message: &str) -> Response<Body> {
        let json = format!("{{\"error\":\"{message}\"}}");
        let ctx = self.ctx;
        self.logged(api::answer(&ctx.request, ctx.stamp, status, json))
    }

    pub fn logged(&self, response: Response<Body>) -> Response<Body> {
        logged(self.ctx, self.started, response)
    }
}

/// The answer with its access line, written when it has been sent: hapi's status for one cut off
/// by the provider (500) or left by the app (499), which have no time.
pub fn logged(ctx: &Ctx<'_>, started: Instant, response: Response<Body>) -> Response<Body> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream_tokens::{Meta, Own};
    use crate::testing::relay::Provider;
    use crate::testing::{Setup, follow_events, lines_of, log_of, set_up, sha1, words};
    use portalcast_base::testing::side_by_side;
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    /// Headers of the provider's that Node hands on and this does not.
    const NOT_KEPT: [&str; 7] = [
        "server",
        "set-cookie",
        "x-upstream",
        "via",
        "link",
        "content-location",
        "alt-svc",
    ];

    fn recorded() -> Value {
        let file = portalcast_base::testing::cases().join("stream-relay.json");
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    /// The recorded token, as Node hands it over.
    fn token_of(case: &Value, tokens: &StreamTokens) -> Token {
        let id = format!(
            "{:032x}",
            case["meta"]["itemId"]
                .as_str()
                .map_or(1, |i| { i.parse::<u32>().unwrap() + 1 })
        );
        let mut entry = case["meta"].clone();
        entry["id"] = id.clone().into();
        entry["resource"] = case["resource"].clone();
        entry["userLabel"] = "viewer@example.org".into();
        if case["referer"].is_string() {
            entry["referer"] = case["referer"].clone();
        }
        let how = case["how"].as_str();
        let seen = if how == Some("ended") { 0 } else { now_ms() };
        entry["createdAt"] = seen.into();
        entry["lastSeen"] = seen.into();
        if how == Some("foreign") {
            entry["firstIp"] = "203.0.113.77".into();
        }
        let given = serde_json::json!({ "tokens": [entry], "seen": {} });
        let answer = tokens.put(&given).unwrap();
        assert_eq!(answer["refused"], serde_json::json!([]));
        Token::parse(&id).unwrap()
    }

    #[test]
    fn a_portals_command_is_sent_to_the_live_route() {
        let resource = "ffmpeg http://localhost/ch/12_";
        assert!(!is_address(resource) && !is_address("/media/12.mpg"));
        assert!(is_address("HTTPS://cdn.invalid/a.ts"));
        let tokens = StreamTokens::default();
        let case = serde_json::json!({
            "resource": resource, "meta": { "kind": "movie", "itemId": "7", "itemType": "movie", "label": "Amber Tide", "profileId": 1 },
        });
        let token = token_of(&case, &tokens);
        let found =
            |id: &str| match tokens.resolve(&Token::parse(id).unwrap(), "127.0.0.1", now_ms()) {
                Found::Entry(entry) => entry,
                _ => panic!("a link to nothing"),
            };
        let place = live_link(&tokens, &token, &found(&token.hex()));
        let id = place.strip_prefix("/live.m3u8?t=").unwrap();
        assert_ne!(id, token.hex());
        let link = found(id);
        assert_eq!(&*link.resource, resource);
        assert_eq!(&*link.user, "viewer@example.org");
        assert_eq!(link.meta.attempt_id.as_deref(), Some(&*token.hex()));
        assert_eq!(link.meta.item_id.as_deref(), Some("7"));
    }

    /// The links in a playlist by their order of appearance, and what each stands for.
    fn links_of(text: &str, parent: &Token, tokens: &StreamTokens) -> (String, Vec<Value>) {
        let mut ids: Vec<String> = Vec::new();
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find("?t=") {
            let id = &rest[at + 3..at + 35];
            let place = ids.iter().position(|i| i == id).unwrap_or(ids.len());
            if place == ids.len() {
                ids.push(id.to_string());
            }
            out += &format!("{}?t=LINK{place}", &rest[..at]);
            rest = &rest[at + 35..];
        }
        out += rest;
        let links = ids.iter().map(|id| {
            let Found::Entry(entry) =
                tokens.resolve(&Token::parse(id).unwrap(), "127.0.0.1", now_ms())
            else {
                panic!("a link to nothing");
            };
            let attempt = entry.meta.attempt_id.as_deref();
            assert_eq!(attempt, Some(&*parent.hex()), "whose attempt");
            serde_json::json!({
                "resource": &*entry.resource, "user": &*entry.user,
                "referer": entry.referer.as_deref(), "label": entry.meta.label.as_deref(),
                "itemId": entry.meta.item_id.as_deref(), "part": entry.own.part.map(Part::as_str),
                "brief": entry.own.brief, "stable": entry.stable,
                "network": entry.own.network.as_deref(),
            })
        });
        (out, links.collect())
    }

    fn wanted_link(link: &Value) -> Value {
        serde_json::json!({
            "resource": link["resource"], "user": link["userLabel"], "referer": link["referer"],
            "label": link["label"], "itemId": link["itemId"], "part": link["part"],
            "brief": link["brief"] == true, "stable": link["stable"] == true, "network": link["network"],
        })
    }

    /// Every recorded request, on the recorded provider: what was asked of it, the status, headers and
    /// bytes, the links, what is counted, and the log.
    #[test]
    fn streams_are_answered_as_node_answers_them() {
        let all = recorded();
        let (mut answered, mut left) = (0, 0);
        for part in side_by_side(PARTS, |part| replay_part(&all, part)) {
            answered += part.0;
            left += part.1;
        }
        assert!(answered >= 170, "{answered} answered");
        assert_eq!(left, 11, "left to Node");
    }

    /// The requests know nothing of each other, and most of their time is waiting.
    const PARTS: usize = 4;

    /// How many were answered, and left to Node.
    async fn replay_part(all: &Value, part: usize) -> (usize, usize) {
        let stamp = Stamp {
            iptv: "online".into(),
            ..Stamp::default()
        };
        let (mut answered, mut left) = (0, 0);
        for scenario in all["scenarios"].as_array().unwrap() {
            let about = scenario["head"]["name"].as_str().unwrap();
            let cases = scenario["cases"].as_array().unwrap().iter();
            for case in cases.skip(part).step_by(PARTS) {
                if case["leaves"].is_number() {
                    continue; // the_provider_is_let_go_when_the_app_leaves
                }
                let name = format!("{about}: {}", case["name"]);
                // Its own connections: none is kept from the case before.
                let setup = set_up(all, &scenario["head"]).await;
                *setup.provider.pages.lock().unwrap() = case["pages"].clone();
                let tokens = StreamTokens::default();
                let token = token_of(case, &tokens);
                let events: Arc<StreamEvents> = Arc::default();
                let (teller, mut told) = follow_events(&events);
                if case["played"] == true {
                    let Found::Entry(entry) = tokens.resolve(&token, "127.0.0.1", now_ms()) else {
                        panic!("just put");
                    };
                    events.succeeded(&token, &entry, now_ms());
                    told.recv().await.unwrap();
                }
                setup.provider.asked.lock().unwrap().clear();
                let mut headers = HeaderMap::new();
                for (key, value) in case["headers"].as_object().into_iter().flatten() {
                    let key = HeaderName::from_bytes(key.as_bytes()).unwrap();
                    headers.insert(key, value.as_str().unwrap().parse().unwrap());
                }
                let method: Method = case["method"].as_str().unwrap_or("GET").parse().unwrap();
                let path = case["path"].as_str().unwrap_or("/api/proxy/stream");
                let id = match case["how"].as_str() {
                    Some("unknown") => "f".repeat(32),
                    _ => token.hex(),
                };
                let mut query = format!("t={id}{}", case["more"].as_str().unwrap_or(""));
                if case["how"] == "twice" {
                    query += &format!("&t={id}");
                }
                let access_log: Arc<AccessLog> = Arc::default();
                let ctx = Ctx {
                    request: api::Asked {
                        method: &method,
                        headers: &headers,
                        secure: false,
                    },
                    path,
                    query: (case["how"] != "none").then_some(&*query),
                    ip: "127.0.0.1",
                    agent: None,
                    stamp: Some(&stamp),
                    facts: &setup.facts,
                    direct_links: setup.direct_links,
                    home_network: setup.home_network,
                    retries: 3,
                    timeout: Duration::from_secs(5),
                    tokens: &tokens,
                    events: &events,
                    access_log: &access_log,
                };
                assert!(is_asked(&method, path));
                let got = setup.relays.answer(&ctx).await;
                if case["left"] == true {
                    assert!(got.is_err(), "{name}: not left to Node");
                    assert!(lines_of(&access_log).await.is_empty(), "{name}: logged");
                    teller.abort();
                    left += 1;
                    continue;
                }
                let got = got.unwrap_or_else(|why| panic!("{name}: left to Node, {why}"));
                let want = &case["answer"];
                let status = got.response.status().as_u16();
                assert_eq!(u64::from(status), want["status"], "{name}");
                let mut headers: BTreeMap<String, String> = got
                    .response
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
                    .collect();
                let mut wanted = words(&want["headers"]);
                wanted.retain(|k, _| !NOT_KEPT.contains(&&**k));
                wanted.remove("access-control-allow-credentials");
                // hapi sends compressed answers in chunks.
                if headers.contains_key("content-encoding") && wanted["content-encoding"] == "gzip"
                {
                    headers.remove("content-length");
                }
                // An error page that came packed is not passed on.
                let is_bare = case["bare"] == true;
                if is_bare {
                    wanted.remove("content-encoding");
                }
                let stamped = headers.remove("x-iptv").is_some();
                assert_eq!(headers, wanted, "{name}");
                assert_eq!(stamped, want["stamped"], "{name}: the stamp");
                let event = got.event.map(
                    |e| serde_json::json!([{ "kind": e.kind, "path": e.path, "detail": e.detail }]),
                );
                assert_eq!(event.unwrap_or_default(), case["events"], "{name}");

                let (mut bytes, mut whole) = (Vec::new(), true);
                let mut body = got.response.into_body();
                while let Some(frame) = body.frame().await {
                    match frame {
                        Ok(frame) => bytes.extend_from_slice(&frame.into_data().unwrap()),
                        Err(_) => {
                            whole = false;
                            break;
                        }
                    }
                }
                drop(body);
                // hyper sends no body for HEAD.
                if method == Method::HEAD {
                    bytes.clear();
                }
                if headers.get("content-encoding").is_some_and(|c| c == "gzip") {
                    let mut out = Vec::new();
                    let mut unpack = flate2::read::GzDecoder::new(&*bytes);
                    std::io::Read::read_to_end(&mut unpack, &mut out).unwrap();
                    bytes = out;
                }
                assert_eq!(whole, want["whole"], "{name}: whole");
                let length = want["length"].as_u64().unwrap();
                let length = if is_bare { 0 } else { length };
                assert_eq!(bytes.len() as u64, length, "{name}");
                if is_bare {
                    // Nothing more to compare.
                } else if let Some(text) = want["text"].as_str() {
                    let got = String::from_utf8(bytes).unwrap();
                    let (got, links) = links_of(&got, &token, &tokens);
                    assert_eq!(got, text, "{name}");
                    let wanted = case["links"].as_array().into_iter().flatten();
                    let wanted: Vec<Value> = wanted.map(wanted_link).collect();
                    assert_eq!(links, wanted, "{name}: links");
                } else {
                    assert_eq!(sha1(&bytes), want["sha1"], "{name}");
                }

                let asked = std::mem::take(&mut *setup.provider.asked.lock().unwrap());
                let wanted: Vec<(String, BTreeMap<String, String>)> = case["asked"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| {
                        let mut headers = words(&a["headers"]);
                        headers.remove("connection");
                        // Bytes are asked for as they are.
                        if headers["accept"] == "*/*" {
                            headers.insert("accept-encoding".into(), "identity".into());
                        }
                        (a["asked"].as_str().unwrap().to_string(), headers)
                    })
                    .collect();
                assert_eq!(asked, wanted, "{name}: what was asked");

                let (counted, touches) = (&case["counted"], &case["touches"]);
                if counted.is_null() && touches.as_array().unwrap().is_empty() {
                    assert!(told.try_recv().is_err(), "{name}: counted");
                } else {
                    let message = tokio::time::timeout(Duration::from_secs(10), told.recv());
                    let message = message.await.unwrap().unwrap();
                    let seen = message["touches"].as_array().unwrap().iter().map(|t| {
                        serde_json::json!({
                            "type": t["type"], "ip": t["ip"], "resource": t["resource"], "user": t["user"],
                            "kind": t["meta"]["kind"], "label": t["meta"]["label"], "category": t["meta"]["category"],
                        })
                    });
                    assert_eq!(&Value::from_iter(seen), touches, "{name}: touches");
                    let result = &message["results"][0];
                    assert_eq!(result["ok"], counted["ok"], "{name}: counted");
                    assert_eq!(result["status"], counted["status"], "{name}: counted");
                    assert_eq!(result["host"], counted["host"], "{name}: counted");
                    // Without a status the words are each side's own.
                    if !counted["status"].is_null() {
                        assert_eq!(result["error"], counted["error"], "{name}: counted");
                    }
                    let text = message.to_string();
                    assert!(!result.to_string().contains("pass"), "{name}: {text}");
                }
                teller.abort();

                let lines = lines_of(&access_log).await;
                assert!(!lines.join("").contains("/pass"), "{name}: {lines:?}");
                let wanted = case["log"].as_array().unwrap().iter();
                let wanted: Vec<String> = wanted.map(|l| l.as_str().unwrap().into()).collect();
                // Node takes a part cut out of a broken film for an app that left.
                if case["name"] != "cut after the part asked for" {
                    assert_eq!(log_of(&lines), log_of(&wanted), "{name}: the log");
                }
                answered += 1;
            }
        }
        (answered, left)
    }

    /// A film too large for any buffer, and what is asked for it.
    async fn big_film(bytes: u64) -> (Setup, StreamTokens, Token) {
        let all = recorded();
        let setup = set_up(&all, &all["scenarios"][0]["head"]).await;
        *setup.provider.pages.lock().unwrap() = serde_json::json!({
            "cdn.invalid/big.mp4": { "headers": [["Content-Type", "video/mp4"]], "n": bytes },
        });
        let tokens = StreamTokens::default();
        let meta = Arc::new(Meta::default());
        let own = Own::default();
        let film = "http://cdn.invalid/big.mp4";
        let token = tokens.mint(film, "v", None, &meta, own, now_ms());
        (setup, tokens, token)
    }

    async fn play(setup: &Setup, tokens: &StreamTokens, token: &Token, range: &str) -> Body {
        play_by("/api/proxy/stream", setup, tokens, token, range).await
    }

    async fn play_by(
        path: &str,
        setup: &Setup,
        tokens: &StreamTokens,
        token: &Token,
        range: &str,
    ) -> Body {
        let mut headers = HeaderMap::new();
        if !range.is_empty() {
            headers.insert(header::RANGE, range.parse().unwrap());
        }
        let query = format!("t={}", token.hex());
        let (events, log) = (StreamEvents::default(), Arc::<AccessLog>::default());
        let ctx = Ctx {
            request: api::Asked {
                method: &Method::GET,
                headers: &headers,
                secure: false,
            },
            path,
            query: Some(&query),
            ip: "127.0.0.1",
            agent: None,
            stamp: None,
            facts: &setup.facts,
            direct_links: true,
            home_network: true,
            retries: 3,
            timeout: Duration::from_secs(5),
            tokens,
            events: &events,
            access_log: &log,
        };
        match setup.relays.answer(&ctx).await {
            Ok(answered) => answered.response.into_body(),
            Err(why) => panic!("left to Node: {why}"),
        }
    }

    /// Films whose names do not say so, from a server that takes no HEAD: opened, and then sought in.
    #[tokio::test]
    async fn a_film_plays_where_head_is_refused() {
        const FILM: u64 = 9 * 1024 * 1024;
        let (setup, tokens, _) = big_film(FILM).await;
        let part = |from: u64| {
            serde_json::json!({ "status": 206, "n": 100, "headers": [
                ["Content-Type", "video/mp4"], ["Content-Range", format!("bytes {from}-{}/{FILM}", from + 99)],
            ] })
        };
        let refused =
            serde_json::json!({ "status": 405, "headers": [["Content-Type", "text/html"]] });
        let film = serde_json::json!({
            "headers": [["Content-Type", "video/mp4"]], "n": FILM, "head": refused,
            "when": { "bytes=1000-1099": part(1000), "bytes=2000-2099": part(2000) },
        });
        let (mut whole, mut open) = (film.clone(), film.clone());
        whole["when"] = Value::Null;
        open["frame"] = "chunked".into();
        let mut small = open.clone();
        small["n"] = 3000.into();
        let mut untold = open.clone();
        untold["headers"] = serde_json::json!([]);
        for (at, (page, range, size, starts)) in [
            (&film, "", FILM, 0),
            (&film, "bytes=0-99", 100, 0),
            (&film, "bytes=1000-1099", 100, 0),
            // A server that knows no ranges.
            (&whole, "bytes=1000-1099", 100, 247),
            // No length: known by its first bytes.
            (&open, "", FILM, 0),
            (&small, "", 3000, 0),
            // It knows no range for this one, and says nothing of its length.
            (&open, "bytes=5000-5099", FILM, 0),
            // Nor its type: known by its size.
            (&untold, "", FILM, 0),
        ]
        .into_iter()
        .enumerate()
        {
            let address = format!("cdn.invalid/play/{at}");
            *setup.provider.pages.lock().unwrap() = serde_json::json!({ address.clone(): page });
            let (meta, own) = (Arc::new(Meta::default()), Own::default());
            let film = format!("http://{address}");
            let token = tokens.mint(&film, "v", None, &meta, own, now_ms());
            let body = play_by("/api/proxy", &setup, &tokens, &token, range).await;
            let got = body.collect().await.unwrap().to_bytes();
            assert_eq!(got.len() as u64, size, "{at}");
            assert_eq!(got[0], starts, "{at}");
            let opened = [format!("HEAD {address}"), format!("GET {address}")];
            assert_eq!(asked_of(&setup), opened, "{at}");
            let seek = "bytes=2000-2099";
            let body = play_by("/api/proxy", &setup, &tokens, &token, seek).await;
            assert!(body.collect().await.is_ok(), "{at}");
            assert_eq!(asked_of(&setup), opened[1..], "{at}: a seek");
        }

        // HEAD is refused by closing the connection. Later the address leads to a playlist.
        let address = "cdn.invalid/play/closed";
        let mut page = film.clone();
        page["head"] = serde_json::json!({ "frame": "none" });
        let provider = &setup.provider;
        *provider.pages.lock().unwrap() = serde_json::json!({ address: page });
        let (meta, own) = (Arc::new(Meta::default()), Own::default());
        let link = format!("http://{address}");
        let token = tokens.mint(&link, "v", None, &meta, own, now_ms());
        let get = async |range: &str| {
            let body = play_by("/api/proxy", &setup, &tokens, &token, range).await;
            body.collect().await.unwrap().to_bytes()
        };
        assert_eq!(get("bytes=1000-1099").await.len(), 100);
        let asked = asked_of(&setup);
        assert_eq!(asked.iter().filter(|a| a.starts_with("GET")).count(), 1);
        *provider.pages.lock().unwrap() = serde_json::json!({ address: {
            "headers": [["Content-Type", "application/x-mpegURL"]], "text": "#EXTM3U\nhttp://cdn.invalid/a.ts\n",
        } });
        get("").await;
        let list = get("").await;
        assert!(
            list.starts_with(b"#EXTM3U\n/api/proxy/stream?t="),
            "{list:?}"
        );
    }

    /// What a server that takes no HEAD may say of a part, and how the bytes asked for still come.
    #[tokio::test]
    async fn a_film_of_unknown_size_is_sought_in() {
        const FILM: u64 = 9 * 1024 * 1024;
        let (setup, tokens, _) = big_film(FILM).await;
        let part = |n: u64, range: Option<&str>| {
            let mut headers = vec![["Content-Type", "video/mp4"]];
            headers.extend(range.map(|range| ["Content-Range", range]));
            serde_json::json!({ "status": 206, "n": n, "headers": headers })
        };
        let far = format!("bytes 9000000-{}/*", FILM - 1);
        let film = serde_json::json!({
            "headers": [["Content-Type", "video/mp4"]], "n": FILM, "frame": "chunked",
            "head": { "status": 405, "headers": [["Content-Type", "text/html"]] },
            "when": {
                "bytes=9000000-": part(700, Some(&far)),
                "bytes=1000-1099": part(100, None),
                "bytes=0-1": part(2, Some("bytes 0-1/*")),
            },
        });
        for (at, (range, size, gets)) in [
            // Large by where the part ends: passed on from the one request.
            ("bytes=9000000-", 700, 1),
            // Nothing says how large it is: looked at from its beginning, then asked for again.
            ("bytes=1000-1099", 100, 3),
            // A few bytes to look at, which are not cut out of an answer without a length.
            ("bytes=0-1", 2, 2),
            ("bytes=0-", FILM, 1),
        ]
        .into_iter()
        .enumerate()
        {
            let address = format!("cdn.invalid/untold/{at}");
            *setup.provider.pages.lock().unwrap() = serde_json::json!({ address.clone(): film });
            let (meta, own) = (Arc::new(Meta::default()), Own::default());
            let link = format!("http://{address}");
            let token = tokens.mint(&link, "v", None, &meta, own, now_ms());
            let body = play_by("/api/proxy", &setup, &tokens, &token, range).await;
            let got = body.collect().await.unwrap().to_bytes();
            assert_eq!(got.len() as u64, size, "{range}");
            assert_eq!(asked_of(&setup).len(), 1 + gets, "{range}");
        }
    }

    /// The part has no place, but the whole has a length: the range is cut out of that answer, for some links work once.
    #[tokio::test]
    async fn a_range_is_cut_out_of_the_whole_without_a_third_request() {
        const FILM: u64 = 9 * 1024 * 1024;
        let (setup, tokens, _) = big_film(FILM).await;
        let kind = serde_json::json!([["Content-Type", "video/mp4"]]);
        let address = "cdn.invalid/placeless";
        *setup.provider.pages.lock().unwrap() = serde_json::json!({ address: {
            "headers": kind, "n": FILM, "head": { "status": 405 },
            "when": { "bytes=1000-1099": { "status": 206, "n": 50, "headers": kind } },
        } });
        let (meta, own) = (Arc::new(Meta::default()), Own::default());
        let link = format!("http://{address}");
        let token = tokens.mint(&link, "v", None, &meta, own, now_ms());
        let body = play_by("/api/proxy", &setup, &tokens, &token, "bytes=1000-1099").await;
        let got = body.collect().await.unwrap().to_bytes();
        assert_eq!((got.len(), got[0]), (100, 247));
        assert_eq!(asked_of(&setup).len(), 3, "HEAD and two GETs");
    }

    #[tokio::test]
    async fn a_playlist_without_end_gets_no_links() {
        let (setup, tokens, _) = big_film(0).await;
        let (meta, own) = (Arc::new(Meta::default()), Own::default());
        for (count, is_answered) in [(1000, true), (100_001, false)] {
            let text = format!("#EXTM3U\n{}", "a\n".repeat(count));
            *setup.provider.pages.lock().unwrap() =
                serde_json::json!({ "cdn.invalid/list.m3u8": { "text": text } });
            let list = "http://cdn.invalid/list.m3u8";
            let token = tokens.mint(list, "v", None, &meta, own.clone(), now_ms());
            let body = play_by("/api/proxy", &setup, &tokens, &token, "").await;
            let got = body.collect().await.unwrap().to_bytes();
            assert_eq!(got.starts_with(b"#EXTM3U\n/api/"), is_answered, "{count}");
            if !is_answered {
                assert_eq!(&got[..], br#"{"error":"Failed to proxy playlist"}"#);
            }
        }
    }

    /// What is large or a part, and yet no film.
    #[tokio::test]
    async fn a_playlist_is_never_relayed_as_a_film() {
        const LARGE: u64 = 9 * 1024 * 1024;
        let (setup, tokens, _) = big_film(LARGE).await;
        let refused = serde_json::json!({ "status": 405 });
        let kinds = [
            "application/vnd.apple.mpegurl",
            "Audio/X-MpegURL",
            "text/plain",
        ];
        for (at, kind) in kinds.into_iter().enumerate() {
            for frame in ["length", "chunked"] {
                let address = format!("cdn.invalid/list/{at}/{frame}");
                *setup.provider.pages.lock().unwrap() = serde_json::json!({ address.clone(): {
                    "headers": [["Content-Type", kind]], "n": LARGE, "head": refused, "frame": frame,
                } });
                let (meta, own) = (Arc::new(Meta::default()), Own::default());
                let list = format!("http://{address}");
                let token = tokens.mint(&list, "v", None, &meta, own, now_ms());
                let body = play_by("/api/proxy", &setup, &tokens, &token, "").await;
                let got = body.collect().await.unwrap().to_bytes();
                assert_eq!(
                    &got[..],
                    br#"{"error":"Failed to proxy playlist"}"#,
                    "{kind}"
                );
            }
        }
        // Types that say a film, and no length: the first bytes say what it is.
        *setup.provider.pages.lock().unwrap() = serde_json::json!({ "cdn.invalid/called": {
            "headers": [["Content-Type", "video/mp2t"]], "text": "#EXTM3U\nhttp://cdn.invalid/secret.ts\n",
            "head": refused, "frame": "chunked",
        } });
        let (meta, own) = (Arc::new(Meta::default()), Own::default());
        let token = tokens.mint("http://cdn.invalid/called", "v", None, &meta, own, now_ms());
        let body = play_by("/api/proxy", &setup, &tokens, &token, "").await;
        let got = body.collect().await.unwrap().to_bytes();
        assert!(got.starts_with(b"#EXTM3U\n/api/proxy/stream?t="), "{got:?}");
        // A part of a small one is cut out of the whole, whose addresses are links here.
        *setup.provider.pages.lock().unwrap() = serde_json::json!({ "cdn.invalid/list": {
            "headers": [["Content-Type", "video/mp4"]], "text": "#EXTM3U\nhttp://cdn.invalid/secret.ts\n",
            "head": refused,
            "when": { "bytes=8-30": { "status": 206, "text": "http://cdn.invalid/secr",
                "headers": [["Content-Type", "video/mp4"], ["Content-Range", "bytes 8-30/37"]] } },
        } });
        let _ = asked_of(&setup);
        let (meta, own) = (Arc::new(Meta::default()), Own::default());
        let token = tokens.mint("http://cdn.invalid/list", "v", None, &meta, own, now_ms());
        let body = play_by("/api/proxy", &setup, &tokens, &token, "bytes=8-30").await;
        let got = body.collect().await.unwrap().to_bytes();
        assert!(got.starts_with(b"/api/proxy/stream?t="), "{got:?}");
        assert_eq!(asked_of(&setup).len(), 3);
    }

    fn asked_of(setup: &Setup) -> Vec<String> {
        let asked = std::mem::take(&mut *setup.provider.asked.lock().unwrap());
        asked.into_iter().map(|(asked, _)| asked).collect()
    }

    async fn all_closed(provider: &Provider) {
        for _ in 0..500 {
            if provider.open.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("still open after 5 s");
    }

    #[tokio::test]
    async fn the_provider_is_let_go_when_the_app_leaves() {
        const FILM: u64 = 64 * 1024 * 1024;
        let (setup, tokens, token) = big_film(FILM).await;
        let mut bodies = Vec::new();
        for _ in 0..20 {
            let mut body = play(&setup, &tokens, &token, "").await;
            body.frame().await.unwrap().unwrap();
            bodies.push(body);
        }
        assert_eq!(setup.provider.open.load(Ordering::SeqCst), 20);
        drop(bodies);
        all_closed(&setup.provider).await;
        // A part of a film sent whole: as soon as the app has it, not at the film's end.
        let body = play(&setup, &tokens, &token, "bytes=100000-100009").await;
        let got = body.collect().await.unwrap().to_bytes();
        let wanted: Vec<u8> = (100_000u32..100_010).map(|i| (i % 251) as u8).collect();
        assert_eq!(&got[..], &wanted[..]);
        all_closed(&setup.provider).await;
    }

    #[tokio::test]
    async fn an_app_that_reads_slowly_holds_the_provider_back() {
        const FILM: u64 = 64 * 1024 * 1024;
        let (setup, tokens, token) = big_film(FILM).await;
        let mut body = play(&setup, &tokens, &token, "").await;
        body.frame().await.unwrap().unwrap();
        // Until the network's own buffers are full.
        let written = || setup.provider.written.load(Ordering::SeqCst);
        let mut before = 0;
        while written() != before {
            before = written();
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(before < FILM as usize / 2, "{before} bytes on their way");
        assert_eq!(setup.provider.open.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_host_is_left_to_node_for_one_kind_of_file() {
        let relays = Relays::new(Arc::default(), true);
        let url = |text: &str| Url::parse(text).unwrap();
        let (file, seen) = (Use::File, "http://cdn.invalid:8080/a/en.vtt?x=1");
        relays.leave_host(&url(seen), file, "encoding");
        for other in [Use::Film, Use::Nested, Use::Live, Use::Segment] {
            assert!(!relays.is_odd(&url(seen), other));
        }
        let nested = url("http://cdn.invalid/1/a.m3u8");
        relays.leave_host(&nested, Use::Nested, "encoding");
        assert!(relays.is_odd(&nested, Use::Nested));
        assert!(!relays.is_odd(&url("http://cdn.invalid/2/a.m3u8"), Use::Nested));
        assert!(relays.is_odd(&url("http://cdn.invalid:8080/b/fr.vtt"), file));
        assert!(!relays.is_odd(&url("http://cdn.invalid:8080/b/1.ts"), file));
        assert!(!relays.is_odd(&url("http://cdn.invalid/b/fr.vtt"), file));
    }

    #[test]
    fn one_answer_that_is_not_http_changes_nothing() {
        let relays = Relays::new(Arc::default(), true);
        let url = Url::parse("http://cdn.invalid/1.ts").unwrap();
        relays.leave_host(&url, Use::File, "http");
        assert!(!relays.is_odd(&url, Use::File));
        // One that could be read in between.
        relays.reads_well(&url, Use::File);
        relays.leave_host(&url, Use::File, "http");
        assert!(!relays.is_odd(&url, Use::File));
        relays.leave_host(&url, Use::File, "http");
        assert!(relays.is_odd(&url, Use::File));
        relays.reads_well(&url, Use::File);
        assert!(relays.is_odd(&url, Use::File), "for its ten minutes");
    }

    /// An answer that comes after Node was last told is told by itself.
    #[test]
    fn what_ends_later_is_told_too() {
        let relays = Relays::new(Arc::default(), true);
        assert!(relays.outbound().is_none());
        relays.count_live(true, Some(200));
        assert_eq!(relays.outbound().unwrap()["live"][0]["n"], 1);
        relays.outbound_so_far().portal_answered = 7;
        assert_eq!(relays.outbound().unwrap()["portalAnsweredAt"], 7);
        assert!(relays.outbound().is_none());
    }
}
