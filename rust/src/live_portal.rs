//! Live channels of a Stalker portal: GET and HEAD /live.m3u8 and /player/{token}.ts
//! (routes/streaming/live.ts `handleProxy`, whose answers rust/tests/cases/live-portal.json records).
//! live.rs is the same for the other providers. The portal's session stays in Node (`PortalCalls`):
//! it makes a play link for a channel's command, and what is behind the link is asked for here.
//!
//! What must stay true:
//! - **A play link is made once for one need.** Making one may end the one before, and portals count
//!   them. One call at a time per channel, on a task of its own: a viewer who leaves meanwhile finds
//!   the link when coming back. Who was refused with a link takes the newer one, if there is one by
//!   then, before asking for another.
//! - **What one request asks for, all who wait for it get**, a failure too (`Shared`), and a playlist
//!   answers everybody for `FRESH`.
//! - **When the viewer leaves, the connections close.** Only that request reads the playlists; the
//!   segment read ahead for the viewer ends with the answer it was read beside (`Ahead`).
//! - **Either half can go on where the other was.** A segment's token is the channel's command and
//!   the segment's number, as Node makes it; whoever does not know the channel makes a link and looks.
//! - A segment's name is read from where the channel's playlist is now, as in Node: after a new link
//!   the old names lead there too. Redirects do not count for that, only for the addresses in tags.
//!
//! Better than Node on purpose (`rust` in live-portal.json says where): a number that is not known
//! reads the playlist again before a link is made; the last quality is looked at, which is the one
//! that plays; a quality may lie in a folder of its own; a `#` line is no playlist; an error page is
//! never given out as the channel's playlist.
//!
//! Left to Node: `allowDirectStreams`, a time that is no plain number, no answer from Node to a call,
//! and for ten minutes a channel whose playlist cannot be read here (TLS, a coding, an account in the
//! address). That last one costs a second link.

use crate::api;
use crate::body::{Body, BoxError};
use crate::hapi_bytes::{self, End, Made, Payload};
use crate::live::{
    Checked, KEEP, LEFT_FOR, MANY, MAX_SEGMENT, PLAYLIST, SEGMENT_CACHE, checked, locked, said,
};
use crate::live_channel::{
    KEPT_SEGMENTS, Line, MAX_SEQUENCE, SEQUENCE, is_variant_line, segment_key,
};
use crate::live_segments::{Segment, Segments};
use crate::settings::js_trim;
use crate::stream_playlist::{AXIOS, Kind, MAX_PLAYLIST, Read, TEXT, links, read, rewrite_tag};
use crate::stream_relay::{Answered, Ctx, Relays, Use, host_of, logged};
use crate::stream_tokens::{Entry, ItemType, Own, StreamTokens, Token, network_of};
use crate::time::now_ms;
use crate::upstream::Facts;
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Frame, SizeHint};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use url::Url;

/// Node tries ten times to get a link.
const LINK_LIMIT: Duration = Duration::from_secs(120);
/// A link nobody has used yet is good this long.
const UNUSED: Duration = Duration::from_secs(30);
/// A playlist answers everybody this long: less than any player waits before it asks again.
const FRESH: Duration = Duration::from_secs(1);
/// live.ts: the first look at a channel, its playlists after that, and a segment.
const FIRST_LIMIT: Duration = Duration::from_secs(5);
const PLAYLIST_LIMIT: Duration = Duration::from_secs(15);
const SEGMENT_LIMIT: Duration = Duration::from_secs(25);
/// Where Node waits for ever. The app gives up before.
const SLOW_LIMIT: Duration = Duration::from_secs(30);
/// Who the first look says it is.
const FIRST_AGENT: &str = "VLC/3.0.18";
/// Not br, which only Node unpacks: finding that out would cost a link.
const CODINGS: &str = "gzip, deflate";
/// How much of a segment is given to the connection at once.
const SLICE: usize = 64 * 1024;

/// Calls to Node (src/infra/liveCalls.ts).
pub trait PortalCalls: Clone + Send + Sync + 'static {
    /// Posts `message` to `path` and gives Node's answer; an error after `limit`, or for any status
    /// but 200.
    fn ask_node(
        &self,
        path: &'static str,
        message: Value,
        limit: Duration,
    ) -> impl Future<Output = Result<Value, String>> + Send;
}

/// Node did not say.
#[derive(Clone, Copy)]
struct NoAnswer;

/// A new play link; `times`: for a past programme. None: the portal gives none.
async fn ask_link<N: PortalCalls>(
    node: &N,
    cmd: &str,
    times: Option<(u64, u64)>,
) -> Result<Option<String>, NoAnswer> {
    let mut message = json!({ "cmd": cmd });
    if let Some((start, end)) = times {
        message["start"] = start.into();
        message["end"] = end.into();
    }
    let answer = node.ask_node("/__front/channel-link", message, LINK_LIMIT);
    match answer.await.map_err(|_| NoAnswer)?.get("url") {
        Some(Value::String(url)) => Ok(Some(url.clone())),
        Some(Value::Null) => Ok(None),
        _ => Err(NoAnswer),
    }
}

/// Why there is no playlist.
#[derive(Clone)]
enum Wrong {
    /// Left to Node.
    Node(&'static str),
    /// Node's answer for this, and the reason for the log where Node logs one.
    Answer {
        status: u16,
        error: String,
        reason: Option<String>,
    },
}

impl Wrong {
    fn failed(reason: impl Into<String>) -> Wrong {
        Wrong::Answer {
            status: 500,
            error: "Failed to generate URL".into(),
            reason: Some(reason.into()),
        }
    }

    fn missing(error: &str) -> Wrong {
        Wrong::Answer {
            status: 404,
            error: error.into(),
            reason: None,
        }
    }

    fn address() -> Wrong {
        Wrong::failed("ERR_INVALID_URL Invalid URL")
    }

    /// The CDN's own status, but for those that have no body: no app could read the error.
    fn refused(status: StatusCode, error: String, reason: Option<String>) -> Wrong {
        let status = status.as_u16();
        if matches!(status, 204 | 205 | 304) {
            return Wrong::failed(format!("HTTP {status}"));
        }
        Wrong::Answer {
            status,
            error,
            reason,
        }
    }
}

/// Work that one does for all who ask for it at the same time. When that one leaves, the next who
/// waits starts it again; whoever waited for its end gets the same outcome.
struct Shared<T> {
    turn: tokio::sync::Mutex<()>,
    /// How often it was done, and the last outcome.
    last: Mutex<(u64, Option<T>)>,
}

impl<T> Default for Shared<T> {
    fn default() -> Self {
        Shared {
            turn: tokio::sync::Mutex::default(),
            last: Mutex::new((0, None)),
        }
    }
}

impl<T: Clone> Shared<T> {
    async fn get(&self, make: impl Future<Output = T>) -> T {
        let before = locked(&self.last).0;
        let _turn = self.turn.lock().await;
        {
            let last = locked(&self.last);
            if last.0 != before
                && let Some(outcome) = &last.1
            {
                return outcome.clone();
            }
        }
        let made = make.await;
        *locked(&self.last) = (before + 1, Some(made.clone()));
        made
    }
}

/// A play link. Later ones have higher numbers.
#[derive(Clone)]
struct Link {
    url: Arc<str>,
    number: u64,
}

impl Link {
    fn address(&self) -> Result<Url, Wrong> {
        usable(Url::parse(&self.url).ok())
    }
}

/// An address that can be asked for.
fn usable(url: Option<Url>) -> Result<Url, Wrong> {
    let mut url = url.ok_or_else(Wrong::address)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Wrong::failed("no http address"));
    }
    url.set_fragment(None);
    Ok(url)
}

/// `name` in the folder of `at`, cut as Node does: up to its last slash.
fn beside(at: &Url, name: &str) -> Result<Url, Wrong> {
    let text = at.as_str();
    let end = text.rfind('/').map_or(text.len(), |at| at + 1);
    let folder = Url::parse(&text[..end]).ok();
    usable(folder.and_then(|folder| folder.join(js_trim(name)).ok()))
}

/// What an answer's text is to axios, which reads it as JSON when it can.
enum Data {
    Text(String),
    /// Nothing in JavaScript's eyes: null, false, 0.
    Nothing,
    /// JSON that is no text: Node fails on it.
    Odd,
}

impl Data {
    fn of(text: String) -> Data {
        let start = text.trim_start_matches([' ', '\t', '\n', '\r']);
        let may_be = start.starts_with(|c: char| c.is_ascii_digit() || "{[\"-tfn".contains(c));
        if !may_be {
            return Data::Text(text);
        }
        match serde_json::from_str::<Value>(&text) {
            Err(_) => Data::Text(text),
            Ok(Value::String(text)) => Data::Text(text),
            Ok(Value::Null | Value::Bool(false)) => Data::Nothing,
            Ok(Value::Number(n)) if n.as_f64() == Some(0.0) => Data::Nothing,
            Ok(_) => Data::Odd,
        }
    }
}

struct Got {
    status: StatusCode,
    data: Data,
    /// After redirects.
    from: Url,
}

impl Got {
    /// Node's `status is 2xx && data`.
    fn has_data(&self) -> bool {
        let is_empty = match &self.data {
            Data::Text(text) => text.is_empty(),
            Data::Nothing => true,
            Data::Odd => false,
        };
        self.status.is_success() && !is_empty
    }

    fn text(self) -> Result<Text, Wrong> {
        match self.data {
            Data::Text(text) => Ok(Text {
                text,
                from: self.from,
            }),
            _ => Err(Wrong::failed("no playlist, but JSON")),
        }
    }

    fn failed(&self) -> Wrong {
        Wrong::failed(format!("HTTP {}", self.status.as_u16()))
    }
}

/// A playlist, and where it was read.
struct Text {
    text: String,
    from: Url,
}

