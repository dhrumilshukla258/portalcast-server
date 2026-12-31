//! Live channels of a Stalker portal: GET and HEAD /live.m3u8 and /player/{token}.ts
//! (routes/streaming/live.ts `handleProxy`, whose answers rust/tests/cases/live-portal.json records).
//! live.rs is the same for the other providers. The portal's session stays in Node (`PortalCalls`):
//! it makes a play link for a channel's command, and what is behind the link is asked for here.
//!
//! What must stay true:
//! - **A play link is made once for one need.** Making one may end the one before, and portals count
//!   them. One call at a time per channel, on a task of its own: a viewer who leaves meanwhile finds
//!   the link when coming back. Who was refused with a link takes the newer one, if there is one by
//!   then, before asking for another. After a link that did not help, the next one waits (`PAUSE`).
//! - **What one request asks for, all who wait for it get**, a failure too (`Shared`), and a playlist
//!   answers everybody for `FRESH`.
//! - **When the viewer leaves, the connections close.** Only that request reads the playlists; the
//!   segment read ahead for the viewer ends with the answer it was read beside (`Ahead`), and before a segment
//!   that failed is asked for again, unless others wait for it: an account may have one connection only.
//!   None is read ahead while the channel's segments outgrow their room (`Slot::outgrows`): it would be thrown away.
//! - **Only what begins as a playlist is one.** Error pages and notes come with status 200 too, and a
//!   link may lead to the stream itself, which has no end.
//! - **What is known of a channel is the active profile's** (`Facts::slot`): two portals may use the same
//!   commands. The tokens hold the command alone.
//! - **Either half can go on where the other was.** A segment's token is the channel's command and
//!   the segment's number, as Node makes it; whoever does not know the channel makes a link and looks.
//! - A segment's name is read from where its playlist is now, as in Node: after a new link the old
//!   names lead there too. Redirects do not count for that, only for the addresses in tags.
//!
//! Better than Node on purpose (`rust` in live-portal.json says where): a number that is not known
//! reads the playlist again before a link is made; the last quality is looked at, which is the one that
//! plays; a quality may lie in a folder of its own; a link that leads to the segments at once plays, as
//! the one quality there is, and its segments are looked for where redirects led; an audio track is
//! found by the channel's link of the moment (its token's `variant` is the address the master listed;
//! Node, when it gets one, passes that address on); a new link also after a second failed connection; a
//! part of a segment that is kept is cut out of it.
//!
//! Left to Node: `allowDirectStreams`, a time that is no plain number, a call that Node says is not
//! for it (409), and a channel that cannot be read here (TLS, a coding, an account in the address),
//! until nobody asked for it in ten minutes. That last one costs a second link.

use crate::api;
use crate::body::{Body, BoxError};
use crate::hapi_bytes::{self, End, Made, Payload};
use crate::live::{
    Checked, KEEP, LEFT_FOR, MANY, MAX_SEGMENT, PLAYLIST, SEGMENT_CACHE, checked, locked, said,
};
use crate::live_channel::{
    KEPT_SEGMENTS, Line, MAX_SEQUENCE, SEQUENCE, is_variant_line, segment_key,
};
use crate::live_segments::{Rest, Segment, Segments, read_segment};
use crate::settings::js_trim;
use crate::stream_playlist::{
    AXIOS, Kind, MAX_PLAYLIST, Read, TEXT, TOO_LARGE, Taken, has_too_long_names,
    has_too_many_links, links, read, rewrite_tag,
};
use crate::stream_relay::{Answered, Ctx, Relays, Use, host_of, is_packed, logged};
use crate::stream_tokens::{Entry, ItemType, Own, StreamTokens, Token, network_of};
use crate::time::now_ms;
use crate::upstream::{self, Facts};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Frame, SizeHint};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use url::Url;

/// How long the task that asks Node for a link waits: Node tries ten times, and each may be slow. The
/// link of a late answer is still used.
const LINK_LIMIT: Duration = Duration::from_secs(600);
/// How long a request waits for it. After that it fails: were it left to Node, that would make another.
const LINK_WAIT: Duration = Duration::from_secs(120);
/// Before the next link for a playlist that the last one did not bring back; twice as long each time,
/// up to `MAX_PAUSE`.
const PAUSE: Duration = Duration::from_secs(3);
const MAX_PAUSE: Duration = Duration::from_secs(30);
/// No segment is read ahead this long after one that outgrew its room.
const OUTGROWN: Duration = Duration::from_secs(600);
/// A link nobody has used yet is good this long.
const UNUSED: Duration = Duration::from_secs(30);
/// A playlist answers everybody this long: less than any player waits before it asks again.
const FRESH: Duration = Duration::from_secs(1);
/// live.ts: the first look at a channel, its playlists after that, both to the end; and a segment.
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
/// What a playlist begins with.
const MARK: &str = "#EXTM3U";
/// The list the channel itself plays; others have the name of an audio track.
const MAIN: &str = "";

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

/// Why Node gave no link, nor said that there is none.
#[derive(Clone, Copy)]
enum NoAnswer {
    /// The provider is no portal any more: its live route knows what to do.
    Changed,
    /// Not in time, or not at all.
    Silent,
}

impl From<NoAnswer> for Wrong {
    fn from(why: NoAnswer) -> Self {
        match why {
            NoAnswer::Changed => Wrong::Node("provider_changed"),
            NoAnswer::Silent => Wrong::failed("no answer about a link"),
        }
    }
}

