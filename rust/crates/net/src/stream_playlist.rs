//! /api/proxy for an address that is not a file by its name (routes/streaming/proxy.ts): the
//! provider is asked what it is (HEAD), bytes are relayed (stream_relay.rs), and a playlist gets
//! links on this server for every address in it (streaming/playlistLinks.ts). This is a film's HLS
//! playlist and its variants, and the second playlist of a live channel (its audio, a nested one).
//!
//! The channel's own playlists, /live.m3u8 and /player, are live.rs and live_portal.rs.
//!
//! What must stay true:
//! - A live channel's links are the same from one refresh to the next (players match entries by
//!   them): `mint_or_reuse`, with the app's network. A film's are new each time.
//! - A child gets the parent's details, never its address; `part` says what it is for.
//! - Provider answers are asked for again as Node does (streaming/httpClient.ts): after 1, 2, 4 s when there
//!   was none, after 10-30 s for a 429, never after a timeout or a refused address. Nothing is held
//!   meanwhile, and the wait ends when the app leaves.
//! - A playlist with more addresses than any real one has gets no links (`has_too_many_links`).
//! - At most MAX_PLAYLIST of an answer is read. What is longer is a stream without an end, not a
//!   playlist, and fails here: Node would hold all of it.
//! - A film whose server refuses HEAD is known by its size, or by its type when it does not tell that, and then
//!   by its first bytes; it is relayed from the answer that is open. The app's range goes with that request. Its next requests go straight to the film (`Relays::keep_film`).

use crate::body::Body;
use crate::hapi_bytes::{self, Made, Payload};
use crate::settings::js_trim;
use crate::stream_relay::{CODINGS, Ctx, Lost, PLAYER, Play, Relays, host_of, is_packed};
use crate::stream_tokens::{Entry, Meta, Own, Part, StreamTokens, network_of};
use crate::time::now_ms;
use crate::upstream::{Failed, Got};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use regex::Regex;
use std::borrow::Cow;
use std::io::Read as _;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use url::Url;

/// A long film's playlist is a few hundred KB.
pub const MAX_PLAYLIST: usize = 8 * 1024 * 1024;
/// Each address becomes a link that is kept for hours. A day in segments of one second has 86,400.
const MAX_LINKS: usize = 100_000;
/// What a playlist's addresses may hold together, written in full.
const MAX_ADDRESSES: usize = 64 * 1024 * 1024;
/// What the names of a live channel's segments may: each holds the channel's address and its playlist's name.
const MAX_NAMES: usize = 2 * MAX_ADDRESSES;
/// Why such a playlist fails, for the log.
pub const TOO_LARGE: &str = "larger than any playlist";
/// Enough to know a playlist by, with a byte order mark.
const FIRST_BYTES: usize = 16;
/// For the playlist's headers, and for a body that sends nothing.
pub const PLAYLIST_LIMIT: Duration = Duration::from_secs(15);
/// What axios sends for text, and the name it goes by where Node sets none.
pub const TEXT: &str = "application/json, text/plain, */*";
pub const AXIOS: &str = "axios/1.20.0";

static URI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"URI="([^"]+)""#).expect("URI attribute"));

/// What an address in a playlist is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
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

/// playlistLinks.ts rewriteTag: each `URI="..."` in a tag that is an http address as a link (a data: or
/// DRM address is the player's own).
pub fn rewrite_tag<'a>(
    tag: &'a str,
    base: &Url,
    link: &mut impl FnMut(&str, Kind) -> String,
) -> Cow<'a, str> {
    URI.replace_all(tag, |found: &regex::Captures<'_>| {
        let (whole, uri) = (&found[0], &found[1]);
        match base.join(js_trim(uri)) {
            Ok(address) if matches!(address.scheme(), "http" | "https") => {
                format!("URI=\"{}\"", link(address.as_str(), tag_kind(tag, uri)))
            }
            _ => whole.to_string(),
        }
    })
}

/// The addresses in a line, as many as it may have at most.
fn links_in(line: &str) -> usize {
    if line.starts_with('#') {
        line.matches("URI=\"").count()
    } else {
        usize::from(!js_trim(line).is_empty())
    }
}