impl Text {
    /// Its lines, each segment with its number.
    fn lines(&self) -> Result<Vec<Line<'_>>, Wrong> {
        let large = || Wrong::failed("a media sequence too large");
        let mut next: u64 = match SEQUENCE.captures(&self.text).and_then(|c| c.get(1)) {
            None => 0,
            Some(digits) => digits.as_str().parse().map_err(|_| large())?,
        };
        let mut lines = Vec::new();
        for line in self.text.split('\n') {
            if js_trim(line).is_empty() || line.starts_with('#') || is_variant_line(line) {
                lines.push((line, None));
                continue;
            }
            if next > MAX_SEQUENCE {
                return Err(large());
            }
            lines.push((line, Some(next)));
            next += 1;
        }
        Ok(lines)
    }

    /// The playlist that plays: all qualities have the same link here, and the last one counts.
    fn variant(&self) -> Option<&str> {
        let mut lines = self.text.split('\n').map(js_trim);
        lines.rfind(|line| !line.starts_with('#') && is_variant_line(line))
    }
}

/// A playlist, and when it came.
type Seen = Option<(Arc<Text>, Instant)>;

/// What is known of a channel (live.ts CacheRecord).
struct Record {
    link: Link,
    /// The link was not read yet, so `variant` is still the name behind the one before.
    is_new: bool,
    /// The name of the playlist that plays, beside the link's address.
    variant: String,
    /// The segments' names, beside that playlist.
    segments: HashMap<u64, String>,
    used: Instant,
    /// The link's own playlist, and the one that plays, as they came last.
    master: Seen,
    media: Seen,
}

impl Record {
    fn address(&self) -> Result<Url, Wrong> {
        beside(&self.link.address()?, &self.variant)
    }

    fn moves_to(&mut self, link: Link) {
        self.link = link;
        self.is_new = true;
        self.master = None;
        self.media = None;
    }

    fn plays(&mut self, variant: &str) {
        if self.variant != variant {
            self.variant = variant.to_string();
            self.media = None;
        }
    }

    /// Keeps the segments listed now, and drops those far away from them (segmentCache.ts
    /// pruneSegments): far higher ones are from before the provider started again.
    fn keep(&mut self, lines: &[Line<'_>]) {
        let listed: Vec<(u64, &str)> = lines
            .iter()
            .filter_map(|(line, seq)| Some(((*seq)?, *line)))
            .collect();
        let (Some((first, _)), Some((newest, _))) = (listed.first(), listed.last()) else {
            return;
        };
        let low = *first.min(&newest.saturating_sub(KEPT_SEGMENTS));
        let high = newest + KEPT_SEGMENTS;
        self.segments.retain(|seq, _| (low..=high).contains(seq));
        let new = listed.iter().map(|(seq, line)| (*seq, (*line).to_string()));
        self.segments.extend(new);
    }
}

#[derive(Default)]
struct Held {
    /// Links made so far.
    links: u64,
    /// The last one, until something was read with it.
    unused: Option<(Link, Instant)>,
    record: Option<Record>,
    /// Since when the channel is Node's, and whether that is sure: one answer that is not HTTP may be an
    /// accident.
    left: Option<(Instant, bool)>,
}

/// None: still being made. Else whether there is one, for all who wait.
type LinkMade = Option<Result<bool, NoAnswer>>;

/// One channel.
#[derive(Default)]
struct Slot {
    held: Mutex<Held>,
    /// The link being made. Locked before `held`, never after.
    making: Mutex<Option<watch::Receiver<LinkMade>>>,
    look: Shared<Result<(), Wrong>>,
    master: Shared<Result<Arc<Text>, Wrong>>,
    media: Shared<Result<Arc<Text>, Wrong>>,
}

impl Slot {
    /// What `look` finds in the channel. None: it is not known, or was not asked for in a long time.
    fn with<T>(&self, look: impl FnOnce(&mut Record) -> T) -> Option<T> {
        let mut held = locked(&self.held);
        let record = held.record.as_mut();
        record.filter(|r| r.used.elapsed() < KEEP).map(look)
    }

    fn known<T>(&self, look: impl FnOnce(&mut Record) -> T) -> Result<T, Wrong> {
        self.with(look)
            .ok_or_else(|| Wrong::failed("the channel is gone"))
    }

    fn is_known(&self) -> bool {
        self.with(|_| ()).is_some()
    }

    /// The name of a segment.
    fn name_of(&self, seq: u64) -> Option<String> {
        self.with(|r| r.segments.get(&seq).cloned()).flatten()
    }

    /// Where a segment of that name is now.
    fn place_of(&self, name: &str) -> Option<Url> {
        self.with(|r| beside(&r.address().ok()?, name).ok())
            .flatten()
    }

    fn is_left(&self) -> bool {
        let left = locked(&self.held).left;
        left.is_some_and(|(since, is_sure)| is_sure && since.elapsed() < LEFT_FOR)
    }

    /// Whether the channel is Node's from now on, for this reason.
    fn leave(&self, why: &str) -> bool {
        if why == "busy" {
            return false;
        }
        let mut held = locked(&self.held);
        let is_second = held
            .left
            .is_some_and(|(since, _)| since.elapsed() < LEFT_FOR);
        let is_sure = why != "http" || is_second;
        held.left = Some((Instant::now(), is_sure));
        is_sure
    }

    fn reads_well(&self) {
        let mut held = locked(&self.held);
        if held.left.is_some_and(|(_, is_sure)| !is_sure) {
            held.left = None;
        }
    }

    fn keep_link(&self, url: String) {
        let mut held = locked(&self.held);
        held.links += 1;
        let link = Link {
            url: url.into(),
            number: held.links,
        };
        held.unused = Some((link, Instant::now()));
    }

    /// A link that is there already. `refused`: the number of the one that no longer works. None: for
    /// the first look at the channel; only one looks at a time, and the link stays `unused` until
    /// that is over, for whoever goes on when that one leaves.
    fn ready(&self, refused: Option<u64>) -> Option<Link> {
        let mut guard = locked(&self.held);
        let held = &mut *guard;
        let unused = held.unused.take().filter(|(_, at)| at.elapsed() < UNUSED);
        let Some(refused) = refused else {
            held.unused = unused;
            return held.unused.as_ref().map(|(link, _)| link.clone());
        };
        let record = held.record.as_mut()?;
        if let Some((link, _)) = unused.filter(|(link, _)| link.number > refused) {
            record.moves_to(link);
        }
        (record.link.number > refused).then(|| record.link.clone())
    }

    /// A link that works: one that is there, else a new one. None: the portal gives none.
    async fn link<N: PortalCalls>(
        self: &Arc<Self>,
        node: &N,
        cmd: &str,
        refused: Option<u64>,
    ) -> Result<Option<Link>, Wrong> {
        let mut answer = {
            let mut making = locked(&self.making);
            if let Some(link) = self.ready(refused) {
                return Ok(Some(link));
            }
            // One whose task is gone will never say.
            let under_way = making.clone().filter(|made| made.has_changed().is_ok());
            under_way.unwrap_or_else(|| {
                let (say, answer) = watch::channel(None);
                *making = Some(answer.clone());
                let (slot, node, cmd) = (self.clone(), node.clone(), cmd.to_string());
                // On its own: the link is made whether or not the viewer stays.
                tokio::spawn(async move {
                    let got = ask_link(&node, &cmd, None).await;
                    let mut making = locked(&slot.making);
                    let made = got.map(|url| url.map(|url| slot.keep_link(url)).is_some());
                    *making = None;
                    let _ = say.send(Some(made));
                });
                answer
            })
        };
        let made: LinkMade = match answer.wait_for(Option::is_some).await {
            Ok(made) => *made,
            Err(_) => None,
        };
        match made {
            Some(Ok(true)) => match self.ready(refused) {
                Some(link) => Ok(Some(link)),
                None => Err(Wrong::failed("the link is gone")),
            },
            Some(Ok(false)) => Ok(None),
            Some(Err(NoAnswer)) | None => Err(Wrong::Node("channel_link")),
        }
    }
}

/// Tells Node which channel is watched: the last one only, however quickly they change.
#[derive(Default)]
struct Watched(Mutex<Telling>);

#[derive(Default)]
struct Telling {
    next: Option<String>,
    is_under_way: bool,
}

impl Watched {
    fn is_now<N: PortalCalls>(self: &Arc<Self>, node: &N, id: String) {
        {
            let mut telling = locked(&self.0);
            telling.next = Some(id);
            if std::mem::replace(&mut telling.is_under_way, true) {
                return;
            }
        }
        let (me, node) = (self.clone(), node.clone());
        tokio::spawn(async move {
            while let Some(id) = me.next() {
                let limit = Duration::from_secs(5);
                let told = node.ask_node("/__front/active-channel", json!({ "id": id }), limit);
                let _ = told.await;
            }
        });
    }

