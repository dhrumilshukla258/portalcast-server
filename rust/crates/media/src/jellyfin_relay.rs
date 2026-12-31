//! What My Library plays and shows from the owner's Jellyfin (src/content/library/jellyfin.ts, and
//! relayJellyfin, rewritePlaylist and isSafePart in src/routes/library/stream.ts).
//! rust/tests/cases/local-files.json is recorded from Node; its replay is in local_files.rs.
//!
//! What must stay true:
//! - **Jellyfin's address and API key stay here.** Only status, length, range and type of its answer go on;
//!   a playlist's addresses all lead back to this server. The one exception is the owner's own setting
//!   "Apps play Jellyfin files straight from Jellyfin": `direct_link` holds the address for apps and the
//!   viewer's own login, never the API key.
//! - What is asked for is made of ids that are checked, below the item the stream token names.
//! - The connection to Jellyfin closes when the app leaves, and nothing is collected but playlists.
//! - **No picture may bring Jellyfin down.** It draws one whole in its memory, whatever width is asked for: a drawing
//!   (SVG) of 61,845 x 4,713 took more than a server of 1 GB has, and it was started anew. So its sizes are asked for
//!   first, one of more than `PIXELS_MAX` is none, and one it was gone after is left alone for a day (local_images.rs).
//!
//! - An app may ask for a part only when a playlist sent from here named it for the same link: Jellyfin
//!   converts to whatever an address says, and a viewer must not choose.
//! - Keys are taken out of a playlist's addresses; a line with another address is left out. What would
//!   open as a page of this server (HTML, or a drawing with scripts) does not, and JSON is no file.
//!
//! Left to Node: a Jellyfin whose TLS or HTTP this cannot speak (remembered for ten minutes), bodies in
//! a coding, installs with an outbound proxy.

use crate::body::Body;
use crate::hapi_bytes::{self, Made, Payload};
use crate::local_files::{Config, Ctx, Left, error, text_answer};
use crate::secret::Secret;
use crate::sniff_image::SVG_POLICY;
use crate::upstream::{Ask, Facts, Failed, Got, Limits, Reach, Resolver, Upstream};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use regex::Regex;
use serde_json::Value;
use std::fmt::Write;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};
use url::Url;

/// The `root` of a row that comes from Jellyfin.
pub const ROOT: &str = "jellyfin";

/// As the relays' (stream_relay.rs VIDEO), with the times of Node's fetch.
const LIMITS: Limits = Limits {
    connect: Duration::from_secs(10),
    first_byte: Duration::from_secs(300),
    silent: Duration::from_secs(300),
    ..crate::stream_relay::VIDEO
};
/// A playlist, whole: Jellyfin starts converting first.
const PLAYLIST_LIMIT: Duration = Duration::from_secs(60);
const PLAYLIST_MAX: usize = 8 * 1024 * 1024;
/// A picture, whole: Jellyfin's disk may have to start for it.
const PICTURE_LIMIT: Duration = Duration::from_secs(60);
const PICTURE_MAX: usize = 8 * 1024 * 1024;
/// The largest picture Jellyfin is asked to draw: four bytes a pixel in its memory, 256 MB.
const PIXELS_MAX: u64 = 64_000_000;
/// Whether Jellyfin is still there after a picture failed.
const STILL_LIMIT: Duration = Duration::from_secs(5);
/// What Jellyfin says of an item's pictures.
const SIZES_MAX: usize = 1024 * 1024;
const LOGIN_LIMIT: Duration = Duration::from_secs(8);
const ODD_FOR: Duration = Duration::from_secs(600);
/// Names a key goes by in Jellyfin's addresses, in lower case.
const KEY_NAMES: [&str; 4] = ["api_key", "apikey", "x-emby-token", "x-mediabrowser-token"];

/// jellyfinConfig(): the server and the key it is asked with.
pub struct Server {
    pub base: String,
    key: String,
}

impl Server {
    pub fn of(config: &Config) -> Option<Server> {
        Server::at(&config.jellyfin_url, &config.jellyfin_key)
    }

    /// `url`, `key`: the settings jellyfinUrl and jellyfinApiKey.
    pub fn at(url: &str, key: &str) -> Option<Server> {
        let base = portalcast_net::outcome::base_url(url, key)?;
        let key = crate::settings::js_trim(key).to_string();
        Some(Server { base, key })
    }

    /// The headers that let this server in. The error does not hold the key.
    pub fn headers(&self) -> Result<HeaderMap, &'static str> {
        let key = &self.key;
        let device = format!(
            r#"MediaBrowser Client="PortalCast", Device="PortalCast Server", DeviceId="portalcast-server", Version="1", Token="{key}""#
        );
        let mut headers = HeaderMap::new();
        let emby = HeaderName::from_static("x-emby-token");
        for (name, value) in [(header::AUTHORIZATION, &device), (emby, key)] {
            let mut value = HeaderValue::from_str(value).map_err(|_| "the key is no header")?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        Ok(headers)
    }