/// A new play link; `times`: for a past programme. None: the portal gives none.
async fn ask_link<N: PortalCalls>(
    node: &N,
    cmd: &str,
    times: Option<(u64, u64)>,
    limit: Duration,
) -> Result<Option<String>, NoAnswer> {
    let mut message = json!({ "cmd": cmd });
    if let Some((start, end)) = times {
        message["start"] = start.into();
        message["end"] = end.into();
    }
    match node.ask_node("/__front/channel-link", message, limit).await {
        Ok(answer) => match answer.get("url") {
            Some(Value::String(url)) => Ok(Some(url.clone())),
            Some(Value::Null) => Ok(None),
            _ => Err(NoAnswer::Silent),
        },
        Err(error) if error.starts_with("409") => Err(NoAnswer::Changed),
        Err(_) => Err(NoAnswer::Silent),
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

/// Whether what came so far is the beginning of a playlist, or may become one.
fn may_be_playlist(bytes: &[u8]) -> bool {
    let rest = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    let rest = rest.trim_ascii_start();
    let mark = MARK.as_bytes();
    bytes.len() < 3 || rest.starts_with(mark) || mark.starts_with(rest)
}

fn playlist_of(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    js_trim(text).starts_with(MARK).then(|| text.to_string())
}

/// Why an answer could not be read.
enum Unread {
    Cut,
    Node(&'static str),
}

/// The playlist an answer holds. None: it holds something else, which is let go as soon as that shows.
async fn read_playlist(got: upstream::Got) -> Result<Option<String>, Unread> {
    if is_packed(&got.headers) {
        return match read(got, MAX_PLAYLIST).await {
            Read::Whole(bytes) => Ok(playlist_of(&bytes)),
            Read::Large => Ok(None),
            Read::Cut => Err(Unread::Cut),
            Read::Node(why) => Err(Unread::Node(why)),
        };
    }
    let (mut body, mut bytes) = (got.body, Vec::new());
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| Unread::Cut)?.into_data() else {
            continue;
        };
        bytes.extend_from_slice(&data);
        if bytes.len() > MAX_PLAYLIST || !may_be_playlist(&bytes) {
            return Ok(None);
        }
    }
    Ok(playlist_of(&bytes))
}

/// An answer to a request for a playlist.
struct Got {
    status: StatusCode,
    /// None: none came, whatever the status says.
    playlist: Option<Text>,
}

/// Why there is no answer.
enum Miss {
    /// The connection failed, or took too long: a second time in a row, a new link may help.
    Lost(String),
    Wrong(Wrong),
}

impl From<Miss> for Wrong {
    fn from(miss: Miss) -> Self {
        match miss {
            Miss::Lost(reason) => Wrong::failed(reason),
            Miss::Wrong(wrong) => wrong,
        }
    }
}

/// A playlist, and where it was read.
struct Text {
    text: String,
    /// After redirects.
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

    /// It lists segments, not qualities. A target duration is what every live playlist has; a list of
    /// channels, whose entries never end, has none.
    fn is_media(&self) -> bool {
        let has = |tag: &str| self.text.split('\n').any(|line| line.starts_with(tag));
        self.variant().is_none() && has("#EXTINF") && has("#EXT-X-TARGETDURATION")
    }

    /// The playlists its tags name: audio and subtitle tracks.
    fn nested(&self) -> Vec<Url> {
        let mut found = Vec::new();
        for line in self.text.split('\n').filter(|line| line.starts_with('#')) {
            rewrite_tag(line, &self.from, &mut |address, kind| {
                if kind == Kind::Playlist {
                    found.extend(Url::parse(address));
                }
                String::new()
            });
        }
        found
    }
}

fn path_of(name: &str) -> &str {
    name.split('?').next().unwrap_or("")
}

/// A playlist, and when it came.
type Seen = Option<(Arc<Text>, Instant)>;

/// One of the channel's playlists: each numbers its segments itself.
#[derive(Default)]
struct List {
    /// The segments' names, and what each is beside: where its playlist was read, after redirects, which may
    /// lead to another server each time.
    segments: HashMap<u64, (String, Arc<Url>)>,
    /// The first number it listed last.
    first: u64,
    /// As it came last.
    media: Seen,
}

impl List {
    /// Keeps the segments listed now, and drops those far away from them (segmentCache.ts
    /// pruneSegments). When the provider started again from below, all it listed before: a list that is
    /// only a little behind the last one is another server of the CDN's.
    fn keep(&mut self, lines: &[Line<'_>], beside: &Arc<Url>) {
        let listed: Vec<(u64, &str)> = lines
            .iter()
            .filter_map(|(line, seq)| Some(((*seq)?, *line)))
            .collect();
        let (Some((first, _)), Some((newest, _))) = (listed.first(), listed.last()) else {
            return;
        };
        let (first, newest) = (*first, *newest);
        let is_behind = self.segments.keys().any(|seq| *seq > newest);
        let is_other = listed.iter().any(|(seq, name)| {
            let known = self.segments.get(seq);
            known.is_some_and(|(known, _)| path_of(known) != path_of(name))
        });
        if newest < self.first || (is_behind && is_other) {
            self.segments.clear();
        }
        self.first = first;
        let low = first.min(newest.saturating_sub(KEPT_SEGMENTS));
        let high = newest + KEPT_SEGMENTS;
        self.segments.retain(|seq, _| (low..=high).contains(seq));
        let new = listed
            .iter()
            .map(|(seq, line)| (*seq, ((*line).to_string(), beside.clone())));
        self.segments.extend(new);
    }
}

/// What is known of a channel (live.ts CacheRecord).
struct Record {
    link: Link,
    /// The link was not read yet, so `variant` and `nested` are still from the one before.
    is_new: bool,
    /// The name of the playlist that plays, beside the link's address.
    variant: String,
    /// The link's own playlist is the one that plays, and this is where it was read, after redirects.
    direct: Option<Arc<Url>>,
    /// The audio and subtitle tracks.
    nested: Vec<Url>,
    /// By `list_of`; MAIN is the one that plays.
    lists: HashMap<String, List>,
    used: Instant,
    /// The link's own playlist.
    master: Seen,
}

impl Record {
    fn new(link: Link, master: Text) -> Record {
        let now = Instant::now();
        let mut record = Record {
            link,
            is_new: false,
            variant: String::new(),
            direct: None,
            nested: Vec::new(),
            lists: HashMap::new(),
            used: now,
            master: None,
        };
        record.reads(Arc::new(master));
        record
    }

    /// Where a track is now: the address the master lists, else the same path or file name.
    fn track(&self, name: &str) -> Option<&Url> {
        let url = Url::parse(name).ok();
        let path = url.as_ref().map_or(name, Url::path);
        let file = |path: &str| path.rsplit('/').next().unwrap_or("").to_string();
        let mut all = self.nested.iter();
        all.clone()
            .find(|u| u.as_str() == name)
            .or_else(|| all.clone().find(|u| u.path() == path))
            .or_else(|| all.find(|u| !file(path).is_empty() && file(u.path()) == file(path)))
    }

    /// What the segments of a track are kept under: its path, which stays when a new link gives its
    /// address another query; the whole address where only the query tells two of them apart.
    fn list_of(&self, name: &str) -> String {
        let Some(track) = self.track(name) else {
            return name.to_string();
        };
        let same = self.nested.iter().filter(|u| u.path() == track.path());
        let name = if same.count() == 1 {
            track.path()
        } else {
            track.as_str()
        };
        name.to_string()
    }

    fn address(&self, list: &str) -> Result<Url, Wrong> {
        if list == MAIN {
            let link = self.link.address()?;
            return match self.direct {
                Some(_) => Ok(link),
                None => beside(&link, &self.variant),
            };
        }
        let track = self.track(list).cloned();
        track.ok_or_else(|| Wrong::missing("No valid subpath found"))
    }

    fn moves_to(&mut self, link: Link) {
        self.link = link;
        self.is_new = true;
        self.master = None;
        for list in self.lists.values_mut() {
            list.media = None;
        }
    }

    /// The link's own playlist came.
    fn reads(&mut self, master: Arc<Text>) {
        self.is_new = false;
        self.nested = master.nested();
        if let Some(variant) = master.variant() {
            if self.direct.take().is_some() || self.variant != variant {
                self.variant = variant.to_string();
                self.list(MAIN).media = None;
            }
        } else if master.is_media() {
            let from = Arc::new(master.from.clone());
            let list = self.list(MAIN);
            // A number too large is told where the links are made.
            if let Ok(lines) = master.lines() {
                list.keep(&lines, &from);
            }
            list.media = Some((master.clone(), Instant::now()));
            self.direct = Some(from);
        }
        self.master = Some((master, Instant::now()));
    }

    /// The list's playlist, when reading the link brought it already.
    fn came_with_link(&self, list: &str) -> Option<Arc<Text>> {
        let master = self.master.as_ref();
        let master = master.filter(|_| list == MAIN && self.direct.is_some());
        master.map(|(text, _)| text.clone())
    }

    /// Where a segment is.
    fn place(&self, list: &str, seq: u64) -> Option<Url> {
        let (name, from) = self.lists.get(list)?.segments.get(&seq)?;
        usable(from.join(js_trim(name)).ok()).ok()
    }

    fn list(&mut self, list: &str) -> &mut List {
        self.lists.entry(list.to_string()).or_default()
    }
}

/// How it went with a playlist lately.
#[derive(Default)]
struct Tries {
    /// Connections that failed in a row.
    lost: u32,
    /// Links made since the playlist last worked, and when the next one may be.
    links: u32,
    until: Option<Instant>,
    /// What is answered until then.
    wrong: Option<Wrong>,
}

/// A channel that is Node's, for now.
#[derive(Clone, Copy)]
struct Left {
    /// The last request passed on to it.
    since: Instant,
    /// One answer that is not HTTP may be an accident.
    is_sure: bool,
    /// Its segments cannot be read here, not only its playlists.
    by_segment: bool,
}

#[derive(Default)]
struct Held {
    /// Links made so far.
    links: u64,
    /// The last one, until something was read with it.
    unused: Option<(Link, Instant)>,
    record: Option<Record>,
    left: Option<Left>,
    /// By list.
    tries: HashMap<String, Tries>,
}

/// None: still being made. Else whether there is one, for all who wait.
type LinkMade = Option<Result<bool, NoAnswer>>;

/// A playlist being read.
type Reading = Shared<Result<Arc<Text>, Wrong>>;

/// One channel.
#[derive(Default)]
struct Slot {
    held: Mutex<Held>,
    /// The link being made. Locked before `held`, never after.
    making: Mutex<Option<watch::Receiver<LinkMade>>>,
    look: Shared<Result<(), Wrong>>,
    renewal: Shared<Result<(), Wrong>>,
    master: Reading,
    media: Mutex<HashMap<String, Arc<Reading>>>,
    /// When a segment last was larger than the room for one that does not tell its length; none that fitted
    /// came since.
    outgrown: Mutex<Option<Instant>>,
}

impl Slot {
    fn outgrows(&self) -> bool {
        let outgrown = *locked(&self.outgrown);
        outgrown.is_some_and(|since| since.elapsed() < OUTGROWN)
    }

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

    /// Whether the playlist has listed this segment.
    fn has(&self, list: &str, seq: u64) -> bool {
        let has = |r: &mut Record| r.lists.get(list)?.segments.get(&seq).map(|_| ());
        self.with(has).flatten().is_some()
    }

    /// Where a segment is now.
    fn place_of(&self, list: &str, seq: u64) -> Option<Url> {
        self.with(|r| r.place(list, seq)).flatten()
    }

    fn reading(&self, list: &str) -> Arc<Reading> {
        let mut media = locked(&self.media);
        media.entry(list.to_string()).or_default().clone()
    }

    fn left(&self) -> Option<Left> {
        let left = locked(&self.held).left;
        left.filter(|left| left.is_sure && left.since.elapsed() < LEFT_FOR)
    }

    /// Whether the channel is Node's from now on, for this reason.
    fn leave(&self, why: &str, by_segment: bool) -> bool {
        // Without Node nobody else has the channel: the next request tries again.
        if crate::rust_switch::is_on() || why == "busy" {
            return false;
        }
        let mut held = locked(&self.held);
        let before = held.left.filter(|left| left.since.elapsed() < LEFT_FOR);
        let is_second = before.is_some_and(|left| left.by_segment == by_segment);
        let left = Left {
            since: Instant::now(),
            is_sure: why != "http" || is_second,
            by_segment: by_segment || before.is_some_and(|left| left.by_segment),
        };
        held.left = Some(left);
        left.is_sure
    }

    /// A request was passed on: Node has the channel's link, for as long as it is watched there.
    fn stays_left(&self) {
        if let Some(left) = &mut locked(&self.held).left {
            left.since = Instant::now();
        }
    }

    fn reads_well(&self, by_segment: bool) {
        let mut held = locked(&self.held);
        let is_over = |left: Left| !left.is_sure && left.by_segment == by_segment;
        if held.left.is_some_and(is_over) {
            held.left = None;
        }
    }

    /// The playlist can be watched.
    fn works(&self, list: &str) {
        locked(&self.held).tries.remove(list);
    }

    fn fails(&self, list: &str, wrong: &Wrong) {
        let mut held = locked(&self.held);
        let tries = held.tries.entry(list.to_string()).or_default();
        tries.wrong = Some(wrong.clone());
    }

    /// Counts a connection that failed, or one that did not. Whether it was the second failure in a row.
    fn connected(&self, list: &str, is_lost: bool) -> bool {
        let mut held = locked(&self.held);
        let tries = held.tries.entry(list.to_string()).or_default();
        tries.lost = if is_lost { tries.lost + 1 } else { 0 };
        let is_second = tries.lost == 2;
        if is_second {
            tries.lost = 0;
        }
        is_second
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

    /// Before the next link for this list, unless it works by then.
    fn rests(&self, list: &str, pause: Duration) {
        let mut held = locked(&self.held);
        let tries = held.tries.entry(list.to_string()).or_default();
        let pause = pause.saturating_mul(1 << tries.links.min(10));
        tries.links += 1;
        tries.until = Some(Instant::now() + pause.min(MAX_PAUSE));
    }

    /// Why no link may be made for this list now.
    fn resting(&self, list: &str) -> Option<Wrong> {
        let held = locked(&self.held);
        let tries = held.tries.get(list)?;
        tries.until.filter(|until| Instant::now() < *until)?;
        let wrong = tries.wrong.clone();
        Some(wrong.unwrap_or_else(|| Wrong::failed("a new link did not help")))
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

    /// A link that works, for `list`: one that is there, else a new one. None: the portal gives none.
    async fn link<N: PortalCalls>(
        self: &Arc<Self>,
        node: &N,
        cmd: &str,
        list: &str,
        refused: Option<u64>,
        pause: Duration,
    ) -> Result<Option<Link>, Wrong> {
        let mut answer = {
            let mut making = locked(&self.making);
            if let Some(link) = self.ready(refused) {
                return Ok(Some(link));
            }
            // One whose task is gone will never say.
            match making.clone().filter(|made| made.has_changed().is_ok()) {
                Some(under_way) => under_way,
                None => {
                    if let Some(wrong) = self.resting(list) {
                        return Err(wrong);
                    }
                    let (say, answer) = watch::channel(None);
                    *making = Some(answer.clone());
                    let (slot, node) = (self.clone(), node.clone());
                    let (cmd, list) = (cmd.to_string(), list.to_string());
                    // On its own: the link is made whether or not the viewer stays.
                    tokio::spawn(async move {
                        let got = ask_link(&node, &cmd, None, LINK_LIMIT).await;
                        let mut making = locked(&slot.making);
                        let made = got.map(|url| url.map(|url| slot.keep_link(url)).is_some());
                        slot.rests(&list, pause);
                        *making = None;
                        let _ = say.send(Some(made));
                    });
                    answer
                }
            }
        };
        let made: LinkMade =
            match tokio::time::timeout(LINK_WAIT, answer.wait_for(Option::is_some)).await {
                Ok(Ok(made)) => *made,
                Ok(Err(_)) | Err(_) => None,
            };
        match made {
            Some(Ok(true)) => match self.ready(refused) {
                Some(link) => Ok(Some(link)),
                None => Err(Wrong::failed("the link is gone")),
            },
            Some(Ok(false)) => Ok(None),
            Some(Err(why)) => Err(why.into()),
            None => Err(NoAnswer::Silent.into()),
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
struct Ahead(Option<JoinHandle<()>>);

impl Ahead {
    fn stays(mut self) {
        self.0 = None;
    }

    /// Ends it now: its connection is closed after this.
    async fn ends(mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
            let _ = task.await;
        }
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

/// Why there is no segment.
enum Unsent {
    /// Left to Node.
    Node(&'static str),
    /// For the log.
    Failed(String),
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

/// fetchSegmentBuffer: the segment whole. None: its answer is in `rest`, or it is asked for again, and passed on.
async fn fetch_segment(
    relays: &Relays,
    ctx: &Ctx<'_>,
    address: &Url,
    segments: &Segments,
    slot: &Slot,
    rest: Option<&Rest>,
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
    match read_segment(got, length, most).await {
        Taken::Whole(bytes) => {
            *locked(&slot.outgrown) = None;
            Some(Segment::new(bytes, kind))
        }
        Taken::Large(mut got) => {
            *locked(&slot.outgrown) = Some(Instant::now());
            if let Some(rest) = rest {
                got.body.hold(room);
                *locked(rest) = Some(got);
            }
            None
        }
        Taken::Cut => None,
    }
}

/// A segment to be read ahead, with all that needs: the request it is read beside may end first.
struct ReadAhead {
    relays: Arc<Relays>,
    slot: Arc<Slot>,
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
        let (relays, slot, segments) = (&self.relays, &self.slot, &self.segments);
        let fetch = || fetch_segment(relays, &ctx, &self.address, segments, slot, None);
        let read = segments.get(&self.key, self.address.path(), fetch);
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
    /// The channel, the segment's number, and the list it is in.
    Segment(&'a str, u64, &'a str),
    /// Not a segment: Node's answer.
    Not(&'static str),
    /// JavaScript may read a number in it.
    Unsure,
}

fn read_name(resource: &str) -> Named<'_> {
    let mut parts = resource.splitn(3, "<_>");
    let (Some(cmd), Some(seq)) = (parts.next(), parts.next()) else {
        return Named::Not("Invalid resource ID format");
    };
    let is_plain = !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit());
    let number = is_plain.then(|| seq.parse::<u64>().ok()).flatten();
    match number.filter(|n| *n <= MAX_SEQUENCE) {
        Some(number) => Named::Segment(cmd, number, parts.next().unwrap_or(MAIN)),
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
pub struct Portal {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    watched: Arc<Watched>,
    fresh: Duration,
    pause: Duration,
}

impl Default for Portal {
    fn default() -> Self {
        Portal {
            slots: Mutex::default(),
            watched: Arc::default(),
            fresh: FRESH,
            pause: PAUSE,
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
    /// What the names of the shared segments begin with: the profile and its portal.
    scope: String,
    slot: Arc<Slot>,
    fresh: Duration,
    pause: Duration,
}

/// One of a channel's playlists, as it is asked for.
enum Asks<'a> {
    /// The link's own.
    Master,
    /// The one that plays.
    Main,
    /// A track, by the address it had when its link was made.
    Track(&'a str),
}

impl Portal {
    /// The answer to a request `live::is_asked` knows, or why it is left to Node. `segments`: those
    /// shared with the other providers' channels.
    pub async fn answer<N: PortalCalls>(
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
                Named::Segment(cmd, seq, list) => (cmd, Some((seq, list))),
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
        let profile = ctx.facts.slot.ok_or("no_profile")?;
        let scope = format!("{profile} {} ", ctx.facts.base);
        let play = Play {
            relays,
            ctx,
            segments,
            node,
            token,
            entry,
            cmd,
            slot: self.slot(&format!("{scope}{cmd}")),
            scope,
            fresh: self.fresh,
            pause: self.pause,
        };
        if let Some(left) = play.slot.left() {
            // A segment known here is still given: Node would make a link for it.
            let is_here = |(seq, list)| play.slot.has(list, seq);
            if left.by_segment || !segment.is_some_and(is_here) {
                play.slot.stays_left();
                return Err("odd_channel");
            }
        }
        ctx.events.touch("live", ctx.ip, cmd, &play.entry);
        let response = if let Some((seq, list)) = segment {
            play.segment(list, seq).await?
        } else {
            if let Some(id) = asked.id.filter(|id| id.len() <= 64) {
                self.watched.is_now(node, id);
            }
            match asked.times {
                Some(times) => play.catch_up(times).await?,
                None => {
                    let asks = match &play.entry.own.variant {
                        Some(track) => Asks::Track(track),
                        None if asked.plays => Asks::Main,
                        None => Asks::Master,
                    };
                    play.playlist(asks).await?
                }
            }
        };
        Ok(Answered {
            response: logged(ctx, started, response),
            event: None,
        })
    }

    fn slot(&self, channel: &str) -> Arc<Slot> {
        let mut slots = locked(&self.slots);
        if let Some(slot) = slots.get(channel) {
            return slot.clone();
        }
        if slots.len() >= MANY {
            slots.retain(|_, s| Arc::strong_count(s) > 1 || s.is_known() || s.left().is_some());
        }
        let slot: Arc<Slot> = Arc::default();
        slots.insert(channel.to_string(), slot.clone());
        slot
    }
}

impl<N: PortalCalls> Play<'_, N> {
    fn say(&self, line: String) {
        self.ctx.access_log.line(line);
    }

    async fn link(&self, list: &str, refused: Option<u64>) -> Result<Option<Link>, Wrong> {
        let (slot, pause) = (&self.slot, self.pause);
        slot.link(self.node, self.cmd, list, refused, pause).await
    }

    /// The answer at `url`, to its end within `limit`. None is not asked for again.
    async fn get(&self, url: &Url, agent: &'static str, limit: Duration) -> Result<Got, Miss> {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static(TEXT));
        headers.insert(header::USER_AGENT, HeaderValue::from_static(agent));
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(CODINGS));
        let (relays, ctx) = (self.relays, self.ctx);
        let answered = async {
            let asked = relays.follow(ctx, Method::GET, url, &headers, limit);
            let (got, from) = asked.await.map_err(|lost| match lost.for_node() {
                Some(why) => self.odd(why),
                None => Miss::Lost(lost.to_string()),
            })?;
            let status = got.status;
            // An error is known by its status alone.
            let text = if status.is_success() {
                read_playlist(got).await.map_err(|unread| match unread {
                    Unread::Cut => Miss::Lost("the playlist was cut off".into()),
                    Unread::Node(why) => self.odd(why),
                })?
            } else {
                None
            };
            // One that names more than any playlist does is none.
            let text = text.filter(|text| !has_too_many_links(text, &from));
            let playlist = text.map(|text| Text { text, from });
            Ok::<Got, Miss>(Got { status, playlist })
        };
        let got = match tokio::time::timeout(limit, answered).await {
            Ok(got) => got?,
            Err(_) => return Err(Miss::Lost("timed out".into())),
        };
        self.slot.reads_well(false);
        Ok(got)
    }

    /// What Node reads better. Not at once where it may be an accident: Node would make a link.
    fn odd(&self, why: &'static str) -> Miss {
        if self.slot.leave(why, false) {
            Miss::Wrong(Wrong::Node(why))
        } else {
            Miss::Wrong(Wrong::failed(why))
        }
    }

    /// A playlist of a channel that is known. None: the link is no longer good for it.
    async fn try_get(&self, list: &str, address: &Url) -> Result<Option<Text>, Wrong> {
        match self.get(address, AXIOS, PLAYLIST_LIMIT).await {
            Ok(got) => {
                self.slot.connected(list, false);
                Ok(got.playlist)
            }
            Err(Miss::Lost(_)) if self.slot.connected(list, true) => Ok(None),
            Err(miss) => Err(miss.into()),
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
            if let Err(wrong) = &looked {
                self.slot.fails(MAIN, wrong);
            }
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
        let link = self.link(MAIN, None).await?.ok_or_else(|| Wrong::Answer {
            status: 404,
            error: NONE.into(),
            reason: Some(NONE.into()),
        })?;
        let master = self.get(&link.address()?, FIRST_AGENT, FIRST_LIMIT).await?;
        if !master.status.is_success() {
            return Err(refused(&master));
        }
        let master = master.playlist;
        let master = master.ok_or_else(|| Wrong::failed("the link leads to no playlist"))?;
        let is_media = master.is_media();
        if !is_media && master.variant().is_none() {
            return Err(Wrong::failed("No Sub-playlist found in Master"));
        }
        let mut record = Record::new(link, master);
        if is_media {
            locked(&self.slot.held).record = Some(record);
            self.slot.works(MAIN);
            return Ok(());
        }
        let media = self
            .get(&record.address(MAIN)?, FIRST_AGENT, SLOW_LIMIT)
            .await?;
        if !media.status.is_success() {
            return Err(refused(&media));
        }
        // One that is no playlist (yet) is asked for again, by a new link, when it is played.
        let works = media.playlist.is_some();
        if let Some(media) = media.playlist {
            let list = record.list(MAIN);
            list.keep(&media.lines()?, &Arc::new(media.from.clone()));
            list.media = Some((Arc::new(media), Instant::now()));
        }
        // It waited only for the playlist behind it. Asked for again it would cost the viewer that time once
        // more, and a link that works once is used up.
        if let Some((_, at)) = &mut record.master {
            *at = Instant::now();
        }
        locked(&self.slot.held).record = Some(record);
        if works {
            self.slot.works(MAIN);
        }
        Ok(())
    }

    fn if_fresh(&self, seen: &Seen) -> Option<Arc<Text>> {
        let seen = seen.as_ref().filter(|(_, at)| at.elapsed() < self.fresh);
        seen.map(|(text, _)| text.clone())
    }

    /// What the channel's new link lists, once for all who wait for it.
    async fn read_new_link(&self) -> Result<(), Wrong> {
        let slot = &self.slot;
        let read = slot.renewal.get(async {
            let (link, is_new) = slot.known(|r| (r.link.clone(), r.is_new))?;
            if !is_new {
                return Ok(());
            }
            let got = match link.address() {
                Ok(address) => self
                    .get(&address, AXIOS, SLOW_LIMIT)
                    .await
                    .map_err(Wrong::from),
                Err(wrong) => Err(wrong),
            };
            // Whatever it answered: who is refused again needs another link.
            slot.with(|r| {
                if r.link.number == link.number {
                    r.is_new = false;
                }
            });
            let got = got?;
            let Some(master) = got.playlist else {
                if got.status.is_success() {
                    return Err(Wrong::failed("the new link leads to no playlist"));
                }
                let error = format!("Upstream Error {}", got.status.as_u16());
                return Err(Wrong::refused(got.status, error, None));
            };
            let can_play = master.variant().is_some() || master.is_media();
            slot.known(|r| {
                if r.link.number == link.number {
                    r.reads(Arc::new(master));
                }
            })?;
            if can_play {
                Ok(())
            } else {
                Err(Wrong::missing("No valid subpath found"))
            }
        });
        read.await
    }

    /// The link's own playlist.
    async fn read_master(&self) -> Result<Arc<Text>, Wrong> {
        let slot = &self.slot;
        self.look().await?;
        if let Some(text) = slot.known(|r| self.if_fresh(&r.master))? {
            return Ok(text);
        }
        let link = slot.known(|r| r.link.clone())?;
        let text = match self.try_get(MAIN, &link.address()?).await? {
            Some(text) => {
                let text = Arc::new(text);
                let lines = text.lines()?;
                slot.known(|r| {
                    // Not over what a newer link gave meanwhile.
                    if r.link.number == link.number {
                        r.reads(text.clone());
                        let from = Arc::new(text.from.clone());
                        r.list(MAIN).keep(&lines, &from);
                    }
                })?;
                text.clone()
            }
            None => {
                let new = self.link(MAIN, Some(link.number)).await?;
                let host = host_label(new.as_ref().map_or("", |link| &link.url));
                self.say(format!("Refreshed the master playlist link ({host})"));
                if new.is_none() {
                    return Err(Wrong::failed("the portal gives no link"));
                }
                if let Err(Wrong::Node(why)) = self.read_new_link().await {
                    return Err(Wrong::Node(why));
                }
                let text = slot.known(|r| r.master.as_ref().map(|(text, _)| text.clone()))?;
                text.ok_or_else(|| Wrong::failed("the new link leads to no playlist"))?
            }
        };
        slot.known(|r| r.used = Instant::now())?;
        if text.is_media() {
            slot.works(MAIN);
        }
        Ok(text)
    }

    /// The playlist that plays, or a track.
    async fn read_media(&self, list: &str) -> Result<Arc<Text>, Wrong> {
        let slot = &self.slot;
        self.look().await?;
        if let Some(text) = slot.known(|r| self.if_fresh(&r.list(list).media))? {
            return Ok(text);
        }
        let place = || slot.known(|r| r.address(list).map(|at| (at, r.link.number)));
        let mut read = None;
        if slot.known(|r| r.is_new)? {
            // Behind a link that was not read yet it has another name.
            self.read_new_link().await?;
        } else {
            let (address, number) = place()??;
            read = self.try_get(list, &address).await?.map(|t| (t, number));
            if read.is_none() {
                if self.link(list, Some(number)).await?.is_none() {
                    return Err(Wrong::missing("Stream Not Found"));
                }
                self.read_new_link().await?;
            }
        }
        let (text, number) = match read {
            Some(read) => read,
            None => {
                if let Some(text) = slot.known(|r| r.came_with_link(list))? {
                    slot.known(|r| r.used = Instant::now())?;
                    slot.works(list);
                    return Ok(text);
                }
                let (address, number) = place()??;
                let got = self.get(&address, AXIOS, PLAYLIST_LIMIT).await?;
                let status = got.status.as_u16();
                let none = || Wrong::failed(format!("no playlist by the new link (HTTP {status})"));
                (got.playlist.ok_or_else(none)?, number)
            }
        };
        let text = Arc::new(text);
        let lines = text.lines()?;
        slot.known(|r| {
            r.used = Instant::now();
            // Not over what a newer link gave meanwhile.
            if r.link.number == number {
                let from = Arc::new(text.from.clone());
                if list == MAIN && r.direct.is_some() {
                    r.direct = Some(from.clone());
                }
                let list = r.list(list);
                list.keep(&lines, &from);
                list.media = Some((text.clone(), Instant::now()));
            }
        })?;
        slot.works(list);
        Ok(text.clone())
    }

    /// `read_media` for all who ask now.
    async fn media(&self, list: &str) -> Result<Arc<Text>, Wrong> {
        let reading = self.slot.reading(list);
        let read = reading.get(async {
            let read = self.read_media(list).await;
            if let Err(wrong) = &read {
                self.slot.fails(list, wrong);
            }
            read
        });
        read.await
    }

    async fn master(&self) -> Result<Arc<Text>, Wrong> {
        let read = self.slot.master.get(async {
            let read = self.read_master().await;
            if let Err(wrong) = &read {
                self.slot.fails(MAIN, wrong);
            }
            read
        });
        read.await
    }

    /// The playlist asked for, with this viewer's links.
    async fn read(&self, asks: &Asks<'_>) -> Result<String, Wrong> {
        let (text, list) = match asks {
            Asks::Master => {
                let text = self.master().await?;
                let list = text.is_media().then(|| MAIN.to_string());
                (text, list)
            }
            Asks::Main => (self.media(MAIN).await?, Some(MAIN.to_string())),
            Asks::Track(address) => {
                self.look().await?;
                let list = self.slot.known(|r| r.list_of(address))?;
                (self.media(&list).await?, Some(list))
            }
        };
        self.with_links(&text, list.as_deref())
    }

    async fn playlist(&self, asks: Asks<'_>) -> Result<Response<Body>, &'static str> {
        // A track says nothing about whether the channel plays.
        let counts = !matches!(asks, Asks::Track(_));
        match self.read(&asks).await {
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
                if counts {
                    self.count(StatusCode::OK, "");
                }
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
                self.error(status, &error, counts)
            }
        }
    }

    /// The playlist with this viewer's links: the same ones again for the same segments. `list`: the
    /// one it is; None: the link's own.
    fn with_links(&self, text: &Text, list: Option<&str>) -> Result<String, Wrong> {
        let (ctx, tokens) = (self.ctx, self.ctx.tokens);
        let lines = text.lines()?;
        let name = self.cmd.len() + list.unwrap_or(MAIN).len();
        if has_too_long_names(lines.iter().map(|(line, _)| *line), name) {
            return Err(Wrong::failed(TOO_LARGE));
        }
        let meta = tokens.child(&self.token, &self.entry);
        let token_for = |resource: &str, track: Option<&str>| {
            let own = Own {
                variant: track.map(Arc::from),
                network: network_of(ctx.ip),
                ..Own::default()
            };
            let user = &*self.entry.user;
            let token = tokens.mint_or_reuse(resource, user, None, &meta, own, now_ms());
            token.hex()
        };
        let play = |track: Option<&str>| {
            let token = token_for(self.cmd, track);
            format!("/live.m3u8?t={token}&play=1&proxy=1")
        };
        let mut link = links(tokens, &self.entry, meta.clone(), ctx.ip, true);
        let mut out = Vec::new();
        for (line, seq) in lines {
            out.push(if let Some(seq) = seq {
                let key = segment_key(self.cmd, seq, list.unwrap_or(MAIN));
                format!("/player/{}.ts", token_for(&key, None))
            } else if js_trim(line).is_empty() {
                line.to_string()
            } else if line.starts_with('#') {
                let mut in_tag = |address: &str, kind: Kind| {
                    if list.is_none() && kind == Kind::Playlist {
                        play(Some(address))
                    } else {
                        link(address, kind)
                    }
                };
                rewrite_tag(line, &text.from, &mut in_tag).into_owned()
            } else if list.is_some() {
                let address = text
                    .from
                    .join(js_trim(line))
                    .map_err(|_| Wrong::address())?;
                link(address.as_str(), Kind::Playlist)
            } else {
                play(None)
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

    fn error(
        &self,
        status: u16,
        error: &str,
        counts: bool,
    ) -> Result<Response<Body>, &'static str> {
        let status = StatusCode::from_u16(status).map_err(|_| "status")?;
        if counts {
            self.count(status, error);
        }
        let json = format!("{{\"error\":\"{error}\"}}");
        let ctx = self.ctx;
        Ok(api::answer(&ctx.request, ctx.stamp, status, json))
    }

    /// A past programme: its link, relayed by /api/proxy.
    async fn catch_up(&self, times: (u64, u64)) -> Result<Response<Body>, &'static str> {
        let url = match ask_link(self.node, self.cmd, Some(times), LINK_WAIT).await {
            Ok(Some(url)) => url,
            Ok(None) => return self.error(400, "Unable to fetch catchup stream", true),
            Err(NoAnswer::Changed) => return Err("provider_changed"),
            Err(NoAnswer::Silent) => {
                self.say("Catchup stream error: no answer about a link".into());
                return self.error(500, "Catchup stream fetch failed", true);
            }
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

    /// Looks for a segment that is not known: started again, a channel of the other half's, or one
    /// from long ago.
    async fn find_segment(&self, list: &str, seq: u64) -> Result<bool, &'static str> {
        // The first look reads only the playlist that plays: a track's is read by itself.
        let looked = if list != MAIN || self.slot.is_known() {
            self.media(list).await.map(|_| ())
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
        Ok(self.slot.has(list, seq))
    }

    async fn segment(&self, list: &str, seq: u64) -> Result<Response<Body>, &'static str> {
        let (ctx, slot) = (self.ctx, &self.slot);
        if !slot.has(list, seq) && !self.find_segment(list, seq).await? {
            let ends = slot.with(|r| {
                let known = &r.lists.get(list)?.segments;
                let (from, to) = (known.keys().min()?, known.keys().max()?);
                Some((*from, *to))
            });
            let (from, to) = ends.flatten().unwrap_or_default();
            self.say(format!(
                "Sequence Out of Range: Requested {seq}, Available {from} to {to}"
            ));
            return said(ctx, StatusCode::NOT_FOUND, "Segment not found").await;
        }
        let next_key = self.key(list, seq + 1);
        let next = slot.place_of(list, seq + 1);
        let next = next.filter(|_| !slot.outgrows());
        let mut ahead = next.map(|address| self.read_ahead(next_key.clone(), address));
        let Some(address) = slot.place_of(list, seq) else {
            self.say("[Player] Error fetching segment: no address".into());
            let json = r#"{"error":"Internal Server Error","details":"Unexpected error"}"#;
            let status = StatusCode::INTERNAL_SERVER_ERROR;
            return Ok(api::answer(&ctx.request, ctx.stamp, status, json.into()));
        };
        let key = self.key(list, seq);
        let made = self.segment_from(&key, &address, &next_key, &mut ahead);
        let made = made.await;
        if slot.outgrows() {
            // The one beside it will hardly fit either.
            ahead = None;
        }
        let response = match made {
            Ok(made) => {
                let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
                ctx.events.succeeded(&self.token, &self.entry, now_ms());
                response
            }
            Err(Unsent::Node(why)) => return Err(why),
            Err(Unsent::Failed(reason)) => {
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

    /// A segment's name among the shared ones.
    fn key(&self, list: &str, seq: u64) -> String {
        format!("{}{}", self.scope, segment_key(self.cmd, seq, list))
    }

    fn read_ahead(&self, key: String, address: Url) -> Ahead {
        let next = ReadAhead {
            relays: self.relays.clone(),
            slot: self.slot.clone(),
            segments: self.segments.clone(),
            facts: self.ctx.facts.clone(),
            home_network: self.ctx.home_network,
            key,
            address,
        };
        Ahead(Some(tokio::spawn(next.run())))
    }

    /// A segment, or a part of one, that Node may be able to pass on.
    fn odd_segment(&self, why: &'static str) -> Unsent {
        if self.slot.leave(why, true) {
            Unsent::Node(why)
        } else {
            Unsent::Failed(why.into())
        }
    }

    /// The CDN's answer, for one viewer.
    async fn ask_segment(&self, address: &Url) -> Result<upstream::Got, Unsent> {
        let (relays, ctx) = (self.relays, self.ctx);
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
        match tokio::time::timeout(SEGMENT_LIMIT, asked).await {
            Ok(Ok((got, _))) => Ok(got),
            Ok(Err(lost)) => {
                if let Some(why) = lost.for_node() {
                    return Err(self.odd_segment(why));
                }
                self.say(format!("[Player] HTTP stream error: {lost}"));
                Err(Unsent::Failed("Stream connection failed".into()))
            }
            Err(_) => Err(Unsent::Failed("Stream request timeout".into())),
        }
    }

    /// The segment from the shared ones, which a part is cut out of when it is there; else what the CDN
    /// answers as it arrives. `ahead`: what is read ahead beside it, kept under `next_key`.
    async fn segment_from(
        &self,
        key: &str,
        address: &Url,
        next_key: &str,
        ahead: &mut Option<Ahead>,
    ) -> Result<Made, Unsent> {
        let (relays, ctx, segments) = (self.relays, self.ctx, self.segments);
        let cache = HeaderValue::from_static(SEGMENT_CACHE);
        let range = ctx.request.headers.get(header::RANGE);
        let is_whole = range.is_none_or(HeaderValue::is_empty);
        let rest = Rest::default();
        if is_whole || segments.has(key, address.path()) {
            // A part cannot be cut out of what has no length.
            let rest = is_whole.then_some(&rest);
            let fetch = || fetch_segment(relays, ctx, address, segments, &self.slot, rest);
            if let Some(segment) = segments.get(key, address.path(), fetch).await {
                self.slot.reads_well(true);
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
        let rest = rest.into_inner().unwrap_or_else(PoisonError::into_inner);
        let got = match rest {
            Some(got) => *got,
            None => {
                // It may have taken the account's one connection from this one. Another viewer who waits for
                // it would have to begin anew.
                if is_whole
                    && !segments.is_shared(next_key)
                    && let Some(ahead) = ahead.take()
                {
                    ahead.ends().await;
                }
                self.ask_segment(address).await?
            }
        };
        let status = got.status;
        if !matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT) {
            let status = status.as_u16();
            let reason = format!("Failed to fetch segment: Upstream {status}");
            return Err(Unsent::Failed(reason));
        }
        let made = relays.pass_on(address, Use::Segment, got, None);
        let mut made = made.map_err(|why| self.odd_segment(why))?;
        self.slot.reads_well(true);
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
#[path = "live_portal_tests.rs"]
mod tests;
