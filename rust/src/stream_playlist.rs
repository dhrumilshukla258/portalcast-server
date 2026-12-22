//! /api/proxy for an address that is not a file by its name (routes/streaming/proxy.ts): the
//! provider is asked what it is (HEAD), bytes are relayed (stream_relay.rs), and a playlist gets
//! links on this server for every address in it (streaming/playlistLinks.ts). This is a film's HLS
//! playlist and its variants, and the second playlist of a live channel (its audio, a nested one).
//!
//! The channel's own playlists, /live.m3u8 and /player, stay in Node: they share one table of
//! segments and one session with the provider (services/LiveStreamService.ts, routes/streaming/live.ts).
//!
//! What must stay true:
//! - A live channel's links are the same from one refresh to the next (players match entries by
//!   them): `mint_or_reuse`, with the app's network. A film's are new each time.
//! - A child gets the parent's details, never its address; `part` says what it is for.
//! - Provider answers are asked for again as Node does (streaming/httpClient.ts): after 1, 2, 4 s when there
//!   was none, after 10-30 s for a 429, never after a timeout or a refused address. Nothing is held
//!   meanwhile, and the wait ends when the app leaves.
//! - At most MAX_PLAYLIST of an answer is read; Node takes over past that.

use crate::body::Body;
use crate::hapi_bytes::{self, Made, Payload};
use crate::settings::js_trim;
use crate::stream_relay::{CODINGS, Lost, PLAYER, Play, Relays, VIDEO, host_of, is_packed};
use crate::stream_tokens::{Own, Part, network_of};
use crate::time::now_ms;
use crate::upstream::{Failed, Got};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use regex::Regex;
use std::io::Read as _;
use std::sync::LazyLock;
use std::time::Duration;
use url::Url;

/// A long film's playlist is a few hundred KB.
const MAX_PLAYLIST: usize = 8 * 1024 * 1024;
/// For the playlist's headers, and for a body that sends nothing.
const PLAYLIST_LIMIT: Duration = Duration::from_secs(15);
/// What axios sends for text, and the name it goes by where Node sets none.
const TEXT: &str = "application/json, text/plain, */*";
const AXIOS: &str = "axios/1.20.0";

static URI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"URI="([^"]+)""#).expect("URI attribute"));

/// What an address in a playlist is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Playlist,
    Key,
    File,
    Segment,
}

/// `/\.m3u8([?#]|$)/i`.
fn is_playlist_name(uri: &str) -> bool {
    let name = js_trim(uri).to_ascii_lowercase();
    name.match_indices(".m3u8").any(|(at, found)| {
        let rest = &name[at + found.len()..];
        rest.is_empty() || rest.starts_with(['?', '#'])
    })
}

fn tag_kind(tag: &str, uri: &str) -> Kind {
    let is = |names: &[&str]| {
        let name = tag.strip_prefix("#EXT-X-").and_then(|t| t.split_once(':'));
        name.is_some_and(|(name, _)| names.contains(&name))
    };
    if is(&["KEY", "SESSION-KEY"]) {
        Kind::Key
    } else if is(&["MEDIA", "I-FRAME-STREAM-INF", "RENDITION-REPORT"]) || is_playlist_name(uri) {
        Kind::Playlist
    } else {
        Kind::File
    }
}

/// The playlist with a link for each address: the lines between the tags, and each `URI="..."` in a
/// tag that is an http one (a data: or DRM address is the player's own). None: a line is no address.
fn rewrite(text: &str, base: &Url, mut link: impl FnMut(&str, Kind) -> String) -> Option<String> {
    let mut out = String::with_capacity(text.len() * 2);
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(['\n', '\r']).unwrap_or(rest.len());
        let line = &rest[..end];
        if line.starts_with('#') {
            out.push_str(&URI.replace_all(line, |found: &regex::Captures<'_>| {
                let (whole, uri) = (&found[0], &found[1]);
                match base.join(js_trim(uri)) {
                    Ok(address) if matches!(address.scheme(), "http" | "https") => {
                        format!("URI=\"{}\"", link(address.as_str(), tag_kind(line, uri)))
                    }
                    _ => whole.to_string(),
                }
            }));
        } else if js_trim(line).is_empty() {
            out.push_str(line);
        } else {
            let kind = if is_playlist_name(line) {
                Kind::Playlist
            } else {
                Kind::Segment
            };
            let address = base.join(js_trim(line)).ok()?;
            out.push_str(&link(address.as_str(), kind));
        }
        // The line break as it is.
        let next = rest[end..].chars().next().map_or(end, |_| end + 1);
        out.push_str(&rest[end..next]);
        rest = &rest[next..];
    }
    Some(out)
}