    /// Whether a text of Jellyfin's holds this server's address or key. A host's name alone may be any
    /// word ("media"): it counts after `//` or before its port.
    fn is_in(&self, text: &str) -> bool {
        let text = &*text.to_ascii_lowercase();
        let has_host = Url::parse(&self.base).is_ok_and(|url| {
            let host = url.host_str().unwrap_or("");
            let with_port = url.port().map(|port| format!("{host}:{port}"));
            text.contains(&format!("//{host}")) || with_port.is_some_and(|p| text.contains(&p))
        });
        has_host || text.contains(&self.key.to_ascii_lowercase())
    }
}

/// isJellyfinId: 32 hex digits, or those with dashes.
pub fn is_id(id: &str) -> bool {
    let hex =
        |part: &str, length| part.len() == length && part.bytes().all(|b| b.is_ascii_hexdigit());
    let parts: Vec<&str> = id.split('-').collect();
    match parts[..] {
        [whole] => hex(whole, 32),
        [a, b, c, d, e] => hex(a, 8) && hex(b, 4) && hex(c, 4) && hex(d, 4) && hex(e, 12),
        _ => false,
    }
}

/// jellyfinIdsOf: `<item id>/<media source id>`.
pub struct Ids<'a> {
    pub item: &'a str,
    source: &'a str,
}

impl Ids<'_> {
    pub fn of(rel: &str) -> Option<Ids<'_>> {
        let mut parts = rel.split('/');
        let (item, source) = (parts.next()?, parts.next()?);
        (is_id(item) && is_id(source)).then_some(Ids { item, source })
    }

    pub fn stream(&self) -> String {
        let Ids { item, source } = self;
        format!("/Videos/{item}/stream?static=true&mediaSourceId={source}")
    }

    pub fn subtitle(&self, index: u32) -> String {
        let Ids { item, source } = self;
        format!("/Videos/{item}/{source}/Subtitles/{index}/0/Stream.vtt")
    }

    /// Jellyfin keeps its running conversion by `session`: one for each stream token.
    pub fn playlist(&self, session: &str) -> String {
        let Ids { item, source } = self;
        format!(
            "/Videos/{item}/master.m3u8?MediaSourceId={source}&DeviceId=portalcast-server&PlaySessionId={session}\
             &VideoCodec=h264&AudioCodec=aac&MaxAudioChannels=2&TranscodingMaxAudioChannels=2&SegmentContainer=ts&BreakOnNonKeyFrames=false"
        )
    }

    pub fn part(&self, part: &str) -> String {
        format!("/Videos/{}/{part}", self.item)
    }
}

/// The session of a stream token.
pub fn session_of(token: &str) -> String {
    let mut hash = crate::local_images::sha1(token);
    hash.truncate(32);
    hash
}

/// A picture of an item at Jellyfin.
pub struct Drawing {
    item: String,
    /// Jellyfin's name for the kind.
    kind: &'static str,
    width: Option<u32>,
}

impl Drawing {
    pub fn of(item: &str, kind: &str, width: Option<u32>) -> Option<Drawing> {
        let kind = match kind {
            "backdrop" => "Backdrop",
            "logo" => "Logo",
            _ => "Primary",
        };
        let item = is_id(item).then(|| item.to_string())?;
        Some(Drawing { item, kind, width })
    }

    /// Where the sizes of the item's pictures are.
    fn sizes(&self) -> String {
        format!("/Items/{}/Images", self.item)
    }

    /// jellyfinImagePath.
    fn path(&self) -> String {
        let number = if self.kind == "Backdrop" { "/0" } else { "" };
        let scale = self.width;
        let scale = scale.map_or(String::new(), |w| format!("?maxWidth={w}&quality=90"));
        format!("{}/{}{number}{scale}", self.sizes(), self.kind)
    }

    /// Its width and height in what Jellyfin says of the item's pictures. None: it does not say.
    fn size_in(&self, all: &Value) -> Option<(u64, u64)> {
        let is_it = |picture: &&Value| {
            picture["ImageType"] == self.kind && picture["ImageIndex"].as_u64().unwrap_or(0) == 0
        };
        let picture = all.as_array()?.iter().find(is_it)?;
        Some((picture["Width"].as_u64()?, picture["Height"].as_u64()?))
    }
}

/// What became of a picture that was asked for.
pub enum Drawn {
    Picture(Vec<u8>),
    /// Jellyfin has none.
    Missing,
    TooLarge,
    /// Jellyfin gave none, and is still there.
    Failed,
    /// Jellyfin was there before, and broke off or was gone when it was asked for this one.
    Broke,
    Away,
    Node(Left),
}