    fn next(&self) -> Option<String> {
        let mut telling = locked(&self.0);
        let next = telling.next.take();
        telling.is_under_way = next.is_some();
        next
    }
}

/// The segment read ahead for one viewer. It ends when that viewer leaves (this is dropped), unless
/// `stays` was said.
struct Ahead(Option<AbortHandle>);

impl Ahead {
    fn stays(mut self) {
        self.0 = None;
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

/// The answer, with what is read ahead beside it.
fn with_ahead(response: Response<Body>, is_head: bool, ahead: Option<Ahead>) -> Response<Body> {
    let Some(ahead) = ahead else {
        return response;
    };
    hapi_bytes::told(response, is_head, move |end| {
        if end != End::Left {
            ahead.stays();
        }
    })
}

/// A segment as it goes out, a slice at a time, so that a viewer who leaves in the middle is noticed.
struct Slices(Bytes);

impl hyper::body::Body for Slices {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let rest = &mut self.get_mut().0;
        if rest.is_empty() {
            return Poll::Ready(None);
        }
        let slice = rest.split_to(rest.len().min(SLICE));
        Poll::Ready(Some(Ok(Frame::data(slice))))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0.len() as u64)
    }
}

/// fetchSegmentBuffer: the segment whole. None: it is asked for again and passed on.
async fn fetch_segment(
    relays: &Relays,
    ctx: &Ctx<'_>,
    address: &Url,
    segments: &Segments,
) -> Option<Segment> {
    let mut room = segments.room().await?;
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_static(TEXT));
    headers.insert(header::USER_AGENT, HeaderValue::from_static(AXIOS));
    // Node offers codings here. Video does not get smaller by them.
    let as_they_are = HeaderValue::from_static("identity");
    headers.insert(header::ACCEPT_ENCODING, as_they_are);
    let asked = relays.follow(ctx, Method::GET, address, &headers, SEGMENT_LIMIT);
    let asked = tokio::time::timeout(SEGMENT_LIMIT, asked).await;
    let (got, _) = asked.ok()?.ok()?;
    if !got.status.is_success() {
        return None;
    }
    let length = got.headers.get(header::CONTENT_LENGTH);
    let length = length.and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    if length.is_some_and(|n| n > MAX_SEGMENT) {
        return None;
    }
    let most = room.fit(length).await?;
    let kind = got.headers.get(header::CONTENT_TYPE).cloned();
    let kind = kind.filter(|k| !k.is_empty());
    let Read::Whole(bytes) = read(got, most).await else {
        return None;
    };
    Some(Segment {
        bytes: bytes.into(),
        content_type: kind.unwrap_or_else(|| HeaderValue::from_static("video/mp2t")),
    })
}

/// A segment to be read ahead, with all that needs: the request it is read beside may end first.
struct ReadAhead {
    relays: Arc<Relays>,
    segments: Arc<Segments>,
    facts: Facts,
    home_network: bool,
    key: String,
    address: Url,
}

impl ReadAhead {
    async fn run(self) {
        // Asking takes a request's context. Of this one only `facts` and `home_network` are read.
        let (method, headers) = (Method::GET, HeaderMap::new());
        let (tokens, access_log) = (StreamTokens::default(), Arc::default());
        let events = crate::stream_events::StreamEvents::default();
        let ctx = Ctx {
            request: api::Asked {
                method: &method,
                headers: &headers,
                secure: false,
            },
            path: "",
            query: None,
            peer: "",
            ip: "",
            agent: None,
            stamp: None,
            facts: &self.facts,
            direct_links: false,
            home_network: self.home_network,
            retries: 0,
            timeout: SEGMENT_LIMIT,
            tokens: &tokens,
            events: &events,
            access_log: &access_log,
        };
        let fetch = || fetch_segment(&self.relays, &ctx, &self.address, &self.segments);
        let read = self.segments.get(&self.key, self.address.path(), fetch);
        read.await;
    }
}

/// What a query asks for.
#[derive(Debug, Default, PartialEq)]
struct Asked {
    plays: bool,
    id: Option<String>,
    times: Option<(u64, u64)>,
}

impl Asked {
    /// Err: Node reads it in its own way.
    fn read(query: Option<&str>) -> Result<Asked, &'static str> {
        let (mut play, mut id, mut start, mut end) = (None, None, None, None);
        for (name, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
            let slot = match &*name {
                "play" => &mut play,
                "id" => &mut id,
                "start_time" => &mut start,
                "end_time" => &mut end,
                _ => continue,
            };
            if slot.replace(value.into_owned()).is_some() {
                return Err("shape");
            }
        }
        let given = |value: Option<String>| value.filter(|v| !v.is_empty());
        let time = |text: String| {
            let is_plain = text.len() <= 15 && text.bytes().all(|b| b.is_ascii_digit());
            let time = is_plain.then(|| text.parse::<u64>().ok()).flatten();
            time.filter(|t| *t > 0).ok_or("times")
        };
        let times = match (given(start), given(end)) {
            (Some(start), Some(end)) => Some((time(start)?, time(end)?)),
            _ => None,
        };
        Ok(Asked {
            plays: play.as_deref() == Some("1"),
            id: given(id),
            times,
        })
    }
}

/// What a segment's token stands for.
#[derive(Debug, PartialEq)]
enum Named<'a> {
    /// The channel, and the segment's number.
    Segment(&'a str, u64),
    /// Not a segment: Node's answer.
    Not(&'static str),
    /// JavaScript may read a number in it.
    Unsure,
}

fn read_name(resource: &str) -> Named<'_> {
    let mut parts = resource.split("<_>");
    let (Some(cmd), Some(seq), None) = (parts.next(), parts.next(), parts.next()) else {
        return Named::Not("Invalid resource ID format");
    };
    let is_plain = !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit());
    let number = is_plain.then(|| seq.parse::<u64>().ok()).flatten();
    match number.filter(|n| *n <= MAX_SEQUENCE) {
        Some(number) => Named::Segment(cmd, number),
        None if js_trim(seq).is_empty() || seq.contains(|c: char| c.is_ascii_digit()) => {
            Named::Unsure
        }
        None => Named::Not("Invalid sequence ID"),
    }
}

/// logSafe.ts hostLabel: the host of the first http address in a link or command.
fn host_label(address: &str) -> String {
    let lower = address.to_ascii_lowercase();
    let starts = [lower.find("http://"), lower.find("https://")];
    let url = starts.into_iter().flatten().min().and_then(|at| {
        let rest = &address[at..];
        let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\''));
        Url::parse(&rest[..end.unwrap_or(rest.len())]).ok()
    });
    url.map_or_else(|| "a portal link".to_string(), |url| host_of(&url))
}

/// Every channel of the portal somebody watched lately.
pub(crate) struct Portal {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    watched: Arc<Watched>,
    fresh: Duration,
}

impl Default for Portal {
    fn default() -> Self {
        Portal {
            slots: Mutex::default(),
            watched: Arc::default(),
            fresh: FRESH,
        }
    }
}

/// One request, from its token on.
struct Play<'a, N> {
    relays: &'a Arc<Relays>,
    ctx: &'a Ctx<'a>,
    segments: &'a Arc<Segments>,
    node: &'a N,
    token: Token,
    entry: Arc<Entry>,
    /// The channel's command.
    cmd: &'a str,
    slot: Arc<Slot>,
    fresh: Duration,
}

impl Portal {
    /// The answer to a request `live::is_asked` knows, or why it is left to Node. `segments`: those
    /// shared with the other providers' channels.
    pub(crate) async fn answer<N: PortalCalls>(
        &self,
        relays: &Arc<Relays>,
        ctx: &Ctx<'_>,
        direct_streams: bool,
        segments: &Arc<Segments>,
        node: &N,
    ) -> Result<Answered, &'static str> {
        let started = Instant::now();
        let (token, entry) = match checked(relays, ctx, direct_streams, started).await? {
            Checked::Entry(token, entry) => (token, entry),
            Checked::Refused(answered) => return Ok(*answered),
        };
        let resource = entry.resource.clone();
        let (cmd, segment) = if ctx.path == "/live.m3u8" {
            (&*resource, None)
        } else {
            match read_name(&resource) {
                Named::Segment(cmd, seq) => (cmd, Some(seq)),
                Named::Unsure => return Err("segment"),
                Named::Not(text) => {
                    let response = said(ctx, StatusCode::BAD_REQUEST, text).await?;
                    return Ok(Answered {
                        response: logged(ctx, started, response),
                        event: None,
                    });
                }
            }
        };
        let asked = Asked::read(ctx.query)?;
        let play = Play {
            relays,
            ctx,
            segments,
            node,
            token,
            entry,
            cmd,
            slot: self.slot(cmd),
            fresh: self.fresh,
        };
        // A segment known here is still given: Node would make a link for it.
        let is_here = segment.is_some_and(|seq| play.slot.name_of(seq).is_some());
        if play.slot.is_left() && !is_here {
            return Err("odd_channel");
        }
        ctx.events.touch("live", ctx.peer, cmd, &play.entry);
        let response = if let Some(seq) = segment {
            play.segment(seq).await?
        } else {
            if let Some(id) = asked.id.filter(|id| id.len() <= 64) {
                self.watched.is_now(node, id);
            }
            match asked.times {
                Some(times) => play.catch_up(times).await?,
                None => play.playlist(asked.plays).await?,
            }
        };
        Ok(Answered {
            response: logged(ctx, started, response),
            event: None,
        })
    }

    fn slot(&self, cmd: &str) -> Arc<Slot> {
        let mut slots = locked(&self.slots);
        if let Some(slot) = slots.get(cmd) {
            return slot.clone();
        }
        if slots.len() >= MANY {
            slots.retain(|_, s| Arc::strong_count(s) > 1 || s.is_known() || s.is_left());
        }
        let slot: Arc<Slot> = Arc::default();
        slots.insert(cmd.to_string(), slot.clone());
        slot
    }
}