/// Why the provider's answer cannot be used.
enum Trouble {
    /// Left to Node.
    Node(&'static str),
    Lost(Lost),
    TooMany,
}

impl Trouble {
    /// As logSafe.ts reasonOf words it.
    fn reason(&self) -> String {
        match self {
            Trouble::Node(why) => (*why).to_string(),
            Trouble::Lost(lost) => lost.to_string(),
            Trouble::TooMany => "HTTP 429".into(),
        }
    }
}

/// httpClient.ts: asks, and asks again after a wait.
async fn ask(
    relays: &Relays,
    play: &Play<'_>,
    method: Method,
    headers: &HeaderMap,
    limit: Duration,
) -> Result<(Got, Url), Trouble> {
    // Node counts a retry before it looks whether one is left: at least one is made.
    let retries = play.ctx.retries.max(1);
    let mut tried = 0;
    loop {
        let asked = relays.follow(play.ctx, method.clone(), &play.url, headers, limit);
        let (trouble, wait) = match tokio::time::timeout(limit, asked).await {
            Err(_) => return Err(Trouble::Lost(Lost::Failed(Failed::Timeout("first byte")))),
            Ok(Ok((got, _))) if got.status == StatusCode::TOO_MANY_REQUESTS => (
                Trouble::TooMany,
                relays.pace.mul_f64(10.0 + 20.0 * random()),
            ),
            Ok(Ok(found)) => return Ok(found),
            Ok(Err(lost)) => {
                if let Some(why) = lost.for_node() {
                    return Err(Trouble::Node(why));
                }
                if let Lost::Failed(Failed::Refused { .. } | Failed::Timeout(_)) = lost {
                    return Err(Trouble::Lost(lost));
                }
                (Trouble::Lost(lost), relays.pace * (1 << tried.min(10)))
            }
        };
        if tried == retries {
            return Err(trouble);
        }
        tried += 1;
        tokio::time::sleep(wait).await;
    }
}

/// From 0 to 1.
fn random() -> f64 {
    let mut raw = [0u8; 4];
    let _ = getrandom::fill(&mut raw);
    f64::from(u32::from_le_bytes(raw)) / f64::from(u32::MAX)
}

/// The end of reading a body.
enum Read {
    Whole(Vec<u8>),
    Cut,
    Node(&'static str),
}

/// The body, unpacked unless it is an error page, which nobody reads.
async fn read(got: Got) -> Read {
    let packed = got.status.is_success() && is_packed(&got.headers);
    let coding = got.headers.get(header::CONTENT_ENCODING).cloned();
    let mut bytes = Vec::new();
    let mut body = got.body;
    loop {
        let frame = match tokio::time::timeout(PLAYLIST_LIMIT, body.frame()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(None) => break,
            Ok(Some(Err(_))) | Err(_) => return Read::Cut,
        };
        if let Ok(data) = frame.into_data() {
            if bytes.len() + data.len() > MAX_PLAYLIST {
                return Read::Node("large");
            }
            bytes.extend_from_slice(&data);
        }
    }
    if !packed {
        return Read::Whole(bytes);
    }
    let coding = coding.and_then(|v| v.to_str().ok().map(str::to_ascii_lowercase));
    let unpacked = tokio::task::spawn_blocking(move || {
        let most = MAX_PLAYLIST as u64 + 1;
        let mut out = Vec::new();
        let read = match coding.as_deref() {
            Some("gzip" | "x-gzip") => flate2::read::MultiGzDecoder::new(&*bytes)
                .take(most)
                .read_to_end(&mut out),
            Some("deflate") if bytes.first().is_some_and(|b| b & 0x0f == 8) => {
                flate2::read::ZlibDecoder::new(&*bytes)
                    .take(most)
                    .read_to_end(&mut out)
            }
            // br, zstd and the odd ones: Node knows them.
            _ => return None,
        };
        (read.is_ok() && out.len() <= MAX_PLAYLIST).then_some(out)
    });
    match unpacked.await.ok().flatten() {
        Some(bytes) => Read::Whole(bytes),
        None => Read::Node("encoding"),
    }
}

/// The answer to /api/proxy for this address.
pub(crate) async fn answer(
    relays: &Relays,
    play: &Play<'_>,
) -> Result<Response<Body>, &'static str> {
    let ctx = play.ctx;
    let mut lines = vec![play.arrow()];
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_static(TEXT));
    let agent = if ctx.direct_links { PLAYER } else { AXIOS };
    headers.insert(header::USER_AGENT, HeaderValue::from_static(agent));
    play.add_referer(&mut headers)?;
    headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(CODINGS));

    // axios reads 0 as no limit.
    let limit = if ctx.timeout.is_zero() {
        VIDEO.first_byte
    } else {
        ctx.timeout
    };
    match ask(relays, play, Method::HEAD, &headers, limit).await {
        Ok((got, _)) => {
            let kind = got.headers.get(header::CONTENT_TYPE);
            let kind = kind.and_then(|v| v.to_str().ok()).unwrap_or("");
            if kind.contains("video/") || kind.contains("application/octet-stream") {
                lines.push(format!(
                    "[SmartProxy] Detected binary content ({kind}), streaming directly."
                ));
                drop(got);
                return relays.bytes(play, lines).await;
            }
        }
        Err(Trouble::Node(why)) => {
            relays.leave(play, why);
            return Err(why);
        }
        Err(trouble) => lines.push(format!(
            "[SmartProxy] HEAD request to {} failed ({}), falling back to GET",
            host_of(&play.url),
            trouble.reason()
        )),
    }

    let (got, from) = match ask(relays, play, Method::GET, &headers, PLAYLIST_LIMIT).await {
        Ok(found) => found,
        Err(Trouble::Node(why)) => {
            relays.leave(play, why);
            return Err(why);
        }
        Err(trouble) => {
            play.say(lines);
            let (status, error) = match &trouble {
                Trouble::TooMany => (Some(429), "Request failed with status code 429".into()),
                other => (None, other.reason()),
            };
            return Ok(play.failed(status, &error, &trouble.reason()));
        }
    };
    let status = got.status;
    let bytes = match read(got).await {
        Read::Whole(bytes) => bytes,
        Read::Cut => {
            play.say(lines);
            let reason = format!("HTTP {}", status.as_u16());
            return Ok(play.failed(Some(status.as_u16()), "stream has been aborted", &reason));
        }
        // An error is answered by its status alone.
        Read::Node(_) if status.as_u16() >= 400 => Vec::new(),
        Read::Node(why) => {
            relays.leave(play, why);
            return Err(why);
        }
    };
    relays.reads_well(&play.url);
    if status.is_redirection() {
        return Err("status");
    }
    if !status.is_success() {
        play.say(lines);
        ctx.events.failed(
            &play.token,
            &play.entry,
            Some(status.as_u16()),
            "Failed to fetch stream",
            Some(&*play.entry.resource),
            now_ms(),
        );
        return Ok(play.error(status, "Failed to fetch stream"));
    }

    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut headers = HeaderMap::new();
    let body = if text.starts_with("#EXTM3U") {
        let kind = HeaderValue::from_static("application/vnd.apple.mpegurl");
        headers.insert(header::CONTENT_TYPE, kind);
        rewrite(text, &from, linker(play)).ok_or("line")?
    } else {
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        text.to_string()
    };
    let made = Made {
        status: StatusCode::OK,
        fixed: false,
        headers,
        payload: Payload::Bytes(Bytes::from(body)),
    };
    let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
    play.say(lines);
    Ok(play.logged(response))
}