/// jellyfinAppUrl: Jellyfin's address as the apps reach it, else the server's.
pub fn app_base(config: &Config) -> Option<String> {
    let own = portalcast_net::outcome::base_url(&config.jellyfin_app_url, "set");
    own.or_else(|| Server::of(config).map(|s| s.base))
}

/// jellyfinDirectLink: a link the app plays by itself, with the viewer's own login.
pub fn direct_link(
    config: &Config,
    ids: &Ids<'_>,
    login: &str,
    token: &str,
    converted: bool,
) -> Option<String> {
    let base = app_base(config)?;
    let is_login = (8..=128).contains(&login.len())
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if !is_login {
        return None;
    }
    let extra = format!("&ApiKey={login}&t={token}&lib=1");
    Some(if converted {
        let path = ids.playlist(&session_of(token));
        format!("{base}{path}{extra}&m3u8=1")
    } else {
        format!("{base}{}{extra}", ids.stream())
    })
}

/// isPlaylistPart: whether this is an address Jellyfin's playlists use, relative to the item's own: the
/// playlist of the converted file and its segments, a subtitle's playlist and its parts.
fn is_playlist_part(part: &str, ids: &Ids<'_>) -> bool {
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:main\.m3u8|hls1/main/-?[0-9]{1,9}\.(?:ts|mp4)|([0-9A-Fa-f-]{32,36})/Subtitles/[0-9]{1,3}/(?:subtitles\.m3u8|[Ss]tream\.vtt))(?:\?[A-Za-z0-9._~%=&+:,-]*)?$",
        )
        .expect("part pattern")
    });
    let plain = |id: &str| id.replace('-', "").to_ascii_lowercase();
    PART.captures(part).is_some_and(|found| {
        let source = found.get(1).map(|id| plain(id.as_str()));
        !part.contains("..") && source.is_none_or(|id| id == plain(ids.source))
    })
}

/// Whether an app may ask for this part: one a playlist sent from here named, for the same link.
pub fn may_ask(part: &str, signature: &str, token: &str, ids: &Ids<'_>, secret: &Secret) -> bool {
    let signed = secret.jellyfin_part_signature(token, part);
    is_playlist_part(part, ids) && crate::local_images::is_same(&signed, signature)
}

/// The part without a key in its query: this server sends its own in a header.
fn without_key(part: &str) -> String {
    let Some((path, query)) = part.split_once('?') else {
        return part.to_string();
    };
    let is_key = |pair: &&str| {
        let name = pair.split('=').next().unwrap_or("");
        let name = portalcast_base::query::decoded(name).unwrap_or_default();
        KEY_NAMES.contains(&&*name.to_ascii_lowercase())
    };
    if !query.split('&').any(|pair| is_key(&pair)) {
        return part.to_string();
    }
    let kept: Vec<&str> = query.split('&').filter(|pair| !is_key(pair)).collect();
    if kept.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", kept.join("&"))
    }
}

/// encodeURIComponent of a text that is ASCII.
fn encoded(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

/// rewrittenPlaylist: every address leads back here (`part?t=&p=&s=`), signed for this link: Jellyfin
/// converts to whatever an address says, so an app gets only those Jellyfin named itself. None: it is
/// no playlist. `from`: the part it was asked for as, which its addresses are relative to.
fn rewritten(text: &str, from: &str, link: &Link<'_>, server: &Server) -> Option<String> {
    static URI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"URI="([^"]*)""#).expect("address pattern"));
    if !crate::settings::js_trim(text).starts_with("#EXTM3U") {
        return None;
    }
    let from = from.split('?').next().unwrap_or("");
    let folder = from.rfind('/').map_or("", |at| &from[..=at]);
    let via = |uri: &str| {
        let part = without_key(&format!("{folder}{uri}"));
        if !is_playlist_part(&part, link.ids) || server.is_in(&part) {
            return None;
        }
        let token = link.token;
        let signature = link.secret.jellyfin_part_signature(token, &part);
        Some(format!("part?t={token}&p={}&s={signature}", encoded(&part)))
    };
    let tag_of = |line: &str| {
        if server.is_in(&URI.replace_all(line, "")) {
            return None;
        }
        let mut tag = String::new();
        let mut at = 0;
        for found in URI.captures_iter(line) {
            let (whole, uri) = (found.get(0)?, found.get(1)?.as_str());
            tag.push_str(&line[at..whole.start()]);
            let address = if uri.is_empty() {
                String::new()
            } else {
                via(uri)?
            };
            let _ = write!(tag, "URI=\"{address}\"");
            at = whole.end();
        }
        Some(tag + &line[at..])
    };
    let mut out = String::with_capacity(text.len() * 2);
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        let is_last = lines.peek().is_none();
        let line = match line.strip_suffix('\r') {
            Some(line) if !is_last => line,
            _ => line,
        };
        let trimmed = crate::settings::js_trim(line);
        let sent = if trimmed.is_empty() {
            Some(line.to_string())
        } else if trimmed.starts_with('#') {
            tag_of(line)
        } else {
            via(trimmed)
        };
        out.push_str(sent.as_deref().unwrap_or("#"));
        if !is_last {
            out.push('\n');
        }
    }
    Some(out)
}

/// The link a playlist belongs to.
pub struct Link<'a> {
    pub ids: &'a Ids<'a>,
    /// The app's stream token.
    pub token: &'a str,
    pub secret: &'a Secret,
}

/// Why there is no answer of Jellyfin's.
enum Lost {
    /// Node may do better.
    Node(Left),
    /// The reason, for the log: never an address.
    Unreachable(String),
}

/// How an answer of Jellyfin's goes on to the app.
pub struct Pass<'a> {
    pub path: &'a str,
    /// The app's Range goes with the request.
    pub range: bool,
    pub cache: &'static str,
    /// When Jellyfin names no type.
    pub kind: &'static str,
}

