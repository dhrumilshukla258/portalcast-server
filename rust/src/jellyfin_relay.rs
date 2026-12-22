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
//!
//! Better than Node on purpose (`rust` in the recording): a tag with an address that may not be asked
//! for is left out, keys are taken out of a playlist's addresses, and what would open as a page of this
//! server (HTML, or a drawing with scripts) does not.
//!
//! Left to Node: a Jellyfin whose TLS or HTTP this cannot speak (remembered for ten minutes), bodies in
//! a coding, installs with an outbound proxy.

use crate::body::Body;
use crate::hapi_bytes::{self, Made, Payload};
use crate::local_files::{Config, Ctx, Left, error, text_answer};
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
pub(crate) const ROOT: &str = "jellyfin";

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
const LOGIN_LIMIT: Duration = Duration::from_secs(8);
const ODD_FOR: Duration = Duration::from_secs(600);
/// Names a key goes by in Jellyfin's addresses, in lower case.
const KEY_NAMES: [&str; 4] = ["api_key", "apikey", "x-emby-token", "x-mediabrowser-token"];

/// jellyfinConfig(): the server and the key it is asked with.
pub(crate) struct Server {
    pub base: String,
    key: String,
}

impl Server {
    pub fn of(config: &Config) -> Option<Server> {
        let base = crate::jellyfin::base_url(&config.jellyfin_url, &config.jellyfin_key)?;
        let key = crate::settings::js_trim(&config.jellyfin_key).to_string();
        Some(Server { base, key })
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
pub(crate) fn is_id(id: &str) -> bool {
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
pub(crate) struct Ids<'a> {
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
pub(crate) fn session_of(token: &str) -> String {
    let mut hash = crate::local_images::sha1(token);
    hash.truncate(32);
    hash
}

/// jellyfinImagePath.
pub(crate) fn picture_path(item: &str, kind: &str, width: Option<u32>) -> Option<String> {
    let name = match kind {
        "backdrop" => "Backdrop/0",
        "logo" => "Logo",
        _ => "Primary",
    };
    let scale = width.map_or(String::new(), |w| format!("?maxWidth={w}&quality=90"));
    is_id(item).then(|| format!("/Items/{item}/Images/{name}{scale}"))
}

/// jellyfinDirectLink: a link the app plays by itself, with the viewer's own login.
pub(crate) fn direct_link(
    config: &Config,
    ids: &Ids<'_>,
    login: &str,
    token: &str,
    converted: bool,
) -> Option<String> {
    let own = crate::jellyfin::base_url(&config.jellyfin_app_url, "set");
    let base = own.or_else(|| Server::of(config).map(|s| s.base))?;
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

/// isSafePart: an address in Jellyfin's playlists, relative to the item's own.
pub(crate) fn is_safe_part(part: &str) -> bool {
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[A-Za-z0-9._~-][A-Za-z0-9._~/-]*(\?[A-Za-z0-9._~%=&+:,-]*)?$")
            .expect("part pattern")
    });
    PART.is_match(part) && !part.contains("..") && !part.contains("//")
}

/// The part without a key in its query: this server sends its own in a header.
pub(crate) fn without_key(part: &str) -> String {
    let Some((path, query)) = part.split_once('?') else {
        return part.to_string();
    };
    let is_key = |pair: &&str| {
        let name = pair.split('=').next().unwrap_or("");
        let name = crate::catalog_route::decoded(name).unwrap_or_default();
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

/// rewritePlaylist: every address leads back here (`part?t=&p=`).
fn rewritten(text: &str, token: &str, server: &Server) -> String {
    static URI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"URI="([^"]+)""#).expect("address pattern"));
    let via = |uri: &str| format!("part?t={token}&p={}", encoded(&without_key(uri)));
    let mut out = String::with_capacity(text.len() * 2);
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        let is_last = lines.peek().is_none();
        let line = match line.strip_suffix('\r') {
            Some(line) if !is_last => line,
            _ => line,
        };
        let trimmed = crate::settings::js_trim(line);
        if trimmed.is_empty() {
            out.push_str(line);
        } else if trimmed.starts_with('#') {
            let is_safe = URI.captures_iter(line).all(|c| is_safe_part(&c[1]));
            let tag = URI.replace_all(line, |c: &regex::Captures<'_>| {
                format!("URI=\"{}\"", via(&c[1]))
            });
            out.push_str(if is_safe && !server.is_in(&tag) {
                &tag
            } else {
                "#"
            });
        } else {
            let part = Some(trimmed).filter(|p| is_safe_part(p)).map(via);
            let part = part.filter(|p| !server.is_in(p));
            out.push_str(part.as_deref().unwrap_or("#"));
        }
        if !is_last {
            out.push('\n');
        }
    }
    out
}

/// Why there is no answer of Jellyfin's.
enum Lost {
    /// Node may do better.
    Node(Left),
    /// The reason, for the log: never an address.
    Unreachable(String),
}

/// How an answer of Jellyfin's goes on to the app.
pub(crate) struct Pass<'a> {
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
        let upstream = Upstream::new(resolver, LIMITS);
        Self::with(upstream, crate::upstream::environment_is_direct())
    }

    fn with(upstream: Arc<Upstream>, direct: bool) -> Self {
        Jellyfin {
            upstream,
            direct,
            odd: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn detoured(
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
        if is_odd { Err("odd_host") } else { Ok(()) }
    }

    /// jellyfinFetch.
    async fn open(
        &self,
        server: Option<&Server>,
        facts: &Facts,
        method: Method,
        path: &str,
        mut headers: HeaderMap,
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
            body: None,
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
        let mut headers = HeaderMap::new();
        let Some(server) = server else {
            return Ok(headers);
        };
        let key = &server.key;
        let device = format!(
            r#"MediaBrowser Client="PortalCast", Device="PortalCast Server", DeviceId="portalcast-server", Version="1", Token="{key}""#
        );
        let emby = HeaderName::from_static("x-emby-token");
        for (name, value) in [(header::AUTHORIZATION, &device), (emby, key)] {
            let value = HeaderValue::from_str(value);
            let mut value = value.map_err(|_| Lost::Unreachable("the key is no header".into()))?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        Ok(headers)
    }

    /// relayJellyfin.
    pub(crate) async fn pass_on(
        &self,
        ctx: &Ctx<'_>,
        pass: Pass<'_>,
    ) -> Result<Response<Body>, Left> {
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
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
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

    /// One of Jellyfin's playlists, with its addresses leading back here; `token`: the app's. Then
    /// whether there is one.
    pub(crate) async fn playlist(
        &self,
        ctx: &Ctx<'_>,
        path: &str,
        token: &str,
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
        let bytes = match read {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok((failed("Jellyfin could not prepare this file").await?, false)),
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
            payload: Payload::Bytes(rewritten(text, token, &server).into()),
        };
        let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
        Ok((response, true))
    }

    /// jellyfinTokenWorks: whether a viewer's own login is still good.
    pub(crate) async fn login_works(
        &self,
        config: &Config,
        facts: &Facts,
        login: &str,
    ) -> Result<bool, Left> {
        let Some(server) = Server::of(config) else {
            return Ok(false);
        };
        let device = format!(
            r#"MediaBrowser Client="PortalCast", Device="PortalCast Server", DeviceId="portalcast-check", Version="1", Token="{login}""#
        );
        let Ok(mut device) = HeaderValue::from_str(&device) else {
            return Ok(false);
        };
        device.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, device);
        let asked = self.open(Some(&server), facts, Method::GET, "/Users/Me", headers);
        match tokio::time::timeout(LOGIN_LIMIT, asked).await {
            Ok(Ok(got)) => Ok(got.status.is_success()),
            Ok(Err(Lost::Node(why))) => Err(why),
            Ok(Err(Lost::Unreachable(_))) | Err(_) => Ok(false),
        }
    }
}

/// A 416 as the library's routes give it: nothing in it, and no type.
pub(crate) async fn no_range(ctx: &Ctx<'_>, size: HeaderValue) -> Result<Response<Body>, Left> {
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
}

/// Whether a browser would open this type as a page.
fn page_kind(kind: &str) -> Page {
    let name = kind.split(';').next().unwrap_or("").trim();
    let name = name.to_ascii_lowercase();
    match &*name {
        "image/svg+xml" => Page::Drawing,
        "text/html" | "text/xml" | "application/xml" => Page::Yes,
        name if name.ends_with("+xml") => Page::Yes,
        _ => Page::No,
    }
}

/// The track an app plays first: the default one, else the first. Some(None): there is none.
pub(crate) fn first_sound(tracks: Option<&str>) -> Option<Option<String>> {
    let Some(tracks) = tracks else {
        return Some(None);
    };
    let tracks: Vec<Value> = match serde_json::from_str(tracks).ok()? {
        Value::Null => return Some(None),
        Value::Array(tracks) => tracks,
        _ => return None,
    };
    let is_default = |t: &&Value| t.get("default").is_some_and(crate::auth::truthy);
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
pub(crate) fn plays_sound(codec: &str) -> bool {
    matches!(codec, "aac" | "mp3" | "opus" | "vorbis" | "flac")
}

/// needsJellyfinTranscode, for a server whose setting `browserFallback` is on.
pub(crate) fn needs_converting(
    video: Option<&str>,
    sound: Option<&str>,
    container: Option<&str>,
) -> bool {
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

    #[test]
    fn nothing_of_the_server_stays_in_a_playlist() {
        let of = |text: &str| rewritten(text, "T", &server());
        assert_eq!(of("#X\r\na.ts\r\n"), "#X\npart?t=T&p=a.ts\n");
        assert_eq!(of("a.ts?API_key=the-word"), "part?t=T&p=a.ts");
        assert_eq!(of("a.ts?%61pi_key=the-word&x=1"), "part?t=T&p=a.ts%3Fx%3D1");
        assert_eq!(of("#EXT-X-MEDIA:X=1"), "#EXT-X-MEDIA:X=1");
        for line in [
            "http://media.invalid:8096/jf/a.ts",
            "/jf/a.ts",
            "#X URI=\"http://media.invalid/a\"",
            "#X URI=\"/jf/a.ts\"",
            "#from MEDIA.invalid:8096",
            "a.ts?x=the-word",
            "#the-word",
        ] {
            assert_eq!(of(line), "#", "{line}");
        }
    }

    #[test]
    fn a_part_stays_below_its_item() {
        for part in ["a.ts", "hls1/main/-1.mp4?a=%20,b:c", "-x", "~a/b"] {
            assert!(is_safe_part(part), "{part}");
        }
        for part in [
            "",
            "/a",
            "a//b",
            "../a",
            "a/../b",
            "a?b=../c",
            "a b",
            "a#b",
            "a\\b",
            "%2e%2e/a",
            "http://a/b",
            "?a=1",
            "a.ts\n",
            "é",
            "a?b?c",
        ] {
            assert!(!is_safe_part(part), "{part}");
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
    }
}