/// playlistLinks.ts relayLink for the addresses in this playlist.
fn linker(play: &Play<'_>) -> impl FnMut(&str, Kind) -> String {
    let (tokens, entry) = (play.ctx.tokens, &play.entry);
    let meta = tokens.child(&play.token, entry);
    // A live channel's second playlist keeps its links.
    let live = entry.own.part == Some(Part::Playlist);
    let network = network_of(play.ctx.ip).filter(|_| live);
    let now = now_ms();
    move |address, kind| {
        let part = match kind {
            Kind::Key => Some(Part::Key),
            Kind::File => Some(Part::File),
            Kind::Playlist if live => Some(Part::Playlist),
            Kind::Segment if live => Some(Part::File),
            Kind::Playlist | Kind::Segment => None,
        };
        let own = Own {
            part,
            brief: live && part.is_some(),
            network: network.clone(),
            ..Own::default()
        };
        let (user, referer) = (&*entry.user, entry.referer.as_deref());
        let token = if live {
            tokens.mint_or_reuse(address, user, referer, &meta, own, now)
        } else {
            tokens.mint(address, user, referer, &meta, own, now)
        };
        let route = if kind == Kind::Playlist {
            "/api/proxy"
        } else {
            "/api/proxy/stream"
        };
        format!("{route}?t={}", token.hex())
    }
}