/// Whether the links of a live playlist's lines hold too much together, when each is kept with `name` bytes.
pub fn has_too_long_names<'a>(lines: impl Iterator<Item = &'a str>, name: usize) -> bool {
    lines.map(links_in).sum::<usize>().saturating_mul(name) > MAX_NAMES
}

/// Whether a playlist names more than any real one does. Asked before the first link is made; `from`: where it was read,
/// which a short address is completed with.
pub fn has_too_many_links(text: &str, from: &Url) -> bool {
    let lines = || text.split(['\n', '\r']);
    let links: usize = lines().map(links_in).sum();
    if links > MAX_LINKS {
        return true;
    }
    // No address is longer than this: a byte is written as three at most.
    if links * from.as_str().len() + text.len() * 3 <= MAX_ADDRESSES {
        return false;
    }
    let mut size = 0;
    let mut is_over = |uri: &str| {
        let address = from.join(js_trim(uri));
        size += address.map_or(0, |address| address.as_str().len());
        size > MAX_ADDRESSES
    };
    lines().any(|line| {
        if line.starts_with('#') {
            URI.captures_iter(line).any(|found| is_over(&found[1]))
        } else {
            links_in(line) > 0 && is_over(line)
        }
    })
}

/// The playlist with a link for each address: the lines between the tags, and those in the
/// tags. None: a line is no address.
fn rewrite(text: &str, base: &Url, mut link: impl FnMut(&str, Kind) -> String) -> Option<String> {
    let mut out = String::with_capacity(text.len() * 2);
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(['\n', '\r']).unwrap_or(rest.len());
        let line = &rest[..end];
        if line.starts_with('#') {
            out.push_str(&rewrite_tag(line, base, &mut link));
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
pub enum Trouble {
    /// Left to Node.
    Node(&'static str),
    Lost(Lost),
    TooMany,
}

impl Trouble {
    /// As logSafe.ts reasonOf words it.
    pub fn reason(&self) -> String {
        match self {
            Trouble::Node(why) => (*why).to_string(),
            Trouble::Lost(lost) => lost.to_string(),
            Trouble::TooMany => "HTTP 429".into(),
        }
    }
}

/// httpClient.ts: asks, and asks again after a wait.
pub async fn ask(
    relays: &Relays,
    ctx: &Ctx<'_>,
    url: &Url,
    method: Method,
    headers: &HeaderMap,
    limit: Duration,
) -> Result<(Got, Url), Trouble> {
    // Node counts a retry before it looks whether one is left: at least one is made.
    let retries = ctx.retries.max(1);
    let mut tried = 0;
    loop {
        let asked = relays.follow(ctx, method.clone(), url, headers, limit);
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
pub enum Read {
    Whole(Vec<u8>),
    Cut,
    /// More than the most that was asked for.
    Large,
    Node(&'static str),
}

/// A body as it comes, to its end or a little beyond a size.
pub enum Taken {
    Whole(Vec<u8>),
    /// Larger: the answer again, with what was read put back.
    Large(Box<Got>),
    Cut,
}

pub async fn take(mut got: Got, most: usize) -> Taken {
    let mut bytes = Vec::new();
    loop {
        let frame = match tokio::time::timeout(PLAYLIST_LIMIT, got.body.frame()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(None) => return Taken::Whole(bytes),
            Ok(Some(Err(_))) | Err(_) => return Taken::Cut,
        };
        if let Ok(data) = frame.into_data() {
            bytes.extend_from_slice(&data);
            if bytes.len() > most {
                got.body.put_back(bytes);
                return Taken::Large(Box::new(got));
            }
        }
    }
}

/// The body, unpacked unless it is an error page, which nobody reads.
/// At most `most` bytes, packed or not.
pub async fn read(got: Got, most: usize) -> Read {
    let packed = got.status.is_success() && is_packed(&got.headers);
    let coding = got.headers.get(header::CONTENT_ENCODING).cloned();
    let bytes = match take(got, most).await {
        Taken::Whole(bytes) => bytes,
        Taken::Large(_) => return Read::Large,
        Taken::Cut => return Read::Cut,
    };
    if !packed {
        return Read::Whole(bytes);
    }
    let coding = coding.and_then(|v| v.to_str().ok().map(str::to_ascii_lowercase));
    let unpacked = tokio::task::spawn_blocking(move || {
        let limit = most as u64 + 1;
        let mut out = Vec::new();
        let read = match coding.as_deref() {
            Some("gzip" | "x-gzip") => flate2::read::MultiGzDecoder::new(&*bytes)
                .take(limit)
                .read_to_end(&mut out),
            Some("deflate") if bytes.first().is_some_and(|b| b & 0x0f == 8) => {
                flate2::read::ZlibDecoder::new(&*bytes)
                    .take(limit)
                    .read_to_end(&mut out)
            }
            // br, zstd and the odd ones: Node knows them.
            _ => return None,
        };
        read.is_ok().then_some(out)
    });
    match unpacked.await.ok().flatten() {
        Some(bytes) if bytes.len() > most => Read::Large,
        Some(bytes) => Read::Whole(bytes),
        None => Read::Node("encoding"),
    }
}

/// Whether an answer may be a film by its type. Relayed, a playlist's addresses would go out as they are.
fn may_be_film(headers: &HeaderMap) -> bool {
    let kind = headers.get(header::CONTENT_TYPE);
    let kind = kind.map(|v| String::from_utf8_lossy(v.as_bytes()).to_ascii_lowercase());
    let is_text = |kind: String| kind.contains("mpegurl") || kind.trim_start().starts_with("text/");
    !is_packed(headers) && !kind.is_some_and(is_text)
}

/// Whether this is a film, or a part of one, by its size: some servers call their playlists video too.
fn is_film(got: &Got) -> bool {
    let text = |name: HeaderName| got.headers.get(name).and_then(|v| v.to_str().ok());
    let size = match got.status {
        StatusCode::OK => text(header::CONTENT_LENGTH),
        StatusCode::PARTIAL_CONTENT => text(header::CONTENT_RANGE).and_then(|v| {
            let (part, all) = v.rsplit_once('/')?;
            // A size it does not know: at least up to the end of this part.
            let is_told = all.trim() != "*";
            Some(if is_told {
                all
            } else {
                part.rsplit_once('-')?.1
            })
        }),
        _ => None,
    };
    let size = size.and_then(|size| size.trim().parse::<u64>().ok());
    may_be_film(&got.headers) && size.is_some_and(|n| n > MAX_PLAYLIST as u64)
}

/// Whether the type says a film: the first bytes are enough then.
fn says_film(headers: &HeaderMap) -> bool {
    let kind = headers.get(header::CONTENT_TYPE);
    let kind = kind.and_then(|v| v.to_str().ok()).unwrap_or("");
    let kind = kind.trim_start().to_ascii_lowercase();
    kind.starts_with("video/") || kind.starts_with("application/octet-stream")
}

/// Passes on the answer that is open: some links work once. `is_asked`: it is for the range the app wants.
async fn film(
    relays: &Relays,
    play: &Play<'_>,
    got: Got,
    lines: Vec<String>,
    is_asked: bool,
) -> Result<Response<Body>, &'static str> {
    relays.keep_film(&play.url);
    if !is_asked {
        drop(got);
        return relays.bytes(play, lines).await;
    }
    play.touch();
    relays.passed(play, got, lines).await
}

fn is_playlist(bytes: &[u8]) -> bool {
    let mark = "\u{feff}".as_bytes();
    bytes
        .strip_prefix(mark)
        .unwrap_or(bytes)
        .starts_with(b"#EXTM3U")
}

/// Whether an app wants a film from its beginning, so that an answer without a range will do.
fn is_from_start(headers: &HeaderMap) -> bool {
    let range = headers.get(header::RANGE).map(HeaderValue::as_bytes);
    range.is_none_or(|range| range.is_empty() || range.starts_with(b"bytes=0-"))
}

/// Whether an app wants all there is from there on, not a few bytes to look at (`bytes=0-1`).
fn is_to_the_end(headers: &HeaderMap) -> bool {
    let range = headers.get(header::RANGE).map(HeaderValue::as_bytes);
    range.is_none_or(|range| range.is_empty() || range.trim_ascii_end().ends_with(b"-"))
}

/// The answer to /api/proxy for this address.
pub async fn answer(relays: &Relays, play: &Play<'_>) -> Result<Response<Body>, &'static str> {
    let ctx = play.ctx;
    let mut lines = vec![play.arrow()];
    if relays.is_film(&play.url) {
        let response = relays.bytes(play, lines).await?;
        if !may_be_film(response.headers()) {
            relays.forget_film(&play.url);
        }
        return Ok(response);
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_static(TEXT));
    let agent = if ctx.direct_links { PLAYER } else { AXIOS };
    headers.insert(header::USER_AGENT, HeaderValue::from_static(agent));
    play.add_referer(&mut headers)?;
    headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(CODINGS));

    let is_refused = match ask(relays, ctx, &play.url, Method::HEAD, &headers, ctx.limit()).await {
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
            got.status.as_u16() >= 400
        }
        Err(Trouble::Node(why)) => {
            relays.leave(play, why);
            return Err(why);
        }
        Err(trouble) => {
            lines.push(format!(
                "[SmartProxy] HEAD request to {} failed ({}), falling back to GET",
                host_of(&play.url),
                trouble.reason()
            ));
            // Some servers close the connection instead.
            matches!(trouble, Trouble::Lost(Lost::Failed(Failed::Closed)))
        }
    };

    // From its start a film is cut here, and nobody seeks in a playlist.
    let from_start = is_from_start(ctx.request.headers);
    let range = ctx.request.headers.get(header::RANGE);
    let is_seek = is_refused && !from_start;
    let mut is_its_part = is_seek;
    let mut found = {
        let mut headers = headers.clone();
        if let Some(range) = range.filter(|_| is_seek) {
            headers.insert(header::RANGE, range.clone());
            let as_they_are = HeaderValue::from_static("identity");
            headers.insert(header::ACCEPT_ENCODING, as_they_are);
        }
        ask(
            relays,
            ctx,
            &play.url,
            Method::GET,
            &headers,
            PLAYLIST_LIMIT,
        )
        .await
    };
    // A part of something small, or of nothing: that is cut out of the whole here.
    if is_seek
        && let Ok((got, _)) = &found
        && matches!(got.status.as_u16(), 206 | 416)
        && !is_film(got)
    {
        // Its connection closes first. What comes now begins at the beginning.
        drop(found);
        is_its_part = false;
        found = ask(
            relays,
            ctx,
            &play.url,
            Method::GET,
            &headers,
            PLAYLIST_LIMIT,
        )
        .await;
    }
    let (got, from) = match found {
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
    let is_asked = from_start || is_seek;
    let status = got.status;
    let is_large = is_film(&got);
    if is_large && status == StatusCode::PARTIAL_CONTENT {
        return film(relays, play, got, lines, is_asked).await;
    }
    let has_length = got.headers.contains_key(header::CONTENT_LENGTH);
    let is_open = status == StatusCode::OK && !has_length && may_be_film(&got.headers);
    // With a length the range is cut out here; without one it is the provider's to give.
    let is_whole = from_start && is_to_the_end(ctx.request.headers);
    let is_asked = is_asked && (!is_open || is_its_part || is_whole);
    let read = if is_large || is_open {
        // Without a length or a type that says so, what is no playlist is a film only when it is large.
        let is_told = is_large || says_film(&got.headers);
        let most = if is_told { FIRST_BYTES } else { MAX_PLAYLIST };
        match take(got, most).await {
            Taken::Whole(bytes) => Read::Whole(bytes),
            Taken::Large(got) if !is_playlist(got.body.back()) => {
                return film(relays, play, *got, lines, is_asked).await;
            }
            Taken::Large(got) => read(*got, MAX_PLAYLIST).await,
            Taken::Cut => Read::Cut,
        }
    } else {
        read(got, MAX_PLAYLIST).await
    };
    let bytes = match read {
        Read::Whole(bytes) => bytes,
        Read::Cut => {
            play.say(lines);
            let reason = format!("HTTP {}", status.as_u16());
            return Ok(play.failed(Some(status.as_u16()), "stream has been aborted", &reason));
        }
        // An error is answered by its status alone.
        Read::Node(_) | Read::Large if status.as_u16() >= 400 => Vec::new(),
        Read::Large => {
            play.say(lines);
            return Ok(play.failed(Some(status.as_u16()), TOO_LARGE, TOO_LARGE));
        }
        Read::Node(why) => {
            relays.leave(play, why);
            return Err(why);
        }
    };
    relays.reads_well(&play.url, play.used_as);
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
        if has_too_many_links(text, &from) {
            play.say(lines);
            return Ok(play.failed(Some(status.as_u16()), TOO_LARGE, TOO_LARGE));
        }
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

fn linker(play: &Play<'_>) -> impl FnMut(&str, Kind) -> String {
    let (tokens, entry) = (play.ctx.tokens, &play.entry);
    let meta = tokens.child(&play.token, entry);
    // A live channel's second playlist keeps its links.
    let live = entry.own.part == Some(Part::Playlist);
    links(tokens, entry, meta, play.ctx.ip, live)
}

/// playlistLinks.ts relayLink for the addresses in a playlist of this viewer's.
pub fn links(
    tokens: &StreamTokens,
    entry: &Entry,
    meta: Arc<Meta>,
    ip: &str,
    live: bool,
) -> impl FnMut(&str, Kind) -> String {
    let network = network_of(ip).filter(|_| live);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_playlist_is_not_too_long() {
        let from = Url::parse("http://cdn.invalid/films/7/index.m3u8?token=1").unwrap();
        let of = |count: usize, entry: &str| format!("#EXTM3U\n{}", entry.repeat(count));
        // A day in segments of one second, and in some of two with a key each.
        let day = of(86_400, "#EXTINF:1.000,\r\nsegment-12345.ts\r\n");
        assert!(!has_too_many_links(&day, &from));
        let keys = "#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:2,\ns.ts\n";
        assert!(!has_too_many_links(&of(43_200, keys), &from));
        // Lines without an address do not count.
        assert!(!has_too_many_links(&of(300_000, "#\n\n \n"), &from));

        assert!(has_too_many_links(&of(MAX_LINKS + 1, "a\n"), &from));
        assert!(has_too_many_links(&of(MAX_LINKS + 1, "a\r"), &from));
        let tag = "#EXT-X-MAP:URI=\"a\",URI=\"b\"\n";
        assert!(has_too_many_links(&of(MAX_LINKS / 2 + 1, tag), &from));
        // Each short line stands for its whole folder.
        let deep = format!("http://cdn.invalid/{}/index.m3u8", "d".repeat(8000));
        let deep = Url::parse(&deep).unwrap();
        assert!(!has_too_many_links(&of(5000, "a\n"), &deep));
        assert!(has_too_many_links(&of(10_000, "a\n"), &deep));
    }

    /// An address that is nothing but the playlist's own has its query too; the others do not.
    #[test]
    fn a_signed_playlist_is_not_too_long() {
        let signed = |length: usize| {
            let link = format!("http://cdn.invalid/7/index.m3u8?s={}", "q".repeat(length));
            Url::parse(&link).unwrap()
        };
        let of = |count: usize, entry: &str| format!("#EXTM3U\n{}", entry.repeat(count));
        let day = of(86_400, "#EXTINF:1,\nsegment-12345.ts\n");
        assert!(!has_too_many_links(&day, &signed(800)));
        assert!(!has_too_many_links(&day, &signed(60_000)));
        for own in ["\u{1}\n", " #a\n", "http:\n", "#EXT-X-MAP:URI=\" \"\n"] {
            assert!(!has_too_many_links(&of(100, own), &signed(60_000)), "{own}");
            assert!(has_too_many_links(&of(2000, own), &signed(60_000)), "{own}");
        }
    }

    #[test]
    fn the_names_of_a_days_segments_are_not_too_long() {
        let day = |entry| std::iter::repeat_n(["#EXTINF:1,", entry], 86_400).flatten();
        assert!(!has_too_long_names(day("a.ts"), 1200));
        assert!(has_too_long_names(day("a.ts"), 60_000));
        assert!(!has_too_long_names(day(""), 60_000));
    }
}
