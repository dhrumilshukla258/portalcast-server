//! Files downloaded from a Stalker portal (src/routes/stalkerV2/downloads.ts, and the playlist helpers
//! of shared.ts): Node says which title, the bytes go back to it by the control socket.
//!
//! - **What tells the portal who asks goes to the portal's own host only**: MAC, token, cookie. A link
//!   often leads to another host, by itself or by a redirect; that one gets the player's name and no more.
//!   Node gives it all of them.
//! - **One request for each file.** Node reads a file whole to see whether it is one, and then asks again.
//! - A playlist is no file to keep: its segments are sent one after the other as one.
//! - It ends with the profile: after a switch no further segment is asked for.

use crate::body::{Body, BoxError};
use crate::provider_json::{is_truthy, member, plain_text};
use crate::provider_stalker::{LinkAsk, Session};
use crate::provider_wire::{Param, Power, Trouble, query};
use crate::upstream::{Ask, Facts, Got, Limits, Reach, Reading, Upstream};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Frame;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use portalcast_base::kind::VIDEO_EXTS;
use serde_json::Value;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;
use url::Url;

/// How a file's name ends; its answer has this header, an error has it not.
pub const ENDING: HeaderName = HeaderName::from_static("x-portalcast-ending");
const NOTHING: &str = "nothing_to_play";
/// follow-redirects' own limit.
const REDIRECTS: usize = 21;
/// A playlist that leads to another one, and that to another.
pub const PLAYLISTS: usize = 5;
pub const PLAYLIST_BYTES: usize = 8 * 1024 * 1024;
/// All addresses of a playlist's segments together: each short line may get a long folder and query put to it. A
/// film of four hours in pieces of two seconds has about 2 MB.
const SEGMENTS_BYTES: usize = 32 * 1024 * 1024;
/// Until the portal answers, and between two pieces of a file.
const SILENT: Duration = Duration::from_secs(120);
/// How long a provider may take to show that it is there (portalHealth.ts).
const KNOCK: Duration = Duration::from_secs(6);
/// Headers of a request to the portal that say nothing about a file, or that this client writes itself.
const NOT_FOR_FILES: [&str; 4] = ["Accept-Encoding", "Connection", "Content-Type", "Host"];
/// What a device says to any host.
const FOR_ALL: [&str; 2] = ["Accept", "User-Agent"];
/// What an app gets of the headers a file came with. The last two let a browser go on with a download it paused:
/// without them it cannot tell whether the file is still the same.
pub const PASSED_ON: [HeaderName; 6] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::ACCEPT_RANGES,
    header::CONTENT_RANGE,
    header::ETAG,
    header::LAST_MODIFIED,
];

#[derive(Clone)]
pub struct Files {
    upstream: Arc<Upstream>,
    power: Power,
}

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

type Pipe = mpsc::Sender<Result<Bytes, BoxError>>;

/// Sends a body on; false: nobody takes it any more, or it broke off.
async fn pump(body: &mut Reading, pipe: &Pipe) -> bool {
    loop {
        let frame = tokio::select! {
            frame = body.frame() => frame,
            () = pipe.closed() => return false,
        };
        let Some(frame) = frame else { return true };
        let piece = match frame {
            Ok(frame) => frame.into_data().map_err(|_| ()),
            Err(error) => {
                let _ = pipe.send(Err(error)).await;
                return false;
            }
        };
        if let Ok(piece) = piece
            && pipe.send(Ok(piece)).await.is_err()
        {
            return false;
        }
    }
}

impl Files {
    pub fn new(power: Power) -> Files {
        let limits = Limits {
            first_byte: SILENT,
            silent: SILENT,
            connect: Duration::from_secs(30),
            title_case: true,
            ..Limits::IMAGES
        };
        Files {
            upstream: Upstream::new(Arc::default(), limits),
            power,
        }
    }

    /// Whether the provider's server answers at all, whatever it says. Nothing tells it who asks.
    pub async fn knock(&self, facts: &Facts, home_network: bool) -> bool {
        let Ok(url) = Url::parse(&format!("{}/", facts.base)) else {
            return false;
        };
        self.knock_at(&url, facts, home_network).await
    }

    /// The same at another address: a playlist's server.
    pub async fn knock_at(&self, url: &Url, facts: &Facts, home_network: bool) -> bool {
        if !self.power.is_on() {
            return false;
        }
        let ask = Ask {
            method: Method::GET,
            url,
            headers: HeaderMap::new(),
            body: None,
            reach: Reach::Relay { home_network },
            first_byte: None,
        };
        let answer = tokio::time::timeout(KNOCK, self.upstream.open(ask, facts)).await;
        matches!(answer, Ok(Ok(_)))
    }