pub struct Jellyfin {
    upstream: Arc<Upstream>,
    /// This process's environment lets Node connect as this does.
    direct: bool,
    /// The server Node reads better, since when.
    odd: Mutex<Option<(String, Instant)>>,
}

impl Jellyfin {
    pub fn new(resolver: Arc<Resolver>) -> Self {
        let upstream = Upstream::fetching(resolver, LIMITS);
        Self::with(upstream, crate::upstream::environment_is_direct())
    }

    fn with(upstream: Arc<Upstream>, direct: bool) -> Self {
        Jellyfin {
            upstream,
            direct,
            odd: Mutex::default(),
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn detoured(
        names: std::collections::HashMap<String, Vec<std::net::IpAddr>>,
        detour: crate::upstream::Detour,
    ) -> Self {
        Self::with(Upstream::detoured(names, LIMITS, detour), true)
    }

    /// Whether requests to this server can be made here.
    fn takes(&self, server: &Server, facts: &Facts) -> Result<(), Left> {
        if !self.direct || !facts.direct {
            return Err("proxy");
        }
        let odd = self.odd.lock().unwrap_or_else(PoisonError::into_inner);
        let is_odd = odd
            .as_ref()
            .is_some_and(|(base, since)| *base == server.base && since.elapsed() < ODD_FOR);
        if is_odd && !crate::rust_switch::is_on() {
            Err("odd_host")
        } else {
            Ok(())
        }
    }

    /// jellyfinFetch.
    async fn open(
        &self,
        server: Option<&Server>,
        facts: &Facts,
        method: Method,
        path: &str,
        headers: HeaderMap,
    ) -> Result<Got, Lost> {
        self.send(server, facts, method, path, headers, None).await
    }

    /// `body`: with one, also an empty one, the request is not sent again when the connection breaks.
    async fn send(
        &self,
        server: Option<&Server>,
        facts: &Facts,
        method: Method,
        path: &str,
        mut headers: HeaderMap,
        body: Option<Body>,
    ) -> Result<Got, Lost> {
        let gone = |why: &str| Lost::Unreachable(why.into());
        let server = server.ok_or_else(|| gone("not set up"))?;
        self.takes(server, facts).map_err(Lost::Node)?;
        let url = Url::parse(&format!("{}{path}", server.base)).map_err(|_| gone("address"))?;
        for (name, value) in [
            (header::ACCEPT, "application/json"),
            (header::ACCEPT_LANGUAGE, "*"),
            (HeaderName::from_static("sec-fetch-mode"), "cors"),
            (header::USER_AGENT, "node"),
            // Not as Node: a length would be that of the packed bytes.
            (header::ACCEPT_ENCODING, "identity"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        let ask = Ask {
            method,
            url: &url,
            headers,
            body,
            // The address is the owner's own setting.
            reach: Reach::Trusted,
            first_byte: None,
        };
        let got = self.upstream.open(ask, facts).await.map_err(|failed| {
            let why = match failed {
                Failed::Tls(_) => "tls",
                Failed::Http => "http",
                Failed::Busy => return Lost::Node("busy"),
                failed => return Lost::Unreachable(failed.to_string()),
            };
            let mut odd = self.odd.lock().unwrap_or_else(PoisonError::into_inner);
            *odd = Some((server.base.clone(), Instant::now()));
            Lost::Node(why)
        })?;
        // `redirect: "error"`.
        if matches!(got.status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err(gone("sent elsewhere"));
        }
        let coding = got.headers.get(header::CONTENT_ENCODING);
        if got.status.is_success()
            && coding
                .is_some_and(|c| !c.is_empty() && !c.as_bytes().eq_ignore_ascii_case(b"identity"))
        {
            return Err(Lost::Node("encoding"));
        }
        Ok(got)
    }

    /// The headers that let this server in.
    fn admitted(server: Option<&Server>) -> Result<HeaderMap, Lost> {
        let headers = server.map_or_else(|| Ok(HeaderMap::new()), Server::headers);
        headers.map_err(|why| Lost::Unreachable(why.into()))
    }

    /// relayJellyfin.
    pub async fn pass_on(&self, ctx: &Ctx<'_>, pass: Pass<'_>) -> Result<Response<Body>, Left> {
        let server = Server::of(ctx.config);
        let is_head = *ctx.request.method == Method::HEAD;
        let asked = async {
            let mut headers = Self::admitted(server.as_ref())?;
            let range = ctx.request.headers.get(header::RANGE);
            if let Some(range) = range.filter(|r| pass.range && !r.is_empty()) {
                headers.insert(header::RANGE, range.clone());
            }
            let method = if is_head { Method::HEAD } else { Method::GET };
            self.open(server.as_ref(), ctx.facts, method, pass.path, headers)
                .await
        };
        let failed = |status, message| Ok(error(ctx, status, message));
        let got = match asked.await {
            Ok(got) => got,
            Err(Lost::Node(why)) => return Err(why),
            Err(Lost::Unreachable(why)) => {
                ctx.access_log
                    .line(format!("[jellyfin] relay failed: {why}"));
                return failed(StatusCode::BAD_GATEWAY, "Jellyfin is not reachable");
            }
        };
        if got.status == StatusCode::RANGE_NOT_SATISFIABLE {
            let size = got.headers.get(header::CONTENT_RANGE).cloned();
            let size = size.unwrap_or(HeaderValue::from_static("bytes */0"));
            return no_range(ctx, size).await;
        }
        if got.status == StatusCode::NOT_FOUND {
            return failed(StatusCode::NOT_FOUND, "Jellyfin no longer has this file");
        }
        if !got.status.is_success() {
            return failed(StatusCode::BAD_GATEWAY, "Jellyfin could not send this file");
        }
        let mut headers = HeaderMap::new();
        let in_chunks = got.headers.contains_key(header::TRANSFER_ENCODING);
        for name in [
            header::CONTENT_LENGTH,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
        ] {
            let value = got.headers.get(&name).filter(|v| !v.is_empty());
            if let Some(value) = value.filter(|_| name != header::CONTENT_LENGTH || !in_chunks) {
                headers.insert(name, value.clone());
            }
        }
        let kind = got.headers.get(header::CONTENT_TYPE);
        let kind = kind.and_then(|k| k.to_str().ok()).filter(|k| !k.is_empty());
        let kind = kind.unwrap_or(pass.kind);
        match page_kind(kind) {
            Page::No => {}
            Page::Message => {
                return failed(StatusCode::BAD_GATEWAY, "Jellyfin could not send this file");
            }
            Page::Drawing => {
                let policy = HeaderValue::from_static(SVG_POLICY);
                headers.insert(header::CONTENT_SECURITY_POLICY, policy);
            }
            Page::Yes => {
                headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
            }
        }
        if !headers.contains_key(header::CONTENT_TYPE) {
            let kind = HeaderValue::from_str(kind).map_err(|_| "type")?;
            headers.insert(header::CONTENT_TYPE, kind);
        }
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(pass.cache));
        let made = Made {
            status: got.status,
            fixed: true,
            headers,
            payload: if is_head {
                Payload::Bytes(Bytes::new())
            } else {
                Payload::Stream(got.body.boxed_unsync())
            },
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }

    /// A picture, whole, for the copy that is kept of it (local_images.rs). `name`: its name in the log.
    pub async fn picture(
        &self,
        config: &Config,
        facts: &Facts,
        drawing: &Drawing,
        name: &str,
    ) -> Drawn {
        let server = Server::of(config);
        // Whether Jellyfin was there just before: what goes wrong then is the picture's.
        let mut is_there = false;
        // Whether it said that it has no picture, instead of breaking off.
        let mut is_refused = false;
        let read = async {
            let size = self.size_of(server.as_ref(), facts, drawing).await?;
            is_there = true;
            if let Some((width, height)) = size
                && width.saturating_mul(height) > PIXELS_MAX
            {
                crate::log(serde_json::json!({
                    "event": "jellyfin_picture_too_large", "picture": name, "width": width, "height": height,
                }));
                return Ok(Drawn::TooLarge);
            }
            let headers = Self::admitted(server.as_ref())?;
            let (path, once) = (drawing.path(), Some(crate::body::empty()));
            let got = self
                .send(server.as_ref(), facts, Method::GET, &path, headers, once)
                .await?;
            if got.status == StatusCode::NOT_FOUND {
                return Ok(Drawn::Missing);
            }
            let kind = got.headers.get(header::CONTENT_TYPE);
            let kind = kind.and_then(|k| k.to_str().ok()).unwrap_or("");
            let is_picture = matches!(page_kind(kind), Page::No | Page::Drawing);
            if !got.status.is_success() || !is_picture {
                is_refused = true;
                let status = got.status.as_u16();
                return Err(Lost::Unreachable(format!(
                    "no picture: status {status}, type {kind:?}"
                )));
            }
            let body = http_body_util::Limited::new(got.body, PICTURE_MAX);
            let bytes = body.collect().await;
            let bytes = bytes.map_err(|_| Lost::Unreachable("broke off, or too long".into()))?;
            Ok::<_, Lost>(Drawn::Picture(bytes.to_bytes().to_vec()))
        };
        let read = tokio::time::timeout(PICTURE_LIMIT, read).await;
        let (why, became) = match read {
            Ok(Ok(drawn)) => return drawn,
            Ok(Err(Lost::Node(why))) => return Drawn::Node(why),
            Ok(Err(Lost::Unreachable(why))) if is_there => {
                let again = self.size_of(server.as_ref(), facts, drawing);
                let is_still = tokio::time::timeout(STILL_LIMIT, again).await;
                let became = match is_still {
                    Ok(Ok(_)) if is_refused => Drawn::Failed,
                    _ => Drawn::Broke,
                };
                (why, became)
            }
            Ok(Err(Lost::Unreachable(why))) => (why, Drawn::Away),
            // Its disk may be starting.
            Err(_) => ("timed out".into(), Drawn::Away),
        };
        crate::log(serde_json::json!({
            "event": "jellyfin_picture_failed", "picture": name, "why": why,
            "is_left_for_long": matches!(became, Drawn::Broke),
        }));
        became
    }

    /// Jellyfin's width and height of a picture; it knows them without opening the file. None: it does not say.
    async fn size_of(
        &self,
        server: Option<&Server>,
        facts: &Facts,
        drawing: &Drawing,
    ) -> Result<Option<(u64, u64)>, Lost> {
        let headers = Self::admitted(server)?;
        let got = self
            .open(server, facts, Method::GET, &drawing.sizes(), headers)
            .await?;
        let status = got.status;
        if status.is_server_error()
            || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        {
            let status = status.as_u16();
            return Err(Lost::Unreachable(format!("no sizes: status {status}")));
        }
        if !status.is_success() {
            return Ok(None);
        }
        let body = http_body_util::Limited::new(got.body, SIZES_MAX);
        let bytes = body.collect().await;
        let bytes = bytes.map_err(|_| Lost::Unreachable("the sizes broke off".into()))?;
        let all = serde_json::from_slice(&bytes.to_bytes()).unwrap_or(Value::Null);
        Ok(drawing.size_in(&all))
    }

    /// One of Jellyfin's playlists, with its addresses leading back here, and whether there is one.
    /// `part`: what it was asked for as ("" for the first).
    pub async fn playlist(
        &self,
        ctx: &Ctx<'_>,
        path: &str,
        part: &str,
        link: &Link<'_>,
    ) -> Result<(Response<Body>, bool), Left> {
        let server = Server::of(ctx.config);
        let read = async {
            let headers = Self::admitted(server.as_ref())?;
            let got = self
                .open(server.as_ref(), ctx.facts, Method::GET, path, headers)
                .await?;
            if !got.status.is_success() {
                return Ok(None);
            }
            let body = http_body_util::Limited::new(got.body, PLAYLIST_MAX);
            let bytes = body.collect().await;
            let bytes = bytes.map_err(|_| Lost::Unreachable("the playlist broke off".into()))?;
            Ok::<_, Lost>(Some(bytes.to_bytes()))
        };
        let read = tokio::time::timeout(PLAYLIST_LIMIT, read).await;
        let read = read.unwrap_or_else(|_| Err(Lost::Unreachable("timed out: a playlist".into())));
        let failed = |message| text_answer(ctx, StatusCode::BAD_GATEWAY, message);
        const NONE: &str = "Jellyfin could not prepare this file";
        let bytes = match read {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok((failed(NONE).await?, false)),
            Err(Lost::Node(why)) => return Err(why),
            Err(Lost::Unreachable(why)) => {
                ctx.access_log
                    .line(format!("[jellyfin] playlist failed: {why}"));
                return Ok((failed("Jellyfin is not reachable").await?, false));
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let server = server.ok_or("odd_value")?;
        let Some(text) = rewritten(text, part, link, &server) else {
            return Ok((failed(NONE).await?, false));
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.apple.mpegurl"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        let made = Made {
            status: StatusCode::OK,
            fixed: false,
            headers,
            payload: Payload::Bytes(text.into()),
        };
        let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
        Ok((response, true))
    }

    /// jellyfinTokenWorks: whether a viewer's own login is still good. Ok(None): Jellyfin did not say.
    pub async fn login_works(
        &self,
        config: &Config,
        facts: &Facts,
        login: &str,
    ) -> Result<Option<bool>, Left> {
        let Some(server) = Server::of(config) else {
            return Ok(None);
        };
        let device = format!(
            r#"MediaBrowser Client="PortalCast", Device="PortalCast", DeviceId="portalcast-check", Version="1", Token="{login}""#
        );
        let Ok(mut device) = HeaderValue::from_str(&device) else {
            return Ok(None);
        };
        device.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, device);
        let asked = self.open(Some(&server), facts, Method::GET, "/Users/Me", headers);
        match tokio::time::timeout(LOGIN_LIMIT, asked).await {
            Ok(Ok(got)) => Ok(match got.status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Some(false),
                status => status.is_success().then_some(true),
            }),
            Ok(Err(Lost::Node(why))) => Err(why),
            Ok(Err(Lost::Unreachable(_))) | Err(_) => Ok(None),
        }
    }
}

/// A 416 as the library's routes give it: nothing in it, and no type.
pub async fn no_range(ctx: &Ctx<'_>, size: HeaderValue) -> Result<Response<Body>, Left> {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_RANGE, size);
    let made = Made {
        status: StatusCode::RANGE_NOT_SATISFIABLE,
        fixed: true,
        headers,
        payload: Payload::Bytes(Bytes::new()),
    };
    let mut response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
    response.headers_mut().remove(header::CONTENT_TYPE);
    Ok(response)
}

enum Page {
    No,
    Yes,
    /// SVG: shown, with nothing in it allowed to run.
    Drawing,
    /// JSON: something about a file, not one.
    Message,
}

/// jellyfinRelayedType: whether a browser would open this type as a page, or it is no file.
fn page_kind(kind: &str) -> Page {
    let name = kind.split(';').next().unwrap_or("").trim();
    let name = name.to_ascii_lowercase();
    match &*name {
        "image/svg+xml" => Page::Drawing,
        name if name.contains("json") => Page::Message,
        "text/html" => Page::Yes,
        name if name.ends_with("/xml") || name.ends_with("+xml") => Page::Yes,
        _ => Page::No,
    }
}

/// The track an app plays first: the default one, else the first. Some(None): there is none.
pub fn first_sound(tracks: Option<&str>) -> Option<Option<String>> {
    let Some(tracks) = tracks else {
        return Some(None);
    };
    let tracks: Vec<Value> = match serde_json::from_str(tracks).ok()? {
        Value::Null => return Some(None),
        Value::Array(tracks) => tracks,
        _ => return None,
    };
    let is_default = |t: &&Value| {
        t.get("default")
            .is_some_and(portalcast_net::outcome::truthy)
    };
    let Some(track) = tracks.iter().find(is_default).or(tracks.first()) else {
        return Some(None);
    };
    match track.as_object()?.get("codec") {
        Some(Value::String(codec)) => Some(Some(codec.to_lowercase())),
        // `String(codec)`.
        None => Some(Some("undefined".into())),
        Some(Value::Null) => Some(Some("null".into())),
        Some(_) => None,
    }
}

/// Sound a browser plays itself.
pub fn plays_sound(codec: &str) -> bool {
    matches!(codec, "aac" | "mp3" | "opus" | "vorbis" | "flac")
}

/// needsJellyfinTranscode, for a server whose setting `browserFallback` is on.
pub fn needs_converting(video: Option<&str>, sound: Option<&str>, container: Option<&str>) -> bool {
    let video = video.filter(|v| !v.is_empty());
    let container = container.filter(|c| !c.is_empty());
    video.is_some_and(|v| !matches!(v, "h264" | "vp8" | "vp9" | "av1"))
        || sound.is_some_and(|s| !plays_sound(s))
        || container
            .is_some_and(|c| !matches!(c, "mp4" | "m4v" | "mov" | "webm" | "mkv" | "matroska"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server {
            base: "http://Media.invalid:8096/jf".into(),
            key: "the-word".into(),
        }
    }

    const ITEM: &str = "0123456789abcdefABCDEF0123456789";
    const SOURCE: &str = "11111111-2222-3333-4444-5555555555aB";

    #[test]
    fn nothing_of_the_server_stays_in_a_playlist() {
        let ids = Ids {
            item: ITEM,
            source: SOURCE,
        };
        let secret = Secret::from_value("a secret of this test");
        let link = Link {
            ids: &ids,
            token: "T",
            secret: &secret,
        };
        let from = |part: &str, text: &str| {
            let text = format!("#EXTM3U\n{text}");
            let text = rewritten(&text, part, &link, &server()).unwrap();
            text.strip_prefix("#EXTM3U\n").unwrap().to_string()
        };
        let of = |text: &str| from("", text);
        let sign = |part: &str| secret.jellyfin_part_signature("T", part);
        let main = format!("part?t=T&p=main.m3u8&s={}", sign("main.m3u8"));
        assert_eq!(of("#X\r\nmain.m3u8\r\n"), format!("#X\n{main}\n"));
        assert_eq!(of("main.m3u8?API_key=the-word"), main);
        assert_eq!(of("main.m3u8?%61pi_key=the-word"), main);
        assert_eq!(of("#EXT-X-MEDIA:X=1"), "#EXT-X-MEDIA:X=1");
        assert_eq!(of("#X:URI=\"\",A=1"), "#X:URI=\"\",A=1");
        assert_eq!(
            of("#X:URI=\"main.m3u8\",A=1"),
            format!("#X:URI=\"{main}\",A=1")
        );
        for line in [
            "http://media.invalid:8096/jf/a.ts",
            "/jf/main.m3u8",
            "#X URI=\"http://media.invalid/a\"",
            "#X URI=\"/jf/a.ts\"",
            "#from MEDIA.invalid:8096",
            "main.m3u8?x=the-word",
            "#the-word",
            "stream.mp4?VideoCodec=h264",
        ] {
            assert_eq!(of(line), "#", "{line}");
        }
        // A subtitle's parts lie beside its playlist.
        let part = format!("{SOURCE}/Subtitles/3/stream.vtt?a=1");
        let there = format!("{SOURCE}/Subtitles/3/subtitles.m3u8?x=1/2");
        let sent = from(&there, "stream.vtt?a=1");
        assert_eq!(
            sent,
            format!("part?t=T&p={}&s={}", encoded(&part), sign(&part))
        );
        for text in ["", "{\"a\":1}", "<html>"] {
            assert!(rewritten(text, "", &link, &server()).is_none(), "{text}");
        }
    }

    #[test]
    fn a_part_is_one_a_playlist_named() {
        let ids = Ids {
            item: ITEM,
            source: SOURCE,
        };
        let secret = Secret::from_value("a secret of this test");
        let plain = SOURCE.replace('-', "");
        for part in [
            "main.m3u8",
            "main.m3u8?a=%20,b:c",
            "hls1/main/-1.mp4",
            "hls1/main/12.ts?runtimeTicks=0",
            &format!("{SOURCE}/Subtitles/12/subtitles.m3u8"),
            &format!("{plain}/Subtitles/1/Stream.vtt?a=1"),
        ] {
            assert!(is_playlist_part(part, &ids), "{part}");
            let signed = secret.jellyfin_part_signature("T", part);
            assert!(may_ask(part, &signed, "T", &ids, &secret));
            assert!(!may_ask(part, &signed, "other", &ids, &secret));
            assert!(!may_ask(&format!("{part}0"), &signed, "T", &ids, &secret));
            assert!(!may_ask(part, "", "T", &ids, &secret));
        }
        for part in [
            "",
            "/main.m3u8",
            "a//b",
            "../main.m3u8",
            "main.m3u8?b=../c",
            "main.m3u8#b",
            "main.m3u8\n",
            "main.m3u8?a?b",
            "stream",
            "stream.mp4?VideoCodec=h264",
            "master.m3u8",
            "live.m3u8",
            "hls1/other/1.ts",
            "hls1/main/x.ts",
            "hls1/main/1.mkv",
            "hls/main/stream.m3u8",
            &format!("{ITEM}/Subtitles/1/subtitles.m3u8"),
            &format!("{SOURCE}/Attachments/1"),
        ] {
            assert!(!is_playlist_part(part, &ids), "{part}");
        }
    }

    #[test]
    fn ids_are_hex_and_nothing_else() {
        let plain = "0123456789abcdefABCDEF0123456789";
        assert!(is_id(plain));
        assert!(is_id("01234567-89ab-cdef-ABCD-EF0123456789"));
        for id in [
            "",
            "0123",
            "0123456789abcdefABCDEF012345678g",
            "0123456789-abcdefABCDEF012345678",
            "../../../../../../../../../../ab",
        ] {
            assert!(!is_id(id), "{id}");
        }
        assert!(Ids::of(&format!("{plain}/{plain}/x")).is_some());
        assert!(Ids::of(plain).is_none());
    }

    #[test]
    fn a_page_is_not_opened_as_ours() {
        for kind in ["Text/HTML; charset=x", "application/xhtml+xml", " text/xml"] {
            assert!(matches!(page_kind(kind), Page::Yes), "{kind}");
        }
        assert!(matches!(page_kind("image/svg+xml"), Page::Drawing));
        assert!(matches!(page_kind("video/mp2t"), Page::No));
        assert!(matches!(
            page_kind("application/problem+json"),
            Page::Message
        ));
    }
}