impl<N: PortalCalls> Play<'_, N> {
    fn say(&self, line: String) {
        self.ctx.access_log.line(line);
    }

    async fn link(&self, refused: Option<u64>) -> Result<Option<Link>, Wrong> {
        self.slot.link(self.node, self.cmd, refused).await
    }

    /// A playlist, whatever its status. No answer is an error, and is not asked for again.
    async fn get(&self, url: &Url, agent: &'static str, limit: Duration) -> Result<Got, Wrong> {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static(TEXT));
        headers.insert(header::USER_AGENT, HeaderValue::from_static(agent));
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(CODINGS));
        let (relays, ctx) = (self.relays, self.ctx);
        let asked = relays.follow(ctx, Method::GET, url, &headers, limit);
        let (got, from) = match tokio::time::timeout(limit, asked).await {
            Ok(Ok(found)) => found,
            Ok(Err(lost)) => {
                return Err(match lost.for_node() {
                    Some(why) => self.odd(why),
                    None => Wrong::failed(lost.to_string()),
                });
            }
            Err(_) => return Err(Wrong::failed("timed out")),
        };
        let status = got.status;
        let bytes = match read(got, MAX_PLAYLIST).await {
            Read::Whole(bytes) => bytes,
            Read::Cut => return Err(Wrong::failed("the playlist was cut off")),
            // An error is known by its status alone.
            Read::Large | Read::Node(_) if !status.is_success() => Vec::new(),
            Read::Large => return Err(Wrong::failed("larger than any playlist")),
            Read::Node(why) => return Err(self.odd(why)),
        };
        self.slot.reads_well();
        let text = String::from_utf8_lossy(&bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
        Ok(Got {
            status,
            data: Data::of(text),
            from,
        })
    }

    /// The link's own playlist, for a channel that is known.
    async fn get_master(&self, link: &Link, limit: Duration) -> Result<Got, Wrong> {
        let got = match link.address() {
            Ok(address) => self.get(&address, AXIOS, limit).await,
            Err(wrong) => Err(wrong),
        };
        // Whatever it answered: the next time a new link is made for a playlist that is refused.
        self.slot.with(|r| r.is_new = false);
        got
    }

    /// What Node reads better. Not at once where it may be an accident: Node would make a link.
    fn odd(&self, why: &'static str) -> Wrong {
        if self.slot.leave(why) {
            Wrong::Node(why)
        } else {
            Wrong::failed(why)
        }
    }

    /// populateCache, when the channel is not known.
    async fn look(&self) -> Result<(), Wrong> {
        if self.slot.is_known() {
            return Ok(());
        }
        let looked = self.slot.look.get(async {
            if self.slot.is_known() {
                return Ok(());
            }
            let looked = self.first_look().await;
            // The link worked or it did not: either way it is no longer an unused one.
            locked(&self.slot.held).unused = None;
            looked
        });
        looked.await
    }

    async fn first_look(&self) -> Result<(), Wrong> {
        const NONE: &str = "Stream Not Found";
        let refused = |got: &Got| {
            let reason = format!("HTTP {}", got.status.as_u16());
            Wrong::refused(got.status, "Upstream Error".into(), Some(reason))
        };
        let link = self.link(None).await?.ok_or_else(|| Wrong::Answer {
            status: 404,
            error: NONE.into(),
            reason: Some(NONE.into()),
        })?;
        let address = link.address()?;
        let master = self.get(&address, FIRST_AGENT, FIRST_LIMIT).await?;
        if !master.status.is_success() {
            return Err(refused(&master));
        }
        let master = master.text()?;
        let variant = master.variant().map(String::from);
        let variant = variant.ok_or_else(|| Wrong::failed("No Sub-playlist found in Master"))?;
        let media = beside(&address, &variant)?;
        let media = self.get(&media, FIRST_AGENT, SLOW_LIMIT).await?;
        if !media.status.is_success() {
            return Err(refused(&media));
        }
        let media = media.text()?;
        let now = Instant::now();
        let mut record = Record {
            link,
            is_new: false,
            variant,
            segments: HashMap::new(),
            used: now,
            master: None,
            media: None,
        };
        record.keep(&media.lines()?);
        record.master = Some((Arc::new(master), now));
        record.media = Some((Arc::new(media), now));
        locked(&self.slot.held).record = Some(record);
        Ok(())
    }

    fn if_fresh(&self, seen: &Seen) -> Option<Arc<Text>> {
        let seen = seen.as_ref().filter(|(_, at)| at.elapsed() < self.fresh);
        seen.map(|(text, _)| text.clone())
    }

    /// The link's own playlist.
    async fn read_master(&self) -> Result<Arc<Text>, Wrong> {
        let slot = &self.slot;
        self.look().await?;
        if let Some(text) = slot.known(|r| self.if_fresh(&r.master))? {
            return Ok(text);
        }
        let link = slot.known(|r| r.link.clone())?;
        let mut got = self.get_master(&link, PLAYLIST_LIMIT).await?;
        if matches!(got.status.as_u16(), 301 | 302 | 403) {
            let new = self.link(Some(link.number)).await?;
            let host = host_label(new.as_ref().map_or("", |link| &link.url));
            self.say(format!("Refreshed the master playlist link ({host})"));
            if let Some(new) = new {
                got = self.get_master(&new, SLOW_LIMIT).await?;
            }
        }
        if !got.has_data() {
            return Err(got.failed());
        }
        let text = Arc::new(got.text()?);
        let lines = text.lines()?;
        slot.known(|r| {
            if let Some(variant) = text.variant() {
                r.plays(variant);
            }
            r.keep(&lines);
            r.master = Some((text.clone(), Instant::now()));
            r.used = Instant::now();
        })?;
        Ok(text.clone())
    }

    /// The playlist that plays.
    async fn read_media(&self) -> Result<Arc<Text>, Wrong> {
        let slot = &self.slot;
        self.look().await?;
        if let Some(text) = slot.known(|r| self.if_fresh(&r.media))? {
            return Ok(text);
        }
        let mut got = None;
        // Behind a link that was not read yet it has another name.
        if !slot.known(|r| r.is_new)? {
            let (address, number) = slot.known(|r| (r.address(), r.link.number))?;
            let first = self.get(&address?, AXIOS, PLAYLIST_LIMIT).await?;
            if first.has_data() {
                got = Some(first);
            } else if self.link(Some(number)).await?.is_none() {
                return Err(Wrong::missing("Stream Not Found"));
            }
        }
        let got = match got {
            Some(got) => got,
            None => self.media_by_new_link().await?,
        };
        let text = Arc::new(got.text()?);
        let lines = text.lines()?;
        slot.known(|r| {
            r.keep(&lines);
            r.media = Some((text.clone(), Instant::now()));
            r.used = Instant::now();
        })?;
        Ok(text.clone())
    }

    /// The playlist that plays, by what the channel's present link lists.
    async fn media_by_new_link(&self) -> Result<Got, Wrong> {
        let slot = &self.slot;
        let link = slot.known(|r| r.link.clone())?;
        let master = self.get_master(&link, SLOW_LIMIT).await?;
        if !master.has_data() {
            let error = format!("Upstream Error {}", master.status.as_u16());
            return Err(Wrong::refused(master.status, error, None));
        }
        let master = master.text()?;
        let variant = master.variant();
        let variant = variant.ok_or_else(|| Wrong::missing("No valid subpath found"))?;
        slot.known(|r| r.plays(variant))?;
        let address = slot.known(|r| r.address())??;
        let got = self.get(&address, AXIOS, PLAYLIST_LIMIT).await?;
        if got.has_data() {
            Ok(got)
        } else {
            Err(got.failed())
        }
    }

    /// `read_media` for all who ask now.
    async fn media(&self) -> Result<Arc<Text>, Wrong> {
        self.slot.media.get(self.read_media()).await
    }

    async fn playlist(&self, plays: bool) -> Result<Response<Body>, &'static str> {
        let read = if plays {
            self.media().await
        } else {
            self.slot.master.get(self.read_master()).await
        };
        match read.and_then(|text| self.with_links(&text, plays)) {
            Ok(text) => {
                let mut headers = HeaderMap::new();
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(PLAYLIST));
                let made = Made {
                    status: StatusCode::OK,
                    fixed: false,
                    headers,
                    payload: Payload::Bytes(text.into()),
                };
                let response = hapi_bytes::send(&self.ctx.request, self.ctx.stamp, made).await?;
                self.count(StatusCode::OK, "");
                Ok(response)
            }
            Err(Wrong::Node(why)) => Err(why),
            Err(Wrong::Answer {
                status,
                error,
                reason,
            }) => {
                if let Some(reason) = reason {
                    let host = host_label(self.cmd);
                    self.say(format!("[live] {host} failed: {reason}"));
                }
                self.error(status, &error)
            }
        }
    }

    /// The playlist with this viewer's links: the same ones again for the same segments.
    fn with_links(&self, text: &Text, is_media: bool) -> Result<String, Wrong> {
        let (ctx, tokens) = (self.ctx, self.ctx.tokens);
        let meta = tokens.child(&self.token, &self.entry);
        let own = Own {
            network: network_of(ctx.ip),
            ..Own::default()
        };
        let token_for = |resource: &str| {
            let user = &*self.entry.user;
            let token = tokens.mint_or_reuse(resource, user, None, &meta, own.clone(), now_ms());
            token.hex()
        };
        let mut link = links(tokens, &self.entry, meta.clone(), ctx.ip, true);
        let mut out = Vec::new();
        for (line, seq) in text.lines()? {
            out.push(if let Some(seq) = seq {
                let key = segment_key(self.cmd, seq, "");
                format!("/player/{}.ts", token_for(&key))
            } else if js_trim(line).is_empty() {
                line.to_string()
            } else if line.starts_with('#') {
                rewrite_tag(line, &text.from, &mut link).into_owned()
            } else if is_media {
                let address = text
                    .from
                    .join(js_trim(line))
                    .map_err(|_| Wrong::address())?;
                link(address.as_str(), Kind::Playlist)
            } else {
                format!("/live.m3u8?t={}&play=1&proxy=1", token_for(self.cmd))
            });
        }
        Ok(out.join("\n"))
    }

    /// Played, or failed. A film played by this route counts as played by its segments only.
    fn count(&self, status: StatusCode, error: &str) {
        let (events, entry) = (self.ctx.events, &self.entry);
        if status.as_u16() >= 400 {
            let status = Some(status.as_u16());
            events.failed(&self.token, entry, status, error, None, now_ms());
        } else if entry.meta.item_type == Some(ItemType::Live) {
            events.succeeded(&self.token, entry, now_ms());
        }
    }

    fn error(&self, status: u16, error: &str) -> Result<Response<Body>, &'static str> {
        let status = StatusCode::from_u16(status).map_err(|_| "status")?;
        self.count(status, error);
        let json = format!("{{\"error\":\"{error}\"}}");
        let ctx = self.ctx;
        Ok(api::answer(&ctx.request, ctx.stamp, status, json))
    }

    /// A past programme: its link, relayed by /api/proxy.
    async fn catch_up(&self, times: (u64, u64)) -> Result<Response<Body>, &'static str> {
        let link = ask_link(self.node, self.cmd, Some(times)).await;
        let Some(url) = link.map_err(|NoAnswer| "channel_link")? else {
            return self.error(400, "Unable to fetch catchup stream");
        };
        let (ctx, tokens) = (self.ctx, self.ctx.tokens);
        let meta = tokens.child(&self.token, &self.entry);
        let user = &*self.entry.user;
        let token = tokens.mint(&url, user, None, &meta, Own::default(), now_ms());
        let is_playlist = url.to_ascii_lowercase().contains(".m3u8");
        let more = if is_playlist { "&m3u8=1" } else { "" };
        let to = format!("/api/proxy?t={}{more}", token.hex());
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
        let to = HeaderValue::from_str(&to).map_err(|_| "location")?;
        headers.insert(header::LOCATION, to);
        let made = Made {
            status: StatusCode::FOUND,
            fixed: true,
            headers,
            payload: Payload::Bytes(Bytes::new()),
        };
        let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
        self.count(StatusCode::FOUND, "");
        Ok(response)
    }

    /// The name of a segment that is not known: started again, a channel of the other half's, or one
    /// from long ago.
    async fn find_segment(&self, seq: u64) -> Result<Option<String>, &'static str> {
        let looked = if self.slot.is_known() {
            self.media().await.map(|_| ())
        } else {
            self.look().await
        };
        match looked {
            Ok(()) => {}
            Err(Wrong::Node(why)) => return Err(why),
            Err(Wrong::Answer { error, reason, .. }) => {
                let (host, reason) = (host_label(self.cmd), reason.unwrap_or(error));
                self.say(format!(
                    "Failed to refresh the segment list ({host}): {reason}"
                ));
            }
        }
        Ok(self.slot.name_of(seq))
    }

    async fn segment(&self, seq: u64) -> Result<Response<Body>, &'static str> {
        let (ctx, slot) = (self.ctx, &self.slot);
        let name = match slot.name_of(seq) {
            Some(name) => Some(name),
            None => self.find_segment(seq).await?,
        };
        let Some(name) = name else {
            let ends = slot.with(|r| {
                let (from, to) = (r.segments.keys().min()?, r.segments.keys().max()?);
                Some((*from, *to))
            });
            let (from, to) = ends.flatten().unwrap_or_default();
            self.say(format!(
                "Sequence Out of Range: Requested {seq}, Available {from} to {to}"
            ));
            return said(ctx, StatusCode::NOT_FOUND, "Segment not found").await;
        };
        let next = slot.name_of(seq + 1).and_then(|next| slot.place_of(&next));
        let ahead = next.map(|address| self.read_ahead(seq + 1, address));
        let Some(address) = slot.place_of(&name) else {
            self.say("[Player] Error fetching segment: no address".into());
            let json = r#"{"error":"Internal Server Error","details":"Unexpected error"}"#;
            let status = StatusCode::INTERNAL_SERVER_ERROR;
            return Ok(api::answer(&ctx.request, ctx.stamp, status, json.into()));
        };
        let response = match self.segment_from(seq, &address).await {
            Ok(made) => {
                let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
                ctx.events.succeeded(&self.token, &self.entry, now_ms());
                response
            }
            Err(reason) => {
                self.say(format!("[Player] Error fetching segment: {reason}"));
                let text = "[Player] Error fetching segment: Unexpected error";
                let mut response = said(ctx, StatusCode::BAD_GATEWAY, text).await?;
                if ctx.request.headers.contains_key(header::RANGE) {
                    let never = HeaderValue::from_static("no-store");
                    response.headers_mut().insert(header::CACHE_CONTROL, never);
                }
                response
            }
        };
        let is_head = *ctx.request.method == Method::HEAD;
        Ok(with_ahead(response, is_head, ahead))
    }

    fn read_ahead(&self, seq: u64, address: Url) -> Ahead {
        let next = ReadAhead {
            relays: self.relays.clone(),
            segments: self.segments.clone(),
            facts: self.ctx.facts.clone(),
            home_network: self.ctx.home_network,
            key: segment_key(self.cmd, seq, ""),
            address,
        };
        Ahead(Some(tokio::spawn(next.run()).abort_handle()))
    }

    /// The whole segment from the shared ones; else, and for a part of one, what the CDN answers as it
    /// arrives. Err: for the log.
    async fn segment_from(&self, seq: u64, address: &Url) -> Result<Made, String> {
        let (relays, ctx) = (self.relays, self.ctx);
        let cache = HeaderValue::from_static(SEGMENT_CACHE);
        let range = ctx.request.headers.get(header::RANGE);
        if range.is_none_or(HeaderValue::is_empty) {
            let key = segment_key(self.cmd, seq, "");
            let fetch = || fetch_segment(relays, ctx, address, self.segments);
            let segment = self.segments.get(&key, address.path(), fetch).await;
            if let Some(segment) = segment {
                let mut headers = HeaderMap::new();
                headers.insert(header::CONTENT_LENGTH, segment.bytes.len().into());
                headers.insert(header::CONTENT_TYPE, segment.content_type);
                headers.insert(header::CACHE_CONTROL, cache);
                return Ok(Made {
                    status: StatusCode::OK,
                    fixed: false,
                    headers,
                    payload: Payload::Stream(Slices(segment.bytes).boxed_unsync()),
                });
            }
        }
        let mut headers = HeaderMap::new();
        for name in [header::RANGE, header::ACCEPT] {
            let value = ctx.request.headers.get(&name);
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                headers.insert(name, value.clone());
            }
        }
        let as_they_are = HeaderValue::from_static("identity");
        headers.insert(header::ACCEPT_ENCODING, as_they_are);
        let asked = relays.follow(ctx, Method::GET, address, &headers, SEGMENT_LIMIT);
        let got = match tokio::time::timeout(SEGMENT_LIMIT, asked).await {
            Ok(Ok((got, _))) => got,
            Ok(Err(lost)) => {
                self.say(format!("[Player] HTTP stream error: {lost}"));
                return Err("Stream connection failed".into());
            }
            Err(_) => return Err("Stream request timeout".into()),
        };
        let status = got.status;
        if !matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT) {
            let status = status.as_u16();
            return Err(format!("Failed to fetch segment: Upstream {status}"));
        }
        let made = relays.pass_on(address, Use::Segment, got, None);
        let mut made = made.map_err(String::from)?;
        for name in [
            header::ACCESS_CONTROL_ALLOW_METHODS,
            header::ACCESS_CONTROL_ALLOW_HEADERS,
        ] {
            made.headers.remove(name);
        }
        // A part is not what the link stands for.
        if status == StatusCode::OK {
            made.headers.insert(header::CACHE_CONTROL, cache);
        }
        Ok(made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access_log::AccessLog;
    use crate::stream_events::StreamEvents;
    use crate::stream_relay::tests::{Setup, follow_events, lines_of, log_of, set_up, sha1, words};
    use crate::stream_tokens::{Found, Part};
    use hyper::header::HeaderName;
    use regex::Regex;
    use std::collections::BTreeMap;
    use std::sync::LazyLock;

    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(\?t=|/player/)([0-9a-f]{32})").unwrap());

    fn recorded() -> Value {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("rust/tests/cases/live-portal.json");
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    /// Node, whose portal gives these links.
    #[derive(Clone, Default)]
    struct Node(Arc<Portals>);

    #[derive(Default)]
    struct Portals {
        /// For each command, one after the other; the last one again and again.
        links: Mutex<Value>,
        slow: Duration,
        /// What was asked for, and the channels told.
        linked: Mutex<Vec<Value>>,
        active: Mutex<Vec<String>>,
    }

    impl PortalCalls for Node {
        async fn ask_node(
            &self,
            path: &'static str,
            message: Value,
            _: Duration,
        ) -> Result<Value, String> {
            let me = &self.0;
            if path == "/__front/active-channel" {
                let id = message["id"].as_str().unwrap().to_string();
                locked(&me.active).push(id);
                tokio::time::sleep(me.slow).await;
                return Ok(json!({ "ok": true }));
            }
            assert_eq!(path, "/__front/channel-link");
            locked(&me.linked).push(message.clone());
            tokio::time::sleep(me.slow).await;
            let mut links = locked(&me.links);
            let waiting = links[message["cmd"].as_str().unwrap()].as_array_mut();
            let waiting = waiting.ok_or("404 Not Found")?;
            let url = if waiting.len() > 1 {
                waiting.remove(0)
            } else {
                waiting[0].clone()
            };
            Ok(json!({ "url": url }))
        }
    }

    fn node(links: Value, slow: u64) -> Node {
        Node(Arc::new(Portals {
            links: Mutex::new(links),
            slow: Duration::from_millis(slow),
            ..Portals::default()
        }))
    }

    /// The scenario's own tokens, as Node hands them over, by name.
    fn made(head: &Value, tokens: &StreamTokens) -> HashMap<String, String> {
        let mut ids = HashMap::new();
        for (at, (name, about)) in head["tokens"].as_object().unwrap().iter().enumerate() {
            let id = format!("{:032x}", at + 1);
            let mut entry = head["meta"].clone();
            let resource = about["resource"].as_str().or(head["cmd"].as_str());
            let user = about["user"].as_str().or(head["user"].as_str());
            let seen = if about["how"] == "ended" { 0 } else { now_ms() };
            entry["id"] = id.clone().into();
            entry["resource"] = resource.unwrap().into();
            entry["userLabel"] = user.unwrap().into();
            entry["createdAt"] = seen.into();
            entry["lastSeen"] = seen.into();
            if about["how"] == "foreign" {
                entry["firstIp"] = "203.0.113.77".into();
            }
            let given = json!({ "tokens": [entry], "seen": {} });
            assert_eq!(tokens.put(&given).unwrap()["refused"], json!([]));
            ids.insert(name.clone(), id);
        }
        ids
    }

    /// The text with its links numbered, and what the new ones stand for.
    fn numbered(
        text: &str,
        links: &mut Vec<String>,
        tokens: &StreamTokens,
        ip: &str,
    ) -> (String, Vec<Value>) {
        let mut new = Vec::new();
        let text = LINK.replace_all(text, |found: &regex::Captures<'_>| {
            let id = &found[2];
            let known = links.iter().position(|l| l == id);
            let at = known.unwrap_or_else(|| {
                let token = Token::parse(id).unwrap();
                let Found::Entry(entry) = tokens.resolve(&token, ip, now_ms()) else {
                    panic!("a link to nothing");
                };
                new.push(json!({
                    "resource": &*entry.resource, "userLabel": &*entry.user,
                    "label": entry.meta.label.as_deref(), "itemId": entry.meta.item_id.as_deref(),
                    "part": entry.own.part.map(Part::as_str), "brief": entry.own.brief,
                    "stable": entry.stable, "network": entry.own.network.as_deref(),
                }));
                links.push(id.to_string());
                links.len() - 1
            });
            format!("{}LINK{at}", &found[1])
        });
        (text.into_owned(), new)
    }

    /// The same as Node wrote it: what is not there is null, or false.
    fn wanted_link(link: &Value) -> Value {
        let mut link = link.clone();
        for name in ["part", "network"] {
            let value = link[name].take();
            link[name] = value;
        }
        for name in ["brief", "stable"] {
            link[name] = (link[name] == true).into();
        }
        link
    }

    /// What one viewer asks with, but for the address.
    struct Viewer {
        setup: Setup,
        relays: Arc<Relays>,
        portal: Portal,
        segments: Arc<Segments>,
        tokens: StreamTokens,
        events: Arc<StreamEvents>,
        access_log: Arc<AccessLog>,
        method: Method,
        headers: HeaderMap,
        ip: String,
    }

    impl Viewer {
        async fn new(all: &Value, head: &Value, fresh: Duration) -> Viewer {
            let mut setup = set_up(all, head).await;
            // The setup's own is not used again.
            let unused = Relays::new(Arc::default(), true);
            let relays = Arc::new(std::mem::replace(&mut setup.relays, unused));
            Viewer {
                setup,
                relays,
                portal: Portal {
                    fresh,
                    ..Portal::default()
                },
                segments: Arc::default(),
                tokens: StreamTokens::default(),
                events: Arc::default(),
                access_log: Arc::default(),
                method: Method::GET,
                headers: HeaderMap::new(),
                ip: "127.0.0.1".into(),
            }
        }

        async fn ask(&self, node: &Node, url: &str) -> Result<Answered, &'static str> {
            let (path, query) = match url.split_once('?') {
                Some((path, query)) => (path, Some(query)),
                None => (url, None),
            };
            let ctx = Ctx {
                request: api::Asked {
                    method: &self.method,
                    headers: &self.headers,
                    secure: false,
                },
                path,
                query,
                peer: "127.0.0.1",
                ip: &self.ip,
                agent: None,
                stamp: None,
                facts: &self.setup.facts,
                direct_links: false,
                home_network: true,
                retries: 3,
                timeout: Duration::from_secs(5),
                tokens: &self.tokens,
                events: &self.events,
                access_log: &self.access_log,
            };
            let (relays, segments) = (&self.relays, &self.segments);
            self.portal
                .answer(relays, &ctx, false, segments, node)
                .await
        }

        /// A new viewer's link to the channel.
        fn link(&self, cmd: &str) -> String {
            let (meta, own) = (Arc::default(), Own::default());
            let token = self.tokens.mint(cmd, "v", None, &meta, own, now_ms());
            format!("/live.m3u8?t={}", token.hex())
        }

        fn pages(&self, pages: Value) {
            *self.setup.provider.pages.lock().unwrap() = pages;
        }

        /// What the CDN was asked for since the last call, in order of the alphabet.
        fn asked(&self) -> Vec<String> {
            let asked = std::mem::take(&mut *self.setup.provider.asked.lock().unwrap());
            let mut asked: Vec<String> = asked.into_iter().map(|(asked, _)| asked).collect();
            asked.sort();
            asked
        }
    }

    async fn text_of(answered: Result<Answered, &'static str>) -> (u16, String) {
        let response = answered
            .unwrap_or_else(|why| panic!("left to Node: {why}"))
            .response;
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The links in a playlist, as they are asked for.
    fn links_in(text: &str) -> Vec<String> {
        let lines = text.lines().filter(|line| line.starts_with('/'));
        lines.map(String::from).collect()
    }

    async fn until(what: &str, is_so: impl Fn() -> bool) {
        for _ in 0..1000 {
            if is_so() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never: {what}");
    }

    /// Every channel's requests in turn: what was asked of the portal and the CDN, the status, headers
    /// and bytes, the links (the same ones again where Node gives the same again), what is counted,
    /// the channel told, and the log. Where Rust does better on purpose, `rust` says what it does.
    #[tokio::test]
    async fn channels_are_answered_as_node_answers_them() {
        let all = recorded();
        let (mut answered, mut left) = (0, 0);
        for scenario in all["scenarios"].as_array().unwrap() {
            let head = &scenario["head"];
            let mut viewer = Viewer::new(&all, head, Duration::ZERO).await;
            let ids = made(head, &viewer.tokens);
            let node = Node::default();
            let mut links: Vec<String> = Vec::new();
            let (teller, mut told) = follow_events(&viewer.events);
            let mut pages = head["pages"].clone();
            for (at, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
                let name = format!("{}: {}", head["name"], step["name"]);
                for (key, page) in step["pages"].as_object().into_iter().flatten() {
                    pages[key] = page.clone();
                }
                viewer.pages(pages.clone());
                viewer.asked();
                *locked(&node.0.links) = step["next"].clone();
                locked(&node.0.linked).clear();
                locked(&node.0.active).clear();
                viewer.access_log = Arc::default();
                viewer.method = step["method"].as_str().unwrap_or("GET").parse().unwrap();
                viewer.ip = step["ip"].as_str().unwrap_or("127.0.0.1").into();
                viewer.headers = HeaderMap::new();
                for (key, value) in step["headers"].as_object().into_iter().flatten() {
                    let key = HeaderName::from_bytes(key.as_bytes()).unwrap();
                    let value = value.as_str().unwrap().parse().unwrap();
                    viewer.headers.insert(key, value);
                }
                let mut url = step["url"].as_str().unwrap().to_string();
                for (name, id) in &ids {
                    url = url.replace(&format!("{{{name}}}"), id);
                }
                // The longest numbers first: LINK1 is the start of LINK13.
                for (at, link) in links.iter().enumerate().rev() {
                    url = url.replace(&format!("LINK{at}"), link);
                }

                let got = viewer.ask(&node, &url).await;
                if step["left"] == true {
                    assert!(got.is_err(), "{name}: not left to Node");
                    let lines = lines_of(&viewer.access_log).await;
                    assert!(lines.is_empty(), "{name}: logged");
                    left += 1;
                    continue;
                }
                let got = got.unwrap_or_else(|why| panic!("{name}: left to Node, {why}"));
                let (want, rust) = (&step["answer"], &step["rust"]);
                let is_other = rust["status"].is_u64();
                let status = u64::from(got.response.status().as_u16());
                let wanted = if is_other { rust } else { want };
                assert_eq!(status, wanted["status"], "{name}");
                let mut headers: BTreeMap<String, String> = got
                    .response
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
                    .collect();
                if let Some(to) = headers.get_mut("location") {
                    let (text, new) = numbered(to, &mut links, &viewer.tokens, &viewer.ip);
                    *to = text;
                    let wanted = step["made"].as_array().into_iter().flatten();
                    let wanted: Vec<Value> = wanted.map(wanted_link).collect();
                    assert_eq!(new, wanted, "{name}: links");
                }
                let mut wanted = words(&want["headers"]);
                wanted.remove("server"); // the CDN's (stream_relay.rs KEPT)
                if status == 502 && viewer.headers.contains_key(header::RANGE) {
                    wanted.insert("cache-control".into(), "no-store".into());
                }
                if !is_other {
                    assert_eq!(headers, wanted, "{name}");
                }
                let event = got.event.map(|e| {
                    let path = e.path.map(|p| {
                        let ids = ids.values().chain(&links);
                        ids.fold(p, |path, id| path.replace(&**id, "TOKEN"))
                    });
                    json!([{ "kind": e.kind, "path": path, "detail": e.detail }])
                });
                assert_eq!(event.unwrap_or_default(), step["events"], "{name}");

                let (mut bytes, mut whole) = (Vec::new(), true);
                let mut body = got.response.into_body();
                while let Some(frame) = body.frame().await {
                    let Ok(frame) = frame else {
                        whole = false;
                        break;
                    };
                    bytes.extend_from_slice(&frame.into_data().unwrap());
                }
                drop(body);
                // hyper sends no body for HEAD.
                if viewer.method == Method::HEAD {
                    bytes.clear();
                }
                assert_eq!(whole, want["whole"], "{name}: whole");
                if is_other {
                    let text = String::from_utf8(bytes).unwrap();
                    assert_eq!(text, rust["text"], "{name}");
                } else if let Some(text) = want["text"].as_str() {
                    let got = String::from_utf8(bytes).unwrap();
                    assert_eq!(got.len() as u64, want["length"], "{name}");
                    let (got, new) = numbered(&got, &mut links, &viewer.tokens, &viewer.ip);
                    assert_eq!(got, text, "{name}");
                    if status != 302 {
                        let wanted = step["made"].as_array().into_iter().flatten();
                        let wanted: Vec<Value> = wanted.map(wanted_link).collect();
                        assert_eq!(new, wanted, "{name}: links");
                    }
                } else {
                    assert_eq!(bytes.len() as u64, want["length"], "{name}");
                    assert_eq!(sha1(&bytes), want["sha1"], "{name}");
                }

                // The next segment is read ahead, so it may be on its way still.
                let of_node = step["asked"].as_array().unwrap();
                let wanted: Vec<(String, Option<BTreeMap<String, String>>)> =
                    if let Some(asked) = rust["asked"].as_array() {
                        let asked = asked.iter().map(|a| a.as_str().unwrap().to_string());
                        let mut asked: Vec<String> = asked.collect();
                        asked.sort();
                        assert!(asked.len() <= of_node.len(), "{name}: more than Node");
                        asked.into_iter().map(|a| (a, None)).collect()
                    } else {
                        of_node
                            .iter()
                            .map(|a| {
                                let sent = a["headers"].as_u64().unwrap() as usize;
                                let asked = a["asked"].as_str().unwrap().to_string();
                                (asked, Some(words(&all["sent"][sent])))
                            })
                            .collect()
                    };
                let provider = &viewer.setup.provider;
                let count = || provider.asked.lock().unwrap().len();
                until(&format!("{name}: all is asked"), || count() >= wanted.len()).await;
                tokio::time::sleep(Duration::from_millis(3)).await;
                let mut asked: Vec<(String, Option<BTreeMap<String, String>>)> =
                    std::mem::take(&mut *provider.asked.lock().unwrap())
                        .into_iter()
                        .map(|(asked, mut headers)| {
                            headers.remove("host");
                            headers.remove("connection");
                            (asked, Some(headers))
                        })
                        .collect();
                // What was asked twice is told apart by its headers: first as a whole, then passed on.
                asked.sort_by(|a, b| a.0.cmp(&b.0));
                let mut wanted = wanted;
                for ((_, got), (_, want)) in asked.iter_mut().zip(&mut wanted) {
                    match (got, want) {
                        // The codings are this side's own.
                        (Some(got), Some(want)) => {
                            assert!(got.remove("accept-encoding").is_some(), "{name}");
                            want.remove("accept-encoding");
                        }
                        (got, None) => *got = None,
                        (None, Some(_)) => unreachable!(),
                    }
                }
                // A kept connection that ends without an answer is tried again on a new one.
                let mut all_pages = pages.as_object().unwrap().values();
                if all_pages.any(|page| page["frame"] == "none") {
                    asked.dedup();
                    wanted.dedup();
                }
                assert_eq!(asked, wanted, "{name}: what was asked");
                let linked = std::mem::take(&mut *locked(&node.0.linked));
                if let Some(count) = rust["linked"].as_u64() {
                    assert_eq!(linked.len() as u64, count, "{name}: links made");
                } else {
                    let linked: Vec<Value> = linked
                        .into_iter()
                        .map(|mut asked| {
                            for time in ["start", "end"] {
                                if let Some(at) = asked[time].as_u64() {
                                    asked[time] = at.to_string().into();
                                }
                            }
                            asked
                        })
                        .map(|asked| {
                            let given = asked.as_object().unwrap().iter();
                            let given = given.filter(|(_, v)| !v.is_null());
                            given.map(|(k, v)| (k.clone(), v.clone())).collect()
                        })
                        .collect();
                    assert_eq!(Value::Array(linked), step["linked"], "{name}: links made");
                }
                let active = || json!(*locked(&node.0.active));
                let is_told = || active() == step["active"];
                until(&format!("{name}: the channel is told"), is_told).await;

                // Results are told at once, "Now watching" every 2 s.
                let ok = if rust["ok"].is_boolean() {
                    &rust["ok"]
                } else {
                    &step["counted"]["ok"]
                };
                let is_seen = step["touches"].as_array().is_some_and(|t| !t.is_empty());
                let is_told = !ok.is_null() || (at == 0 && is_seen);
                let wait = Duration::from_secs(if is_told { 10 } else { 0 });
                let mut result = Value::Null;
                while let Ok(Some(message)) = tokio::time::timeout(wait, told.recv()).await {
                    if at == 0 {
                        assert_eq!(touches_of(&message), step["touches"], "{name}: touches");
                    }
                    result = message["results"][0].clone();
                    if at == 0 || !result.is_null() {
                        break;
                    }
                }
                assert_eq!(result["ok"], *ok, "{name}: counted");
                if !rust["ok"].is_boolean() {
                    for what in ["status", "error"] {
                        assert_eq!(result[what], step["counted"][what], "{name}: counted");
                    }
                }

                let lines = lines_of(&viewer.access_log).await;
                let secret = lines
                    .iter()
                    .any(|l| l.contains("token=") || l.contains("mac="));
                assert!(!secret, "{name}: {lines:?}");
                let short = |lines: Vec<String>| -> Vec<String> {
                    let any = Regex::new("/player/[0-9A-Za-z]+").unwrap();
                    let lines = log_of(&lines).into_iter();
                    let lines = lines.map(|l| any.replace(&l, "/player/TOKEN").into_owned());
                    // The reasons are each side's own words.
                    lines
                        .map(|l| match l.split_once(": ") {
                            Some((what, _)) if l.starts_with("[Player]") => what.to_string(),
                            Some((what, _)) if l.starts_with("Failed to refresh") => {
                                what.to_string()
                            }
                            _ => match l.split_once(" {") {
                                Some((what, _)) => what.to_string(),
                                None => l,
                            },
                        })
                        .collect()
                };
                if rust.is_null() {
                    let wanted = step["log"].as_array().unwrap().iter();
                    let wanted = wanted.map(|l| l.as_str().unwrap().into()).collect();
                    let wanted = short(wanted);
                    assert_eq!(short(lines), wanted, "{name}: the log");
                }
                answered += 1;
            }
            teller.abort();
        }
        assert!(answered >= 200, "{answered} answered");
        assert_eq!(left, 6, "left to Node");
    }

    fn touches_of(message: &Value) -> Value {
        let touches = message["touches"].as_array().unwrap().iter();
        touches
            .map(|t| {
                let meta = &t["meta"];
                json!({
                    "type": t["type"], "ip": t["ip"], "resource": t["resource"], "user": t["user"],
                    "kind": meta["kind"], "label": meta["label"], "category": meta["category"],
                })
            })
            .collect()
    }

    const CMD: &str = "ffrt http://localhost/ch/71_";

    /// A channel of one quality behind `n` links.
    fn channel(n: u64) -> Value {
        let mut pages = json!({
            "cdn.invalid/a/s1.ts": { "n": 1000 }, "cdn.invalid/a/s2.ts": { "n": 1000 },
        });
        for n in 1..=n {
            let text = format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8?t={n}\n");
            pages[format!("cdn.invalid/a/m.m3u8?t={n}")] = json!({ "text": text });
            let text = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:4,\ns1.ts\n#EXTINF:4,\ns2.ts\n";
            pages[format!("cdn.invalid/a/v.m3u8?t={n}")] = json!({ "text": text });
        }
        pages
    }

    fn links_to(n: u64) -> Value {
        let links = (1..=n).map(|n| format!("http://cdn.invalid/a/m.m3u8?t={n}"));
        json!({ CMD: links.collect::<Vec<_>>() })
    }

    async fn a_viewer(fresh: Duration) -> Viewer {
        let all = recorded();
        Viewer::new(&all, &all["scenarios"][0]["head"], fresh).await
    }

    /// Two open a channel, look at its playlists and refresh them at the same time: each thing is
    /// asked for once. Node asked for the first look, and then for each viewer.
    #[tokio::test]
    async fn who_watches_together_asks_once() {
        let viewer = a_viewer(FRESH).await;
        viewer.pages(channel(1));
        let node = node(links_to(1), 20);
        let (a, b) = (viewer.link(CMD), viewer.link(CMD));
        let (a, b) = tokio::join!(viewer.ask(&node, &a), viewer.ask(&node, &b));
        let (a, b) = (text_of(a).await, text_of(b).await);
        assert_eq!((a.0, b.0), (200, 200));
        assert_eq!(locked(&node.0.linked).len(), 1);
        let opened = [
            "GET cdn.invalid/a/m.m3u8?t=1",
            "GET cdn.invalid/a/v.m3u8?t=1",
        ];
        assert_eq!(viewer.asked(), opened);
        // The same viewer in Node's eyes: the same link.
        assert_eq!(a, b);
        let play = &links_in(&a.1)[0];
        let (one, two) = tokio::join!(viewer.ask(&node, play), viewer.ask(&node, play));
        assert_eq!(text_of(one).await, text_of(two).await);
        assert!(viewer.asked().is_empty(), "it was read a moment ago");
        tokio::time::sleep(FRESH).await;
        let (one, two) = tokio::join!(viewer.ask(&node, play), viewer.ask(&node, play));
        assert_eq!(text_of(one).await, text_of(two).await);
        assert_eq!(viewer.asked(), opened[1..]);
        assert_eq!(locked(&node.0.linked).len(), 1);
    }

    #[tokio::test]
    async fn who_waits_for_a_portal_shares_its_failure() {
        let viewer = a_viewer(Duration::ZERO).await;
        let node = node(json!({ CMD: [null] }), 20);
        let link = viewer.link(CMD);
        let ask = || viewer.ask(&node, &link);
        let (a, b, c) = tokio::join!(ask(), ask(), ask());
        for got in [a, b, c] {
            let wanted = (404, r#"{"error":"Stream Not Found"}"#.to_string());
            assert_eq!(text_of(got).await, wanted);
        }
        assert_eq!(locked(&node.0.linked).len(), 1);
        // No answer from Node: its route tries for itself.
        *locked(&node.0.links) = Value::Null;
        let (a, b) = tokio::join!(ask(), ask());
        assert_eq!(
            (a.err(), b.err()),
            (Some("channel_link"), Some("channel_link"))
        );
        assert_eq!(locked(&node.0.linked).len(), 2);
    }

    /// A viewer who zaps on while the link is made, and comes back.
    #[tokio::test]
    async fn a_link_made_for_one_who_left_is_used() {
        let viewer = a_viewer(Duration::ZERO).await;
        viewer.pages(channel(2));
        let node = node(links_to(2), 300);
        let link = viewer.link(CMD);
        let left = Duration::from_millis(150);
        assert!(
            tokio::time::timeout(left, viewer.ask(&node, &link))
                .await
                .is_err()
        );
        assert!(viewer.asked().is_empty());
        assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 200);
        assert_eq!(locked(&node.0.linked).len(), 1);
        // The same when the link ran out.
        let refused = json!({ "status": 403, "text": "no" });
        let mut pages = channel(2);
        pages["cdn.invalid/a/m.m3u8?t=1"] = refused.clone();
        pages["cdn.invalid/a/v.m3u8?t=1"] = refused;
        viewer.pages(pages);
        let play = format!("{link}&play=1");
        assert!(
            tokio::time::timeout(left, viewer.ask(&node, &play))
                .await
                .is_err()
        );
        until("the link is made", || {
            locked(&viewer.portal.slot(CMD).held).unused.is_some()
        })
        .await;
        viewer.asked();
        assert_eq!(text_of(viewer.ask(&node, &play).await).await.0, 200);
        assert_eq!(locked(&node.0.linked).len(), 2);
    }

    /// Two find out at the same time that the link ran out, one by the channel, one by its playlist.
    #[tokio::test]
    async fn one_new_link_for_both_playlists() {
        let viewer = a_viewer(Duration::ZERO).await;
        viewer.pages(channel(1));
        let node = node(links_to(3), 20);
        let link = viewer.link(CMD);
        assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 200);
        let refused = json!({ "status": 403, "text": "no" });
        let mut pages = channel(3);
        pages["cdn.invalid/a/m.m3u8?t=1"] = refused.clone();
        pages["cdn.invalid/a/v.m3u8?t=1"] = refused;
        viewer.pages(pages);
        let play = format!("{link}&play=1");
        let (a, b) = tokio::join!(viewer.ask(&node, &link), viewer.ask(&node, &play));
        assert_eq!((text_of(a).await.0, text_of(b).await.0), (200, 200));
        assert_eq!(locked(&node.0.linked).len(), 2);
    }

    /// What Node fails on: a quality in its own folder, and an audio track beside it when the link ran
    /// out.
    #[tokio::test]
    async fn a_quality_in_a_folder_of_its_own() {
        let viewer = a_viewer(Duration::ZERO).await;
        let master = |n: u32| {
            let text = format!(
                "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"a.m3u8?t={n}\"\n#EXT-X-STREAM-INF:BANDWIDTH=1\nhd/v.m3u8?t={n}\n"
            );
            json!({ "text": text })
        };
        let media = json!({ "text": "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:4,\ns1.ts\n" });
        let mut pages = json!({
            "cdn.invalid/a/m.m3u8?t=1": master(1), "cdn.invalid/a/m.m3u8?t=2": master(2),
            "cdn.invalid/a/hd/v.m3u8?t=1": media, "cdn.invalid/a/hd/v.m3u8?t=2": media,
            "cdn.invalid/a/hd/s1.ts": { "n": 100 },
        });
        viewer.pages(pages.clone());
        let node = node(links_to(2), 0);
        let play = format!("{}&play=1", viewer.link(CMD));
        let (status, text) = text_of(viewer.ask(&node, &play).await).await;
        assert_eq!(status, 200);
        let segment = &links_in(&text)[0];
        assert_eq!(text_of(viewer.ask(&node, segment).await).await.0, 200);
        pages["cdn.invalid/a/hd/v.m3u8?t=1"] = json!({ "status": 403 });
        viewer.pages(pages);
        viewer.asked();
        assert_eq!(text_of(viewer.ask(&node, &play).await).await, (200, text));
        let asked = [
            "GET cdn.invalid/a/hd/v.m3u8?t=1",
            "GET cdn.invalid/a/hd/v.m3u8?t=2",
            "GET cdn.invalid/a/m.m3u8?t=2",
        ];
        assert_eq!(viewer.asked(), asked);
        assert_eq!(locked(&node.0.linked).len(), 2);
    }

    /// A channel that cannot be read here is Node's, its known segments and the others are not.
    #[tokio::test]
    async fn one_channel_does_not_move_the_others() {
        let viewer = a_viewer(Duration::ZERO).await;
        let mut pages = channel(1);
        viewer.pages(pages.clone());
        let mut links = links_to(1);
        links["other"] = json!(["http://cdn.invalid/a/m.m3u8?t=1"]);
        let node = node(links, 0);
        let play = format!("{}&play=1", viewer.link(CMD));
        let (_, text) = text_of(viewer.ask(&node, &play).await).await;
        let brotli = json!({ "headers": [["Content-Encoding", "br"]], "text": "x" });
        pages["cdn.invalid/a/v.m3u8?t=1"] = brotli;
        viewer.pages(pages);
        assert_eq!(viewer.ask(&node, &play).await.err(), Some("encoding"));
        assert_eq!(viewer.ask(&node, &play).await.err(), Some("odd_channel"));
        let segment = &links_in(&text)[0];
        assert_eq!(text_of(viewer.ask(&node, segment).await).await.0, 200);
        viewer.pages(channel(1));
        let other = viewer.link("other");
        assert_eq!(text_of(viewer.ask(&node, &other).await).await.0, 200);
        assert_eq!(locked(&node.0.linked).len(), 2);
    }

    #[tokio::test]
    async fn only_the_last_channel_is_told() {
        let (watched, node) = (Arc::<Watched>::default(), node(Value::Null, 30));
        for id in ["1", "2", "3"] {
            watched.is_now(&node, id.into());
            tokio::task::yield_now().await;
        }
        let told = || locked(&node.0.active).clone();
        until("the last one is told", || {
            told().last().is_some_and(|id| id == "3")
        })
        .await;
        assert_eq!(told(), ["1", "3"]);
        until("it is over", || !locked(&watched.0).is_under_way).await;
        watched.is_now(&node, "4".into());
        until("the next is told", || told().len() == 3).await;
    }

    /// What is read ahead goes on when the segment was sent, and ends when the viewer leaves before.
    #[tokio::test]
    async fn a_viewer_who_leaves_ends_what_is_read_ahead() {
        const SIZE: usize = 5 * SLICE + 7;
        for (frames, is_head, goes_on) in [
            (0, false, false),
            (2, false, false),
            (6, false, true),
            (0, true, true),
        ] {
            let task = tokio::spawn(std::future::pending::<()>());
            let body = Slices(Bytes::from(vec![7; SIZE])).boxed_unsync();
            let mut response = Response::new(body);
            let length = HeaderValue::from(SIZE);
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, length);
            let ahead = Ahead(Some(task.abort_handle()));
            let mut body = with_ahead(response, is_head, Some(ahead)).into_body();
            let mut size = 0;
            for _ in 0..frames {
                let frame = body.frame().await.unwrap().unwrap();
                size += frame.into_data().unwrap().len();
            }
            assert_eq!(size == SIZE, frames == 6);
            drop(body);
            tokio::time::sleep(Duration::from_millis(5)).await;
            assert_eq!(!task.is_finished(), goes_on, "{frames} {is_head}");
            task.abort();
        }
    }

    #[test]
    fn what_is_asked_is_read_as_node_reads_it() {
        let read = |query: &str| Asked::read(Some(query));
        let asked = |plays, id: Option<&str>, times| {
            let id = id.map(String::from);
            Ok(Asked { plays, id, times })
        };
        assert_eq!(Asked::read(None), asked(false, None, None));
        assert_eq!(read("t=a&id=7&play=1"), asked(true, Some("7"), None));
        assert_eq!(read("id=&play=01&end_time=5"), asked(false, None, None));
        let times = Some((5, 60));
        assert_eq!(read("start_time=5&end_time=60"), asked(false, None, times));
        for odd in ["0", "-1", "1e3", "x", "1.5", "1234567890123456"] {
            let query = format!("start_time={odd}&end_time=60");
            assert_eq!(read(&query), Err("times"), "{odd}");
        }
        assert_eq!(read("id=1&id=1"), Err("shape"));
    }

    #[test]
    fn a_token_names_a_segment() {
        let not = "Invalid resource ID format";
        for (resource, named) in [
            ("a<_>7", Named::Segment("a", 7)),
            ("a<_>9007199254740991", Named::Segment("a", MAX_SEQUENCE)),
            ("a<_>9007199254740992", Named::Unsure),
            ("a<_>", Named::Unsure),
            ("a<_>x", Named::Not("Invalid sequence ID")),
            ("a", Named::Not(not)),
            ("a<_>7<_>list", Named::Not(not)),
        ] {
            assert_eq!(read_name(resource), named, "{resource}");
        }
    }

    #[test]
    fn the_log_gets_a_host_only() {
        for (address, label) in [
            ("ffrt http://tv.invalid:8080/a/b?token=1", "tv.invalid:8080"),
            ("HTTPS://TV.invalid/x", "tv.invalid"),
            ("/ch/71_", "a portal link"),
            ("", "a portal link"),
        ] {
            assert_eq!(host_label(address), label);
        }
    }
}