    /// `{id, series, isSeries, cmd}` or `{path}`, and `range` (`bytes=N-` or `bytes=N-M`, with `ifRange` as the
    /// app sent it) when the provider is to start the file there: it may answer 206 or ignore it (200, the
    /// whole). None: there is no such file.
    pub async fn file(
        &self,
        session: &Arc<Session>,
        asked: &Value,
    ) -> Result<Option<Response<Body>>, String> {
        if !self.power.is_on() {
            return Err("switched off".into());
        }
        let said = |trouble: Trouble| format!("{trouble:?}");
        let resume = resume(asked["range"].as_str(), asked["ifRange"].as_str());
        let id = &asked["id"];
        if !is_truthy(&id.to_string()) {
            let path = asked["path"].as_str().unwrap_or_default();
            let Some(url) = session.address_of(path) else {
                return Ok(None);
            };
            let got = self.follow(session, &url, &resume).await?;
            return self.whole(got, &url, false).await;
        }
        // As a download first, then as it is played.
        for download in [1, 0] {
            let args = serde_json::json!({
                "id": id, "series": asked["series"].as_str().filter(|s| !s.is_empty()).unwrap_or("0"),
                "download": download, "cmd": asked["cmd"].as_str(),
            });
            let ask = LinkAsk::from_args(&args);
            let link = match asked["isSeries"] == true {
                true => session.series_link(ask).await,
                false => session.movie_link(ask).await,
            };
            let link = link.map_err(said)?.json;
            let js = member(&link, "js").unwrap_or("null");
            let cmd = member(js, "cmd").filter(|cmd| is_truthy(cmd));
            let cmd = cmd.or_else(|| member(&link, "cmd")).and_then(plain_text);
            let url = cmd.and_then(|cmd| session.address_of(&cmd));
            let Some(url) = url else { continue };
            let is_first = download == 1;
            let error = member(js, "error").and_then(plain_text);
            if is_first
                && (url.contains("error=nothing_to_play") || error.as_deref() == Some(NOTHING))
            {
                continue;
            }
            // A playlist has no byte positions.
            let got = match url.contains(".m3u8") {
                true => self.follow(session, &url, &HeaderMap::new()).await?,
                false => self.follow(session, &url, &resume).await?,
            };
            if is_first && !is_file(got.status) {
                continue;
            }
            let found = match url.contains(".m3u8") {
                true => self.segments(session, got, &url, is_first).await?,
                false => self.whole(got, &url, is_first).await?,
            };
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// The answer at the end of the redirects. The portal's own files are asked for with the device's MAC
    /// and token in the address too, but not where a redirect names one. `resume`: more headers (`resume`).
    async fn follow(
        &self,
        session: &Arc<Session>,
        url: &str,
        resume: &HeaderMap,
    ) -> Result<Got, String> {
        let access = session.for_files().await;
        let (all, device) = access.map_err(|trouble| format!("{trouble:?}"))?;
        let facts = session.facts();
        let mut url = Url::parse(url).map_err(|_| "not an address".to_string())?;
        // After a step from https to http anybody on the way can read along.
        let mut is_open = false;
        for hop in 0..=REDIRECTS {
            let host = url.host_str().unwrap_or_default();
            let is_own = facts.is_provider_host(host);
            if is_own && hop == 0 {
                let before = url.query().filter(|query| !query.is_empty());
                let before = before.map(|query| format!("{query}&")).unwrap_or_default();
                url.set_query(Some(&format!("{before}{}", query(&device))));
            }
            session.count_file(is_own);
            let mut headers = headers_for(&all, is_own && !is_open);
            headers.extend(resume.clone());
            let ask = Ask {
                method: Method::GET,
                url: &url,
                headers,
                body: None,
                reach: Reach::Relay {
                    home_network: session.may_reach_home(),
                },
                first_byte: None,
            };
            let got = self.upstream.open(ask, facts).await;
            let got = got.map_err(|failed| failed.to_string())?;
            let next = got.status.is_redirection();
            let next = next.then(|| got.headers.get(header::LOCATION)).flatten();
            let Some(next) = next else { return Ok(got) };
            let next = String::from_utf8_lossy(next.as_bytes());
            let next = url.join(&next).map_err(|_| "a redirect to nowhere")?;
            drop(got);
            is_open |= url.scheme() == "https" && next.scheme() == "http";
            url = next;
            let _ = url.set_username("");
            let _ = url.set_password(None);
        }
        Err("redirected without end".into())
    }

    /// A file as it is. `is_first`: another way is left, so a text that says there is nothing is none.
    async fn whole(
        &self,
        got: Got,
        url: &str,
        is_first: bool,
    ) -> Result<Option<Response<Body>>, String> {
        let mut body = got.body;
        let first = match body.frame().await {
            None => Bytes::new(),
            Some(frame) => {
                let frame = frame.map_err(|error| error.to_string())?;
                frame.into_data().unwrap_or_default()
            }
        };
        if is_first && String::from_utf8_lossy(&first).contains(NOTHING) {
            return Ok(None);
        }
        let (pipe, pieces) = mpsc::channel(4);
        tokio::spawn(async move {
            if pipe.send(Ok(first)).await.is_ok() {
                pump(&mut body, &pipe).await;
            }
        });
        let mut response = Response::new(Pieces(pieces).boxed_unsync());
        *response.status_mut() = got.status;
        for name in PASSED_ON {
            if let Some(value) = got.headers.get(&name) {
                response.headers_mut().insert(name, value.clone());
            }
        }
        response.headers_mut().insert(ENDING, ending_of(url));
        Ok(Some(response))
    }

    /// The segments of the playlist at `url`, one after the other.
    async fn segments(
        &self,
        session: &Arc<Session>,
        got: Got,
        url: &str,
        is_first: bool,
    ) -> Result<Option<Response<Body>>, String> {
        let (mut got, mut url) = (got, url.to_string());
        let mut left = PLAYLISTS;
        let list = loop {
            if !is_file(got.status) {
                return Err(format!("playlist: status {}", got.status.as_u16()));
            }
            let text = Limited::new(got.body, PLAYLIST_BYTES).collect().await;
            let text = text.map_err(|error| error.to_string())?.to_bytes();
            let text = String::from_utf8_lossy(&text);
            if is_first && text.contains(NOTHING) {
                return Ok(None);
            }
            match lines_of(&text, &url) {
                Lines::Segments(list) => break list,
                Lines::Another(next) if left > 0 => {
                    left -= 1;
                    got = self.follow(session, &next, &HeaderMap::new()).await?;
                    url = next;
                }
                Lines::Another(_) => return Err("playlists without end".into()),
                Lines::Nothing => return Err("the playlist has no segments".into()),
            }
        };
        let (pipe, pieces) = mpsc::channel(4);
        let (me, session) = (self.clone(), session.clone());
        tokio::spawn(async move {
            let from_its_start = HeaderMap::new();
            for segment in list {
                let step = tokio::select! {
                    step = me.follow(&session, &segment, &from_its_start) => step,
                    () = pipe.closed() => return,
                };
                let error = match step {
                    Ok(mut got) if is_file(got.status) => {
                        if pump(&mut got.body, &pipe).await {
                            continue;
                        }
                        return;
                    }
                    Ok(got) => format!("segment: status {}", got.status.as_u16()),
                    Err(error) => error,
                };
                // The file ends broken, not as if this were all of it.
                let _ = pipe.send(Err(error.into())).await;
                return;
            }
        });
        let mut response = Response::new(Pieces(pieces).boxed_unsync());
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
        headers.insert(ENDING, HeaderValue::from_static("ts"));
        Ok(Some(response))
    }
}

pub fn is_file(status: StatusCode) -> bool {
    matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT)
}

/// `bytes=N-` or `bytes=N-M`: the one kind of range that is passed on to a provider.
pub fn is_plain_range(range: &str) -> bool {
    let Some(span) = range.strip_prefix("bytes=") else {
        return false;
    };
    let Some((from, to)) = span.split_once('-') else {
        return false;
    };
    let is_number =
        |t: &str| !t.is_empty() && t.len() <= 15 && t.bytes().all(|b| b.is_ascii_digit());
    let ordered = || to.parse::<u64>().ok() >= from.parse::<u64>().ok();
    is_number(from) && (to.is_empty() || (is_number(to) && ordered()))
}

/// What a provider is asked for a file from the middle on: `Range`, when it is one that is passed on, and `If-Range`,
/// which says of which file the app has the beginning. Empty: the whole file.
pub fn resume(range: Option<&str>, if_range: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let range = range.filter(|range| is_plain_range(range));
    let Some(range) = range.and_then(|range| HeaderValue::from_str(range).ok()) else {
        return headers;
    };
    headers.insert(header::RANGE, range);
    let if_range = if_range.filter(|tag| !tag.is_empty());
    if let Some(tag) = if_range.and_then(|tag| HeaderValue::from_str(tag).ok()) {
        headers.insert(header::IF_RANGE, tag);
    }
    headers
}

/// Everything for the portal's own host; for another one what any player says.
fn headers_for(all: &[(&'static str, String)], is_own: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in all {
        let is_meant = match is_own {
            true => !NOT_FOR_FILES.contains(name),
            false => FOR_ALL.contains(name),
        };
        let name = HeaderName::from_bytes(name.as_bytes());
        if is_meant
            && let Ok(name) = name
            && let Ok(value) = HeaderValue::from_str(value)
        {
            headers.insert(name, value);
        }
    }
    headers
}

/// `url.split("?")[0].split(".").pop()`, when it is a video file's ending; else `mp4` (downloadName.ts).
pub fn ending_of(url: &str) -> HeaderValue {
    let path = url.split('?').next().unwrap_or_default();
    let ending = path.rsplit('.').next().unwrap_or_default();
    let is_one = VIDEO_EXTS
        .iter()
        .any(|v| v[1..].eq_ignore_ascii_case(ending));
    let ending = HeaderValue::from_str(ending).ok().filter(|_| is_one);
    ending.unwrap_or(HeaderValue::from_static("mp4"))
}

#[derive(Debug, PartialEq)]
pub enum Lines {
    Segments(Vec<String>),
    /// A choice of qualities: the first of them.
    Another(String),
    /// None, or more than `SEGMENTS_BYTES`.
    Nothing,
}

/// shared.ts resolveHlsSegmentUrls. What the playlist's own address has after its `?` goes on to those of the same host
/// that have nothing there: many file servers want it at each segment.
pub fn lines_of(text: &str, url: &str) -> Lines {
    let lines = text.split('\n').map(crate::settings::js_trim);
    let lines: Vec<&str> = lines
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let folder = path.rfind('/').map_or("", |at| &path[..=at]);
    let host_of = |address: &str| Some(Url::parse(address).ok()?.host_str()?.to_string());
    let host = host_of(url);
    let address = |line: &str| {
        let is_whole = line.starts_with("http");
        let whole = match is_whole {
            true => line.to_string(),
            false => format!("{folder}{line}"),
        };
        let has_own = query.is_empty() || whole.contains('?');
        match has_own || (is_whole && host_of(&whole) != host) {
            true => whole,
            false => format!("{whole}?{query}"),
        }
    };
    if let Some(another) = lines.iter().find(|line| line.contains(".m3u8")) {
        return Lines::Another(address(another));
    }
    if lines.is_empty() {
        return Lines::Nothing;
    }
    let (mut segments, mut bytes) = (Vec::new(), 0);
    for line in lines {
        let segment = address(line);
        bytes += segment.len() + size_of::<String>();
        if bytes > SEGMENTS_BYTES {
            return Lines::Nothing;
        }
        segments.push(segment);
    }
    Lines::Segments(segments)
}

/// shared.ts resolveStalkerUrl: the address in a portal's answer. `root`: `http://host:port`, `base`: the
/// same with the portal's own path.
pub fn address_in(cmd: &str, root: &str, base: &str) -> Option<String> {
    let cmd = crate::settings::js_trim(cmd);
    if cmd.is_empty() {
        return None;
    }
    let found = ["http://", "https://"].iter().filter_map(|s| cmd.find(s));
    if let Some(at) = found.min() {
        let rest = &cmd[at..];
        let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\''));
        return Some(rest[..end.unwrap_or(rest.len())].to_string());
    }
    let is_path = |part: &&str| part.starts_with('/') || part.contains('.');
    let path = match cmd.contains(' ') {
        true => cmd.split_whitespace().find(is_path).unwrap_or(cmd),
        false => cmd,
    };
    let slash = if path.starts_with('/') { "" } else { "/" };
    let path = format!("{slash}{path}");
    let context = base.strip_prefix(root).unwrap_or_default();
    let before = if !context.is_empty() && path.starts_with(context) {
        root
    } else {
        base
    };
    Some(format!("{before}{path}"))
}

/// The MAC and the token as they stand in an address.
pub type Device = [(&'static str, Param); 2];

#[cfg(test)]
#[path = "provider_downloads_tests.rs"]
mod tests;
