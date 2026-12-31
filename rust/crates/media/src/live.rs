//! Live channels of an Xtream or M3U provider: GET and HEAD /live.m3u8 and /player/{token}.ts
//! (routes/streaming/live.ts and services/LiveStreamService.ts, whose answers
//! rust/tests/cases/live.json records). A channel's address is its command itself, so nothing is
//! asked of Node. Both routes are answered here, or neither: a segment's link only means something
//! beside the playlist it was in. A segment whose playlist is not known (a restart, the other half
//! made it) is found by reading that playlist again, so either half can take over from the other.
//!
//! What must stay true:
//! - **Links stay the same from one refresh to the next**, per viewer and network: players match the
//!   entries of two playlists by them.
//! - **An app names only what the master listed** (live_channel.rs `allowed`), and the name is in the
//!   token, not in the link: it can hold the provider's host or the account.
//! - **A segment is fetched once for all who watch** (live_segments.rs), and sent when it is whole, as in
//!   Node. A part of one (Range), or one that could not be fetched so, is passed on as it arrives.
//! - What goes to the provider with a segment is the app's User-Agent, Accept and Range, nothing else.
//!
//! As Node does, though it looks odd: a segment's error page is kept and sent as a 200 (players skip
//! one bad segment, and stop at an error). A playlist is the other way round: players ask again after a 5xx,
//! and stop at a playlist that is none, or at a 4xx, which says that their own link is over (`none_twice`).
//!
//! Not as Node: who opens a channel gets the master that the first look brought. Node asks for it twice, and
//! where it is a redirect to an address of its own each time, that is a second session. A segment answered 429
//! is asked for a second time after a pause (`pause_of`), once for all who wait for it; Node asks at once, and for each.
//!
//! Stalker portals are live_portal.rs, by `answer_portal`.
//!
//! Left to Node: `allowDirectStreams` (apps are sent to the provider then); what
//! stream_relay.rs leaves; a playlist that reads as JSON other than an object.

use crate::api;
use crate::body::Body;
use crate::hapi_bytes::{self, Made, Payload};
use crate::live_channel::{Bad, Channel, Line, read_segment_key, segment_key};
use crate::live_portal::{Portal, PortalCalls};
use crate::live_segments::{Missing, Rest, Segment, Segments, read_segment};
use crate::settings::js_trim;
use crate::stream_events::refusal;
use crate::stream_playlist::{
    AXIOS, Kind, MAX_PLAYLIST, Read, TEXT, TOO_LARGE, Taken, Trouble, ask, has_too_long_names,
    has_too_many_links, links, read, rewrite_tag,
};
use crate::stream_relay::{Answered, CODINGS, Ctx, Lost, PLAYER, Relays, Use, logged};
use crate::stream_tokens::{Entry, Found, ItemType, Meta, Own, RequestLine, Token, network_of};
use crate::time::now_ms;
use crate::upstream::{Failed, Got};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use regex::Regex;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use url::Url;

/// A channel nobody asked for this long is forgotten.
pub const KEEP: Duration = Duration::from_secs(600);
/// How long a channel that Node reads better is left to it.
pub const LEFT_FOR: Duration = Duration::from_secs(600);
/// Channels held before the old ones are looked for.
pub const MANY: usize = 64;
/// A segment larger than this is passed on, not held.
pub const MAX_SEGMENT: usize = 64 * 1024 * 1024;
pub const PLAYLIST: &str = "application/vnd.apple.mpegurl";
/// A segment's link always leads to the same bytes.
pub const SEGMENT_CACHE: &str = "public, max-age=30";

static URI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"URI="([^"]+)""#).expect("URI attribute"));

pub fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a request is for one of the two routes; `Live::answer` may still leave it.
pub fn is_asked(method: &Method, path: &str) -> bool {
    (*method == Method::GET || *method == Method::HEAD)
        && (path == "/live.m3u8" || path.starts_with("/player/"))
}

/// A channel, and one reader of its master at a time.
#[derive(Default)]
struct Slot {
    filling: tokio::sync::Mutex<()>,
    held: Mutex<Option<(Channel, Instant)>>,
    /// How often reading the master failed, and how last.
    failed: Mutex<(u64, Option<Wrong>)>,
    /// Since when it is Node's, and whether that is sure: one answer that is not HTTP may be an
    /// accident, two in a row are not. Only this channel: the provider's others go on here.
    left: Mutex<Option<(Instant, bool)>>,
}

impl Slot {
    fn is_known(&self) -> bool {
        let held = locked(&self.held);
        held.as_ref()
            .is_some_and(|(_, since)| since.elapsed() < KEEP)
    }

    /// What `look` finds in the channel. None: it is not known.
    fn with<T>(&self, look: impl FnOnce(&mut Channel) -> T) -> Option<T> {
        locked(&self.held)
            .as_mut()
            .map(|(channel, _)| look(channel))
    }

    fn is_left(&self) -> bool {
        locked(&self.left).is_some_and(|(since, is_sure)| is_sure && since.elapsed() < LEFT_FOR)
    }

    /// Remembers that the channel is Node's, unless that passes by itself or is about its host.
    fn leave(&self, why: &str) {
        // Without Node nobody else has the channel: the next request tries again.
        if crate::rust_switch::is_on() || matches!(why, "busy" | "address" | "tls") {
            return;
        }
        let mut left = locked(&self.left);
        let is_second = left.is_some_and(|(since, _)| since.elapsed() < LEFT_FOR);
        *left = Some((Instant::now(), why != "http" || is_second));
    }

    fn reads_well(&self) {
        let mut left = locked(&self.left);
        if left.is_some_and(|(_, is_sure)| !is_sure) {
            *left = None;
        }
    }

    fn used(&self) {
        if let Some((_, since)) = locked(&self.held).as_mut() {
            *since = Instant::now();
        }
    }
}

#[derive(Default)]
pub struct Live {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    segments: Arc<Segments>,
    portal: Portal,
}

/// Why there is no playlist, or no segment.
#[derive(Clone)]
enum Wrong {
    /// Left to Node.
    Node(&'static str),
    /// The provider's status, answered as it is.
    Upstream(u16),
    /// The same from the first look at the channel, which Node throws, and so logs.
    First(u16),
    /// `Request failed with status code 429`, after the last try.
    TooMany,
    /// Everything else, with its reason for the log.
    Failed(String),
}

impl From<Bad> for Wrong {
    fn from(bad: Bad) -> Self {
        match bad {
            Bad::Address => Wrong::Failed("ERR_INVALID_URL Invalid URL".into()),
            Bad::Number => Wrong::Node("number"),
            Bad::Large => Wrong::Failed(TOO_LARGE.into()),
        }
    }
}

/// A playlist as axios gives it.
struct Text {
    status: StatusCode,
    text: String,
    /// After redirects.
    from: Url,
}

impl Text {
    fn is_usable(&self) -> bool {
        self.status.is_success() && !self.text.is_empty()
    }

    fn is_playlist(&self) -> bool {
        self.status.is_success() && js_trim(&self.text).starts_with("#EXTM3U")
    }
}

/// axios reads an answer as JSON when it can. None: Node knows what the text becomes.
fn as_axios_reads(text: String) -> Option<String> {
    let start = text.trim_start_matches([' ', '\t', '\n', '\r']);
    let may_be = start.starts_with(|c: char| c.is_ascii_digit() || "{[\"-tfn".contains(c));
    if !may_be {
        return Some(text);
    }
    match serde_json::from_str::<serde_json::Value>(&text) {
        Err(_) => Some(text),
        Ok(serde_json::Value::Object(_)) => Some("[object Object]".into()),
        Ok(_) => None,
    }
}

/// One request, from its token on.
struct Play<'a> {
    relays: &'a Relays,
    ctx: &'a Ctx<'a>,
    token: Token,
    entry: Arc<Entry>,
    /// The channel's command, and as an address.
    cmd: &'a str,
    master: Url,
    started: Instant,
}

/// `play`, `subpath` and what else decides about /live.m3u8. None: one is given twice.
fn asked_for(query: Option<&str>) -> Option<(bool, Option<String>)> {
    let (mut play, mut subpath) = (None, None);
    for (name, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
        let slot = match &*name {
            "play" => &mut play,
            "subpath" => &mut subpath,
            _ => continue,
        };
        if slot.replace(value.into_owned()).is_some() {
            return None;
        }
    }
    Some((play.as_deref() == Some("1"), subpath))
}

/// What a request's token stands for.
pub enum Checked {
    Entry(Token, Arc<Entry>),
    /// A token that is over, or another network's: the answer.
    Refused(Box<Answered>),
}

/// What both kinds of provider look at first, or why the request is left to Node.
pub async fn checked(
    relays: &Relays,
    ctx: &Ctx<'_>,
    direct_streams: bool,
    started: Instant,
) -> Result<Checked, &'static str> {
    if direct_streams {
        return Err("direct_streams");
    }
    relays.takes(ctx)?;
    let line = RequestLine {
        method: ctx.request.method,
        path: ctx.path,
        query: ctx.query,
    };
    let token = line.token().ok_or("token")?;
    let refused = match ctx.tokens.resolve(&token, ctx.ip, now_ms()) {
        Found::Entry(entry) => return Ok(Checked::Entry(token, entry)),
        Found::Unknown => return Err("token"),
        refused => refused,
    };
    let response = if ctx.path == "/live.m3u8" {
        let json = r#"{"error":"Unauthorized"}"#.to_string();
        api::answer(&ctx.request, ctx.stamp, StatusCode::UNAUTHORIZED, json)
    } else {
        said(ctx, StatusCode::FORBIDDEN, "Invalid or expired token").await?
    };
    Ok(Checked::Refused(Box::new(Answered {
        response: logged(ctx, started, response),
        event: refusal(&refused, ctx.path, ctx.ip, ctx.agent),
    })))
}

impl Live {
    /// `answer` for a Stalker portal, whose links `node` makes.
    pub async fn answer_portal<N: PortalCalls>(
        &self,
        relays: &Arc<Relays>,
        ctx: &Ctx<'_>,
        direct_streams: bool,
        node: &N,
    ) -> Result<Answered, &'static str> {
        let portal = &self.portal;
        portal
            .answer(relays, ctx, direct_streams, &self.segments, node)
            .await
    }

    /// The answer to a request `is_asked` knows, or why it is left to Node. `direct_streams`: the
    /// setting `allowDirectStreams`. `ctx.stamp` is None: these are no /api routes.
    pub async fn answer(
        &self,
        relays: &Relays,
        ctx: &Ctx<'_>,
        direct_streams: bool,
    ) -> Result<Answered, &'static str> {
        let started = Instant::now();
        if !ctx.direct_links {
            return Err("portal");
        }
        let is_segment = ctx.path != "/live.m3u8";
        let (plays, subpath) = asked_for(ctx.query).ok_or("shape")?;
        let (token, entry) = match checked(relays, ctx, direct_streams, started).await? {
            Checked::Entry(token, entry) => (token, entry),
            Checked::Refused(answered) => return Ok(*answered),
        };
        let resource = entry.resource.clone();
        let (cmd, segment) = if is_segment {
            let (cmd, seq, list) = read_segment_key(&resource).ok_or("segment")?;
            (cmd, Some((seq, list)))
        } else {
            (&*resource, None)
        };
        let play = Play {
            relays,
            ctx,
            token,
            master: relays.address_of(cmd, |_| Use::Live)?,
            cmd,
            entry,
            started,
        };
        if locked(&self.slots).get(cmd).is_some_and(|s| s.is_left()) {
            return Err("odd_channel");
        }
        ctx.events.touch("live", ctx.ip, cmd, &play.entry);
        let answered = match segment {
            Some((seq, list)) => self.segment(&play, seq, list).await,
            None => {
                let variant = play.entry.own.variant.clone();
                let asked = variant.as_deref().or(subpath.as_deref());
                self.playlist(&play, plays, asked).await
            }
        };
        Ok(Answered {
            response: answered?,
            event: None,
        })
    }

    fn slot(&self, cmd: &str) -> Arc<Slot> {
        let mut slots = locked(&self.slots);
        if let Some(slot) = slots.get(cmd) {
            return slot.clone();
        }
        if slots.len() >= MANY {
            slots
                .retain(|_, slot| Arc::strong_count(slot) > 1 || slot.is_known() || slot.is_left());
        }
        let slot: Arc<Slot> = Arc::default();
        slots.insert(cmd.to_string(), slot.clone());
        slot
    }

    /// populateCache, for one request at a time. Its failure is that of all who waited for it. Some: the
    /// master, for the one who read it.
    async fn fill(&self, play: &Play<'_>, slot: &Slot) -> Result<Option<Text>, Wrong> {
        let before = locked(&slot.failed).0;
        let _one = slot.filling.lock().await;
        if slot.is_known() {
            return Ok(None);
        }
        let (count, last) = locked(&slot.failed).clone();
        if let Some(wrong) = last.filter(|_| count != before) {
            return Err(wrong);
        }
        let filled = self.read_master(play, slot).await;
        if let Err(wrong) = &filled {
            if let Wrong::Node(why) = wrong {
                slot.leave(why);
            }
            *locked(&slot.failed) = (count + 1, Some(wrong.clone()));
        }
        filled.map(Some)
    }

    async fn read_master(&self, play: &Play<'_>, slot: &Slot) -> Result<Text, Wrong> {
        let master = play.fetch(&play.master).await?;
        if master.status.as_u16() >= 400 {
            return Err(Wrong::First(master.status.as_u16()));
        }
        let channel = Channel::new(&master.text, &master.from)?;
        *locked(&slot.held) = Some((channel, Instant::now()));
        Ok(master)
    }

    async fn playlist(
        &self,
        play: &Play<'_>,
        plays: bool,
        asked: Option<&str>,
    ) -> Result<Response<Body>, &'static str> {
        let (ctx, entry) = (play.ctx, &play.entry);
        let (status, message) = match self.text_of(play, plays, asked).await {
            Ok(text) => {
                let mut headers = HeaderMap::new();
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(PLAYLIST));
                let made = Made {
                    status: StatusCode::OK,
                    fixed: false,
                    headers,
                    payload: Payload::Bytes(text.into()),
                };
                let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
                if entry.meta.item_type == Some(ItemType::Live) {
                    ctx.events.succeeded(&play.token, entry, now_ms());
                }
                return Ok(play.logged(response));
            }
            Err(Wrong::Node(why)) => return Err(why),
            Err(Wrong::Upstream(status)) => (status, format!("Upstream Error {status}")),
            Err(Wrong::First(status)) => {
                let message = format!("Upstream Error {status}");
                play.say(&format!("Error generating playlist: {message}"));
                (status, message)
            }
            Err(Wrong::TooMany) => {
                play.say("Error generating playlist: HTTP 429");
                (500, "Failed to generate URL".into())
            }
            Err(Wrong::Failed(reason)) => {
                play.say(&format!("Error generating playlist: {reason}"));
                (500, "Failed to generate URL".into())
            }
        };
        let answered = StatusCode::from_u16(status).map_err(|_| "status")?;
        if matches!(
            answered,
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED | StatusCode::RESET_CONTENT
        ) {
            return Err("status");
        }
        if status >= 400 {
            let token = &play.token;
            ctx.events
                .failed(token, entry, Some(status), &message, None, now_ms());
        } else if entry.meta.item_type == Some(ItemType::Live) {
            ctx.events.succeeded(&play.token, entry, now_ms());
        }
        let json = format!("{{\"error\":\"{message}\"}}");
        let response = api::answer(&ctx.request, ctx.stamp, answered, json);
        Ok(play.logged(response))
    }

    /// LiveStreamService.getPlaylist: the playlist with its links.
    async fn text_of(
        &self,
        play: &Play<'_>,
        plays: bool,
        asked: Option<&str>,
    ) -> Result<String, Wrong> {
        let slot = self.slot(play.cmd);
        let master = if slot.is_known() {
            None
        } else {
            self.fill(play, &slot).await?
        };
        let text = self.read_text(play, &slot, plays, asked, master).await;
        match &text {
            Ok(_) => slot.reads_well(),
            Err(Wrong::Node(why)) => slot.leave(why),
            Err(_) => {}
        }
        text
    }

    /// The same for a channel that is known. `master`: it was read a moment ago.
    async fn read_text(
        &self,
        play: &Play<'_>,
        slot: &Slot,
        plays: bool,
        asked: Option<&str>,
        master: Option<Text>,
    ) -> Result<String, Wrong> {
        const GONE: &str = "the channel is gone";
        let gone = || Wrong::Failed(GONE.into());
        let name = slot.with(|c| c.allowed(asked).map(String::from));
        let name = name.ok_or_else(gone)?.filter(|n| plays && !n.is_empty());
        let Some(name) = name else {
            let is_own = slot.with(|c| c.is_own_playlist()).unwrap_or(false);
            let is_known_own = is_own && master.is_none();
            let mut got = match master {
                Some(master) => master,
                None => play.fetch(&play.master).await?,
            };
            if is_known_own {
                // As for a variant: a page's lines would take the place of the segments.
                if !got.is_playlist() {
                    got = play.fetch(&play.master).await?;
                    if !got.is_playlist() {
                        return Err(play.none_twice(got.status));
                    }
                    slot.with(|c| c.moved(&got.from));
                }
            } else if matches!(got.status.as_u16(), 301 | 302 | 403) {
                got = play.fetch(&play.master).await?;
                slot.with(|c| c.moved(&got.from));
            }
            if !got.status.is_success() {
                return Err(Wrong::Upstream(got.status.as_u16()));
            }
            let lines = slot.with(|c| {
                c.offer(crate::live_channel::variants_in(&got.text));
                c.keep("", &got.text, &got.from)
            });
            let text = play.master_with_links(&lines.ok_or_else(gone)??, &got.from)?;
            slot.used();
            return Ok(text);
        };
        let address = slot.with(|c| c.address_of(&name)).ok_or_else(gone)?;
        let mut got = play.fetch(&address.ok_or(Bad::Address)?).await?;
        if !got.is_playlist() {
            let master = play.fetch(&play.master).await?;
            if !master.is_usable() {
                return Err(play.none_twice(master.status));
            }
            let address = slot.with(|c| c.renewed(&name, &master.text, &master.from));
            let address = address.ok_or_else(gone)?.ok_or(Bad::Address)?;
            got = play.fetch(&address).await?;
            // The lines of another page would take the place of the real segments.
            if !got.is_playlist() {
                return Err(play.none_twice(got.status));
            }
        }
        // Under the name the app was given, not the one it leads to now: its links stay the same.
        let kept = slot.with(|c| {
            let list = c.list_of(Some(&name));
            let lines = c.keep(&list, &got.text, &got.from);
            lines.map(|lines| (list, lines))
        });
        let (list, lines) = kept.ok_or_else(gone)??;
        let text = play.media_with_links(&list, &lines, &got.from)?;
        slot.used();
        Ok(text)
    }

    /// Where a segment is, and the list it is in; its playlist is read again when it is not known.
    async fn place_of(
        &self,
        play: &Play<'_>,
        seq: u64,
        list: Option<&str>,
    ) -> Result<(String, String), Wrong> {
        let slot = self.slot(play.cmd);
        let find = || {
            let found = slot.is_known().then(|| slot.with(|c| c.segment(seq, list)));
            found.flatten().flatten()
        };
        if let Some(place) = find() {
            return Ok(place);
        }
        if !slot.is_known() {
            self.fill(play, &slot).await?;
            // A channel that is its own playlist: that was all there is to read.
            if let Some(place) = find() {
                return Ok(place);
            }
        }
        let first = slot.with(|c| c.subpath().map(String::from)).flatten();
        let name = list.map(String::from).or(first);
        let plays = name.as_ref().is_some_and(|n| !n.is_empty());
        // Only whether it is Node's to read counts; that it failed shows below.
        if let Err(Wrong::Node(why)) = self.text_of(play, plays, name.as_deref()).await {
            return Err(Wrong::Node(why));
        }
        find().ok_or_else(|| Wrong::Failed("Segment not found".into()))
    }

    async fn segment(
        &self,
        play: &Play<'_>,
        seq: u64,
        list: Option<&str>,
    ) -> Result<Response<Body>, &'static str> {
        let ctx = play.ctx;
        let wrong = match self.place_of(play, seq, list).await {
            Ok((address, list)) => {
                let address = Url::parse(&address).map_err(|_| "address")?;
                match self.send_segment(play, seq, &list, &address).await {
                    Ok(made) => {
                        let status = made.status;
                        let response = hapi_bytes::send(&ctx.request, ctx.stamp, made).await?;
                        if status.as_u16() < 400 {
                            ctx.events.succeeded(&play.token, &play.entry, now_ms());
                        }
                        return Ok(play.logged(response));
                    }
                    Err(wrong) => wrong,
                }
            }
            Err(wrong) => wrong,
        };
        let (status, reason) = match wrong {
            Wrong::Node(why) => return Err(why),
            Wrong::TooMany => (StatusCode::TOO_MANY_REQUESTS, "HTTP 429".into()),
            Wrong::Upstream(status) | Wrong::First(status) => {
                (StatusCode::BAD_GATEWAY, format!("Upstream Error {status}"))
            }
            Wrong::Failed(reason) => (StatusCode::BAD_GATEWAY, reason),
        };
        play.say(&format!("[Player] Xtream Segment fetch error: {reason}"));
        let response = said(ctx, status, "Segment fetch failed").await?;
        Ok(play.logged(response))
    }

    /// The whole segment from the shared ones, else what the provider answers as it arrives.
    async fn send_segment(
        &self,
        play: &Play<'_>,
        seq: u64,
        list: &str,
        address: &Url,
    ) -> Result<Made, Wrong> {
        let (relays, ctx) = (play.relays, play.ctx);
        // Checked again: a playlist may lead anywhere.
        let address = relays.address_of(address.as_str(), |_| Use::Segment);
        let address = &address.map_err(Wrong::Node)?;
        let range = ctx.request.headers.get(header::RANGE);
        let rest = Rest::default();
        if range.is_none_or(HeaderValue::is_empty) {
            let key = segment_key(play.cmd, seq, list);
            let fetch = || play.fetch_segment(address, &self.segments, &rest);
            match self.segments.ask(&key, address.path(), fetch).await {
                Ok(segment) => return Ok(whole(segment)),
                Err(Missing::TooMany) => return Err(Wrong::TooMany),
                Err(Missing::Unshared) => {}
            }
        }
        let rest = rest.into_inner().unwrap_or_else(PoisonError::into_inner);
        let got = if let Some(got) = rest {
            *got
        } else {
            let headers = play.segment_headers();
            let asked = relays.follow(ctx, Method::GET, address, &headers, ctx.limit());
            match tokio::time::timeout(ctx.limit(), asked).await {
                Ok(Ok((got, _))) => got,
                Ok(Err(lost)) => {
                    if let Some(why) = lost.for_node() {
                        relays.leave_host(address, Use::Segment, why);
                    }
                    return Err(play.lost(lost));
                }
                Err(_) => return Err(play.lost(Lost::Failed(Failed::Timeout("first byte")))),
            }
        };
        let status = got.status;
        relays.count_live(
            status != StatusCode::TOO_MANY_REQUESTS,
            Some(status.as_u16()),
        );
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(Wrong::TooMany);
        }
        let made = relays.pass_on(address, Use::Segment, got, None);
        let mut made = made.map_err(Wrong::Node)?;
        for name in [
            header::ACCESS_CONTROL_ALLOW_METHODS,
            header::ACCESS_CONTROL_ALLOW_HEADERS,
        ] {
            made.headers.remove(name);
        }
        // A failure is not the segment.
        let is_segment = status.as_u16() < 400;
        let cache = if is_segment {
            SEGMENT_CACHE
        } else {
            "no-store"
        };
        let cache = HeaderValue::from_static(cache);
        made.headers.insert(header::CACHE_CONTROL, cache);
        Ok(made)
    }
}

/// How many times `Relays::pace` (a second) to wait after a 429: what the provider says, when that is short enough
/// for a viewer to wait for.
fn pause_of(headers: &HeaderMap) -> u32 {
    let said = headers.get(header::RETRY_AFTER);
    let said = said.and_then(|v| v.to_str().ok()?.trim().parse::<u32>().ok());
    said.filter(|seconds| (1..=3).contains(seconds))
        .unwrap_or(1)
}

/// A shared segment. As a stream, so that it is never compressed (hapi_bytes.rs).
fn whole(segment: Segment) -> Made {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_LENGTH, segment.bytes.len().into());
    headers.insert(header::CONTENT_TYPE, segment.content_type);
    let cache = HeaderValue::from_static(SEGMENT_CACHE);
    headers.insert(header::CACHE_CONTROL, cache);
    let body = Full::new(segment.bytes).map_err(|never| match never {});
    Made {
        status: StatusCode::OK,
        fixed: true,
        headers,
        payload: Payload::Stream(body.boxed_unsync()),
    }
}

/// A short text answer: hapi's type for one is HTML.
pub async fn said(
    ctx: &Ctx<'_>,
    status: StatusCode,
    text: &'static str,
) -> Result<Response<Body>, &'static str> {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    let made = Made {
        status,
        fixed: true,
        headers,
        payload: Payload::Bytes(Bytes::from_static(text.as_bytes())),
    };
    hapi_bytes::send(&ctx.request, ctx.stamp, made).await
}

impl Play<'_> {
    fn say(&self, line: &str) {
        self.ctx.access_log.line(line.to_string());
    }

    fn logged(&self, response: Response<Body>) -> Response<Body> {
        logged(self.ctx, self.started, response)
    }

    /// Leaves the request to Node. TLS is about the host, so its other channels go too; the rest is
    /// remembered for this channel (`Slot::leave`).
    fn for_node(&self, why: &'static str) -> Wrong {
        if why == "tls" {
            self.relays.leave_host(&self.master, Use::Live, why);
        }
        Wrong::Node(why)
    }

    /// A playlist of segments that is none, twice. The provider's 5xx is passed on; its 4xx is not about the
    /// app's link.
    fn none_twice(&self, status: StatusCode) -> Wrong {
        if status.is_server_error() {
            return Wrong::Upstream(status.as_u16());
        }
        let status = status.as_u16();
        self.say(&format!(
            "Error generating playlist: HTTP {status}, and no playlist"
        ));
        Wrong::Upstream(502)
    }

    /// A request that got no answer.
    fn lost(&self, lost: Lost) -> Wrong {
        if let Some(why) = lost.for_node() {
            return Wrong::Node(why);
        }
        self.relays.count_live(false, None);
        Wrong::Failed(lost.to_string())
    }

    /// trackedGet for a playlist. One that Node must read leaves the whole channel to it: the playlists
    /// of a channel belong together.
    async fn fetch(&self, url: &Url) -> Result<Text, Wrong> {
        let (relays, ctx) = (self.relays, self.ctx);
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static(TEXT));
        headers.insert(header::USER_AGENT, HeaderValue::from_static(PLAYER));
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(CODINGS));
        let limit = ctx.limit();
        let (got, from) = match ask(relays, ctx, url, Method::GET, &headers, limit).await {
            Ok(found) => found,
            Err(Trouble::Node(why)) => return Err(self.for_node(why)),
            Err(Trouble::TooMany) => {
                relays.count_live(false, Some(429));
                return Err(Wrong::TooMany);
            }
            Err(Trouble::Lost(lost)) => return Err(self.lost(lost)),
        };
        let status = got.status;
        let bytes = match read(got, MAX_PLAYLIST).await {
            Read::Whole(bytes) => bytes,
            Read::Cut => {
                relays.count_live(false, Some(status.as_u16()));
                return Err(Wrong::Failed(format!("HTTP {}", status.as_u16())));
            }
            // An error is known by its status alone.
            Read::Node(_) | Read::Large if status.as_u16() >= 400 => Vec::new(),
            // A stream without an end, not a playlist: Node would hold all of it.
            Read::Large => {
                relays.count_live(false, Some(status.as_u16()));
                return Err(Wrong::Failed(TOO_LARGE.into()));
            }
            Read::Node(why) => return Err(Wrong::Node(why)),
        };
        let text = String::from_utf8_lossy(&bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
        let is_read = !status.is_success() || !has_too_many_links(&text, &from);
        relays.count_live(is_read, Some(status.as_u16()));
        if !is_read {
            return Err(Wrong::Failed(TOO_LARGE.into()));
        }
        let text = as_axios_reads(text).ok_or(Wrong::Node("json"))?;
        Ok(Text { status, text, from })
    }

    fn segment_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static(TEXT));
        headers.insert(header::USER_AGENT, HeaderValue::from_static(AXIOS));
        for name in [header::USER_AGENT, header::ACCEPT, header::RANGE] {
            self.copy(&mut headers, name);
        }
        let as_they_are = HeaderValue::from_static("identity");
        headers.insert(header::ACCEPT_ENCODING, as_they_are);
        headers
    }

    /// The app's own header, when it sent one.
    fn copy(&self, headers: &mut HeaderMap, name: HeaderName) {
        if let Some(value) = self.ctx.request.headers.get(&name)
            && !value.is_empty()
        {
            headers.insert(name, value.clone());
        }
    }

    /// The provider's answer for a segment. None: there was none, which is counted.
    async fn open_segment(&self, address: &Url) -> Option<Got> {
        let (relays, ctx) = (self.relays, self.ctx);
        let headers = self.segment_headers();
        let asked = relays.follow(ctx, Method::GET, address, &headers, ctx.limit());
        if let Ok(Ok((got, _))) = tokio::time::timeout(ctx.limit(), asked).await {
            return Some(got);
        }
        relays.count_live(false, None);
        None
    }

    /// fetchSegmentBuffer: the segment whole, whatever its status but 429: then it is asked for once more after
    /// a pause. Unshared: it is tried again as a stream, unless its answer is in `rest`, which is counted when it
    /// is passed on. TooMany: 429, and the second try failed too.
    async fn fetch_segment(
        &self,
        address: &Url,
        segments: &Segments,
        rest: &Rest,
    ) -> Result<Segment, Missing> {
        let relays = self.relays;
        let mut room = segments.room().await.ok_or(Missing::Unshared)?;
        let got = self.open_segment(address).await;
        let mut got = got.ok_or(Missing::Unshared)?;
        let is_second = got.status == StatusCode::TOO_MANY_REQUESTS;
        if is_second {
            relays.count_live(false, Some(429));
            let pause = relays.pace * pause_of(&got.headers);
            // Other channels' segments may need the room meanwhile.
            drop(got);
            drop(room);
            tokio::time::sleep(pause).await;
            room = segments.room().await.ok_or(Missing::TooMany)?;
            let again = self.open_segment(address).await;
            got = again.ok_or(Missing::TooMany)?;
            if got.status == StatusCode::TOO_MANY_REQUESTS {
                relays.count_live(false, Some(429));
                return Err(Missing::TooMany);
            }
        }
        let status = got.status.as_u16();
        let length = got.headers.get(header::CONTENT_LENGTH);
        let length = length.and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
        // One too large, or without room now, is asked for again and passed on.
        let most = if length.is_some_and(|n| n > MAX_SEGMENT) {
            None
        } else {
            room.fit(length).await
        };
        let Some(most) = most else {
            if is_second {
                // The viewer whose request this is gets this answer, not a third request; others who wait ask for
                // their own.
                *locked(rest) = Some(Box::new(got));
                return Err(Missing::Unshared);
            }
            relays.count_live(true, Some(status));
            return Err(Missing::Unshared);
        };
        let kind = got.headers.get(header::CONTENT_TYPE).cloned();
        let bytes = match read_segment(got, length, most).await {
            Taken::Whole(bytes) => bytes,
            Taken::Large(mut got) => {
                got.body.hold(room);
                *locked(rest) = Some(got);
                return Err(Missing::Unshared);
            }
            Taken::Cut => {
                relays.count_live(false, Some(status));
                return Err(if is_second {
                    Missing::TooMany
                } else {
                    Missing::Unshared
                });
            }
        };
        relays.count_live(true, Some(status));
        Ok(Segment::new(bytes, kind))
    }

    /// A link that stays the same for this viewer and network.
    fn token_for(&self, resource: &str, variant: Option<&str>, meta: &Arc<Meta>) -> String {
        let own = Own {
            variant: variant.map(Arc::from),
            network: network_of(self.ctx.ip),
            ..Own::default()
        };
        let user = &self.entry.user;
        let tokens = self.ctx.tokens;
        tokens
            .mint_or_reuse(resource, user, None, meta, own, now_ms())
            .hex()
    }

    fn segment_link(&self, seq: u64, list: &str, meta: &Arc<Meta>) -> String {
        let key = segment_key(self.cmd, seq, list);
        format!("/player/{}.ts", self.token_for(&key, None, meta))
    }

    /// The link to one of the master's playlists.
    fn variant_link(&self, name: &str, meta: &Arc<Meta>) -> String {
        let token = self.token_for(self.cmd, Some(js_trim(name)), meta);
        format!("/live.m3u8?t={token}&play=1")
    }

    /// The channel's own playlist: a master, or the segments themselves.
    fn master_with_links(&self, lines: &[Line<'_>], from: &Url) -> Result<String, Bad> {
        self.check_names("", lines)?;
        // Nothing is said about the channel in these links: only the first one is counted.
        let meta: Arc<Meta> = Arc::default();
        let mut link = links(
            self.ctx.tokens,
            &self.entry,
            meta.clone(),
            self.ctx.ip,
            true,
        );
        let lines = lines.iter().map(|(line, seq)| {
            if let Some(seq) = seq {
                self.segment_link(*seq, "", &meta)
            } else if js_trim(line).is_empty() {
                (*line).to_string()
            } else if line.starts_with("#EXT-X-MEDIA:") {
                let uri = |found: &regex::Captures<'_>| {
                    format!("URI=\"{}\"", self.variant_link(&found[1], &meta))
                };
                URI.replace(line, uri).into_owned()
            } else if line.starts_with('#') {
                rewrite_tag(line, from, &mut link).into_owned()
            } else {
                self.variant_link(line, &meta)
            }
        });
        Ok(lines.collect::<Vec<_>>().join("\n"))
    }

    /// Before the first link is made: each keeps the channel's address, and a segment's its playlist's name.
    fn check_names(&self, list: &str, lines: &[Line<'_>]) -> Result<(), Bad> {
        let name = self.cmd.len() + list.len();
        if has_too_long_names(lines.iter().map(|(line, _)| *line), name) {
            return Err(Bad::Large);
        }
        Ok(())
    }

    /// A playlist of segments, kept under `list`.
    fn media_with_links(&self, list: &str, lines: &[Line<'_>], from: &Url) -> Result<String, Bad> {
        self.check_names(list, lines)?;
        let meta: Arc<Meta> = Arc::default();
        let mut link = links(
            self.ctx.tokens,
            &self.entry,
            meta.clone(),
            self.ctx.ip,
            true,
        );
        let mut out = Vec::with_capacity(lines.len());
        for (line, seq) in lines {
            out.push(if let Some(seq) = seq {
                self.segment_link(*seq, list, &meta)
            } else if js_trim(line).is_empty() {
                (*line).to_string()
            } else if line.starts_with('#') {
                rewrite_tag(line, from, &mut link).into_owned()
            } else {
                let address = from.join(js_trim(line)).map_err(|_| Bad::Address)?;
                link(address.as_str(), Kind::Playlist)
            });
        }
        Ok(out.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access_log::AccessLog;
    use crate::stream_events::StreamEvents;
    use crate::stream_tokens::{Part, StreamTokens};
    use portalcast_base::testing::side_by_side;
    use portalcast_net::testing::{follow_events, lines_of, log_of, set_up, sha1, words};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    fn recorded() -> Value {
        let file = portalcast_base::testing::cases().join("live.json");
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    /// The scenario's own tokens, as Node hands them over, by name.
    fn made(head: &Value, tokens: &StreamTokens) -> HashMap<String, String> {
        let mut ids = HashMap::new();
        for (at, (name, about)) in head["tokens"].as_object().unwrap().iter().enumerate() {
            let id = format!("{:032x}", at + 1);
            let mut entry = if about["plain"] == true {
                json!({})
            } else {
                head["meta"].clone()
            };
            let resource = about["resource"].as_str().or(head["cmd"].as_str());
            let seen = if about["how"] == "ended" { 0 } else { now_ms() };
            entry["id"] = id.clone().into();
            entry["resource"] = resource.unwrap().into();
            entry["userLabel"] = head["user"].clone();
            entry["createdAt"] = seen.into();
            entry["lastSeen"] = seen.into();
            if about["variant"].is_string() {
                entry["variant"] = about["variant"].clone();
            }
            if about["how"] == "foreign" {
                entry["firstIp"] = "203.0.113.77".into();
            }
            let answer = tokens
                .put(&json!({ "tokens": [entry], "seen": {} }))
                .unwrap();
            assert_eq!(answer["refused"], json!([]));
            ids.insert(name.clone(), id);
        }
        ids
    }

    /// `{name}` and `LINK<n>` as the links of this run.
    fn filled(url: &str, ids: &HashMap<String, String>, links: &[String]) -> String {
        let mut out = url.to_string();
        for (name, id) in ids {
            out = out.replace(&format!("{{{name}}}"), id);
        }
        // The longest numbers first: LINK1 is the start of LINK13.
        for (at, link) in links.iter().enumerate().rev() {
            out = out.replace(&format!("LINK{at}"), link);
        }
        out
    }

    /// The text with its links numbered, and what the new ones stand for.
    fn numbered(
        text: &str,
        links: &mut Vec<String>,
        tokens: &StreamTokens,
    ) -> (String, Vec<Value>) {
        static LINK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(\?t=|/player/)([0-9a-f]{32})").unwrap());
        let mut new = Vec::new();
        let text = LINK.replace_all(text, |found: &regex::Captures<'_>| {
            let id = &found[2];
            let at = links.iter().position(|l| l == id).unwrap_or_else(|| {
                let token = Token::parse(id).unwrap();
                let Found::Entry(entry) = tokens.resolve(&token, "127.0.0.1", now_ms()) else {
                    panic!("a link to nothing");
                };
                new.push(json!({
                    "resource": &*entry.resource, "user": &*entry.user, "label": entry.meta.label.as_deref(),
                    "part": entry.own.part.map(Part::as_str), "variant": entry.own.variant.as_deref(),
                    "brief": entry.own.brief, "stable": entry.stable, "network": entry.own.network.as_deref(),
                }));
                links.push(id.to_string());
                links.len() - 1
            });
            format!("{}LINK{at}", &found[1])
        });
        (text.into_owned(), new)
    }

    fn wanted_link(link: &Value) -> Value {
        json!({
            "resource": link["resource"], "user": link["userLabel"], "label": link["label"],
            "part": link["part"], "variant": link["variant"], "brief": link["brief"] == true,
            "stable": link["stable"] == true, "network": link["network"],
        })
    }

    /// Every channel's requests in turn: what was asked of the provider, the status, headers and bytes,
    /// the links (the same ones again where Node gives the same again), what is counted, and the log.
    /// Node reads a new channel's master twice in a row; here it is read once.
    #[test]
    fn channels_are_answered_as_node_answers_them() {
        let all = recorded();
        let (mut answered, mut left) = (0, 0);
        for part in side_by_side(PARTS, |part| replay_part(&all, part)) {
            answered += part.0;
            left += part.1;
        }
        assert!(answered >= 100, "{answered} answered");
        assert_eq!(left, 12, "left to Node");
    }

    /// The scenarios know nothing of each other, and most of their time is waiting.
    const PARTS: usize = 6;

    /// How many were answered, and left to Node.
    async fn replay_part(all: &Value, part: usize) -> (usize, usize) {
        let (mut answered, mut left) = (0, 0);
        let scenarios = all["scenarios"].as_array().unwrap().iter();
        for scenario in scenarios.skip(part).step_by(PARTS) {
            let head = &scenario["head"];
            let about = head["name"].as_str().unwrap();
            let setup = set_up(all, head).await;
            let live = Live::default();
            let tokens = StreamTokens::default();
            let ids = made(head, &tokens);
            let mut links = Vec::new();
            let events: Arc<StreamEvents> = Arc::default();
            crate::stream_events::away_from_a_new_count().await;
            let (teller, mut told) = follow_events(&events);
            let mut pages = head["pages"].clone();
            for step in scenario["steps"].as_array().unwrap() {
                let name = format!("{about}: {}", step["name"]);
                for (key, page) in step["pages"].as_object().into_iter().flatten() {
                    pages[key] = page.clone();
                }
                *setup.provider.pages.lock().unwrap() = pages.clone();
                setup.provider.asked.lock().unwrap().clear();
                let _ = setup.relays.outbound();
                let url = filled(step["url"].as_str().unwrap(), &ids, &links);
                let (path, query) = match url.split_once('?') {
                    Some((path, query)) => (path, Some(query)),
                    None => (&*url, None),
                };
                let method: Method = step["method"].as_str().unwrap_or("GET").parse().unwrap();
                let mut headers = HeaderMap::new();
                for (key, value) in step["headers"].as_object().into_iter().flatten() {
                    let key = HeaderName::from_bytes(key.as_bytes()).unwrap();
                    headers.insert(key, value.as_str().unwrap().parse().unwrap());
                }
                let access_log: Arc<AccessLog> = Arc::default();
                let ctx = Ctx {
                    request: api::Asked {
                        method: &method,
                        headers: &headers,
                        secure: false,
                    },
                    path,
                    query,
                    ip: "127.0.0.1",
                    agent: None,
                    stamp: None,
                    facts: &setup.facts,
                    direct_links: true,
                    home_network: true,
                    retries: 3,
                    timeout: Duration::from_secs(5),
                    tokens: &tokens,
                    events: &events,
                    access_log: &access_log,
                };
                assert!(is_asked(&method, path));
                let got = live.answer(&setup.relays, &ctx, false).await;
                if step["left"] == true {
                    assert!(got.is_err(), "{name}: not left to Node");
                    assert!(lines_of(&access_log).await.is_empty(), "{name}: logged");
                    left += 1;
                    continue;
                }
                let got = got.unwrap_or_else(|why| panic!("{name}: left to Node, {why}"));
                let want = &step["answer"];
                let status = u64::from(got.response.status().as_u16());
                assert_eq!(status, want["status"], "{name}");
                let headers: BTreeMap<String, String> = got
                    .response
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
                    .collect();
                let mut wanted = words(&want["headers"]);
                wanted.remove("server"); // the provider's (stream_relay.rs KEPT)
                assert_eq!(headers, wanted, "{name}");
                let event = got.event.map(|e| {
                    let path = e.path.map(|p| {
                        ids.values()
                            .fold(p, |path, id| path.replace(&**id, "TOKEN"))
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
                if method == Method::HEAD {
                    bytes.clear();
                }
                assert_eq!(whole, want["whole"], "{name}: whole");
                assert_eq!(bytes.len() as u64, want["length"], "{name}");
                if let Some(text) = want["text"].as_str() {
                    let got = String::from_utf8(bytes).unwrap();
                    let (got, new) = numbered(&got, &mut links, &tokens);
                    assert_eq!(got, text, "{name}");
                    let wanted = step["links"].as_array().into_iter().flatten();
                    assert_eq!(
                        new,
                        wanted.map(wanted_link).collect::<Vec<_>>(),
                        "{name}: links"
                    );
                } else {
                    assert_eq!(sha1(&bytes), want["sha1"], "{name}");
                }

                let asked = std::mem::take(&mut *setup.provider.asked.lock().unwrap());
                let mut of_node = step["asked"].as_array().unwrap().as_slice();
                let mut metrics = step["metrics"].as_array().unwrap().as_slice();
                let is_first = step["name"] == scenario["steps"][0]["name"];
                let opens = is_first && path == "/live.m3u8";
                if opens && metrics.first().is_some_and(|m| m["ok"] == true) {
                    let first = &of_node[0]["asked"];
                    let again = of_node.iter().skip(1).position(|a| a["asked"] == *first);
                    if let Some(at) = again {
                        let (once, twice) = of_node.split_at(at + 1);
                        assert_eq!(once, &twice[..once.len()], "{name}: read twice");
                        assert_eq!(metrics[0], metrics[1], "{name}: read twice");
                        (of_node, metrics) = (twice, &metrics[1..]);
                    }
                }
                let wanted: Vec<(String, BTreeMap<String, String>)> = of_node
                    .iter()
                    .map(|a| {
                        let mut headers = words(&a["headers"]);
                        headers.remove("connection");
                        // A segment is asked for as it is.
                        if headers["user-agent"] != PLAYER {
                            headers.insert("accept-encoding".into(), "identity".into());
                        }
                        (a["asked"].as_str().unwrap().to_string(), headers)
                    })
                    .collect();
                assert_eq!(asked, wanted, "{name}: what was asked");
                let mut wanted: BTreeMap<(bool, Option<u64>), u64> = BTreeMap::new();
                for m in metrics {
                    let key = (m["ok"] == true, m["status"].as_u64());
                    *wanted.entry(key).or_default() += 1;
                }
                let wanted: Vec<Value> = wanted
                    .into_iter()
                    .map(|((ok, status), n)| json!({ "ok": ok, "status": status, "n": n }))
                    .collect();
                let counts = setup.relays.outbound().unwrap_or_default();
                let counts = counts["live"].as_array().cloned().unwrap_or_default();
                assert_eq!(counts, wanted, "{name}: metrics");

                // Results are told at once, "Now watching" every 2 s.
                let counted = &step["counted"];
                let mut result = Value::Null;
                let is_seen = step["touches"].as_array().is_some_and(|t| !t.is_empty());
                let is_told = !counted.is_null() || (is_first && is_seen);
                let wait = Duration::from_secs(if is_told { 10 } else { 0 });
                while let Ok(Some(message)) = tokio::time::timeout(wait, told.recv()).await {
                    if is_first {
                        assert_eq!(touches_of(&message), step["touches"], "{name}: touches");
                    }
                    result = message["results"][0].clone();
                    if is_first || !result.is_null() {
                        break;
                    }
                }
                assert_eq!(result["ok"], counted["ok"], "{name}: counted");
                assert_eq!(result["status"], counted["status"], "{name}: counted");
                assert_eq!(result["error"], counted["error"], "{name}: counted");

                let lines = lines_of(&access_log).await;
                let secret = lines.iter().any(|l| l.contains("/u/p/"));
                assert!(!secret, "{name}: {lines:?}");
                let short = |lines: Vec<String>| -> Vec<String> {
                    let any = Regex::new("/player/[0-9A-Za-z]+").unwrap();
                    let lines = log_of(&lines).into_iter();
                    let lines = lines.map(|l| any.replace(&l, "/player/TOKEN").into_owned());
                    // The reasons are each side's own words.
                    lines
                        .map(|l| match l.split_once(": ") {
                            Some((what, _)) if !l.contains("-->") => what.to_string(),
                            _ => l,
                        })
                        .collect()
                };
                let wanted = step["log"].as_array().unwrap().iter();
                let wanted = wanted.map(|l| l.as_str().unwrap().into()).collect();
                assert_eq!(short(lines), short(wanted), "{name}: the log");
                answered += 1;
            }
            teller.abort();
        }
        (answered, left)
    }

    fn touches_of(message: &Value) -> Value {
        let touches = message["touches"].as_array().unwrap().iter();
        touches
            .map(|t| {
                json!({
                    "type": t["type"], "ip": t["ip"], "resource": t["resource"], "user": t["user"],
                    "kind": t["meta"]["kind"], "label": t["meta"]["label"], "category": t["meta"]["category"],
                })
            })
            .collect()
    }

    /// Asks for each channel once, all at the same time: the statuses, or why it is Node's.
    async fn asked_at_once(
        live: &Live,
        setup: &portalcast_net::testing::Setup,
        channels: &[&str],
    ) -> Vec<Result<u16, &'static str>> {
        asked_with(live, setup, channels, Some("")).await
    }

    /// The same for the playlist that plays.
    async fn played_at_once(
        live: &Live,
        setup: &portalcast_net::testing::Setup,
        channels: &[&str],
    ) -> Vec<Result<u16, &'static str>> {
        asked_with(live, setup, channels, Some("&play=1")).await
    }

    /// `more`: of the playlist's query. None: these are segments.
    async fn asked_with(
        live: &Live,
        setup: &portalcast_net::testing::Setup,
        resources: &[&str],
        more: Option<&str>,
    ) -> Vec<Result<u16, &'static str>> {
        let (tokens, events) = (StreamTokens::default(), StreamEvents::default());
        let access_log: Arc<AccessLog> = Arc::default();
        let (method, headers) = (Method::GET, HeaderMap::new());
        let urls: Vec<(String, Option<String>)> = resources
            .iter()
            .map(|resource| {
                let (meta, own) = (Arc::default(), Own::default());
                let token = tokens.mint(resource, "v", None, &meta, own, now_ms());
                let id = token.hex();
                match more {
                    Some(more) => ("/live.m3u8".into(), Some(format!("t={id}{more}"))),
                    None => (format!("/player/{id}.ts"), None),
                }
            })
            .collect();
        let ctxs: Vec<Ctx<'_>> = urls
            .iter()
            .map(|(path, query)| Ctx {
                request: api::Asked {
                    method: &method,
                    headers: &headers,
                    secure: false,
                },
                path,
                query: query.as_deref(),
                ip: "127.0.0.1",
                agent: None,
                stamp: None,
                facts: &setup.facts,
                direct_links: true,
                home_network: true,
                retries: 3,
                timeout: Duration::from_secs(5),
                tokens: &tokens,
                events: &events,
                access_log: &access_log,
            })
            .collect();
        // Polled in turn on this thread, so each has started before the first answer comes.
        let mut asks: Vec<_> = ctxs
            .iter()
            .map(|ctx| Box::pin(live.answer(&setup.relays, ctx, false)))
            .collect();
        let mut out: Vec<Option<Result<u16, &'static str>>> = vec![None; asks.len()];
        std::future::poll_fn(|cx| {
            for (ask, out) in asks.iter_mut().zip(&mut out) {
                if out.is_none()
                    && let std::task::Poll::Ready(got) = ask.as_mut().poll(cx)
                {
                    *out = Some(got.map(|a| a.response.status().as_u16()));
                }
            }
            if out.iter().all(Option::is_some) {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        out.into_iter().flatten().collect()
    }

    #[tokio::test]
    async fn one_channel_does_not_move_the_others() {
        let all = recorded();
        let setup = set_up(&all, &all["scenarios"][0]["head"]).await;
        *setup.provider.pages.lock().unwrap() = json!({
            "tv.invalid/ok.m3u8": { "text": "#EXTM3U\na.ts\n" },
            "tv.invalid/dead.m3u8": { "text": "7" },
            "tv.invalid/endless.m3u8": { "n": MAX_PLAYLIST + 1 },
            "tv.invalid/crowded.m3u8": { "text": format!("#EXTM3U\n{}", "a\n".repeat(100_001)) },
        });
        let live = Live::default();
        let channel = |name: &str| format!("http://tv.invalid/{name}.m3u8");
        let (ok, dead, endless) = (channel("ok"), channel("dead"), channel("endless"));
        let first = asked_at_once(&live, &setup, &[&ok, &dead]).await;
        assert_eq!(first, [Ok(200), Err("json")]);
        let film = Url::parse("http://tv.invalid/film.m3u8").unwrap();
        setup.relays.leave_host(&film, Use::Film, "encoding");
        // An endless stream fails here: Node would hold all of it.
        let then = asked_at_once(&live, &setup, &[&ok, &dead, &endless]).await;
        assert_eq!(then, [Ok(200), Err("odd_channel"), Ok(500)]);
        let last = asked_at_once(&live, &setup, &[&endless]).await;
        assert_eq!(last, [Ok(500)], "nor is it left later");
        let crowded = asked_at_once(&live, &setup, &[&channel("crowded")]).await;
        assert_eq!(crowded, [Ok(500)], "more segments than any playlist has");
    }

    /// A provider that fails for a moment: the app gets the error, and the segments it has stay known, of a
    /// variant and of a channel that is its own playlist.
    #[tokio::test]
    async fn an_error_page_is_no_playlist() {
        let all = recorded();
        let setup = set_up(&all, &all["scenarios"][0]["head"]).await;
        let master = json!({ "text": "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n" });
        let pages = |variant: Value| {
            *setup.provider.pages.lock().unwrap() = json!({ "tv.invalid/x": master, "tv.invalid/v.m3u8": variant, "tv.invalid/own": variant });
        };
        let live = Live::default();
        let (cmd, own) = ("http://tv.invalid/x", "http://tv.invalid/own");
        let known = |cmd: &str, list: &str| {
            let place = live.slot(cmd).with(|c| c.segment(50, Some(list)));
            place.flatten().is_some()
        };
        pages(json!({ "text": "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:50\n#EXTINF:4,\na.ts\n" }));
        assert_eq!(played_at_once(&live, &setup, &[cmd]).await, [Ok(200)]);
        assert_eq!(asked_at_once(&live, &setup, &[own]).await, [Ok(200)]);
        assert!(known(cmd, "v.m3u8") && known(own, ""));
        for (page, status) in [
            (json!({ "status": 503, "text": "busy" }), 503),
            (json!({ "status": 403, "text": "no" }), 502),
            (json!({ "status": 404, "text": "gone" }), 502),
            (json!({ "text": "<html>\nbusy\n</html>" }), 502),
            (json!({ "text": "" }), 502),
        ] {
            pages(page.clone());
            let got = played_at_once(&live, &setup, &[cmd]).await;
            assert_eq!(got, [Ok(status)], "{page}");
            setup.provider.asked.lock().unwrap().clear();
            let got = asked_at_once(&live, &setup, &[own]).await;
            assert_eq!(got, [Ok(status)], "{page}");
            assert_eq!(setup.provider.asked.lock().unwrap().len(), 2, "{page}");
            assert!(known(cmd, "v.m3u8") && known(own, ""), "{page}");
        }
    }

    /// The channel's address leads to another session each time it is asked for.
    #[tokio::test]
    async fn a_channel_is_opened_with_one_request() {
        let all = recorded();
        let setup = set_up(&all, &all["scenarios"][0]["head"]).await;
        *setup.provider.pages.lock().unwrap() = json!({ "tv.invalid/x": { "text": "#EXTM3U\n#EXTINF:4,\na.ts\n" }, "tv.invalid/a.ts": { "n": 1000 } });
        let live = Live::default();
        let cmd = "http://tv.invalid/x";
        let asked = || setup.provider.asked.lock().unwrap().len();
        assert_eq!(asked_at_once(&live, &setup, &[cmd]).await, [Ok(200)]);
        assert_eq!(asked(), 1);
        // A refresh is a request of its own.
        assert_eq!(asked_at_once(&live, &setup, &[cmd]).await, [Ok(200)]);
        assert_eq!(asked(), 2);
        // A link from before a restart: the playlist once, and the segment.
        let live = Live::default();
        let segment = segment_key(cmd, 0, "");
        let got = asked_with(&live, &setup, &[&segment], None).await;
        assert_eq!(got, [Ok(200)]);
        assert_eq!(asked(), 4);
    }

    #[test]
    fn a_pause_is_what_the_provider_says_when_that_is_short() {
        for (said, pause) in [
            ("1", 1),
            ("3", 3),
            ("0", 1),
            ("4", 1),
            ("600", 1),
            ("soon", 1),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::RETRY_AFTER, HeaderValue::from_static(said));
            assert_eq!(pause_of(&headers), pause, "{said}");
        }
        assert_eq!(pause_of(&HeaderMap::new()), 1);
    }

    /// A provider that wants fewer requests gets one more, after a pause, for all who watch; what that brings
    /// is everybody's.
    #[tokio::test]
    async fn a_segment_answered_429_is_asked_for_once_more() {
        let all = recorded();
        let mut setup = set_up(&all, &all["scenarios"][0]["head"]).await;
        setup.relays.pace = Duration::from_millis(200);
        let mut pages = json!({
            "tv.invalid/x": { "text": "#EXTM3U\n#EXTINF:4,\na.ts\n" },
            "tv.invalid/a.ts": { "status": 429, "text": "slow", "wait": 100 },
        });
        *setup.provider.pages.lock().unwrap() = pages.clone();
        let live = Live::default();
        let cmd = "http://tv.invalid/x";
        assert_eq!(asked_at_once(&live, &setup, &[cmd]).await, [Ok(200)]);
        let segment = segment_key(cmd, 0, "");
        let asked = || setup.provider.asked.lock().unwrap().len();
        let got = asked_with(&live, &setup, &[&*segment; 4], None).await;
        assert_eq!(got, [Ok(429); 4]);
        assert_eq!(asked(), 3, "the playlist, and the segment twice");
        // The provider has calmed down by the second request.
        pages["tv.invalid/a.ts"] = json!({ "n": 1000 });
        let calms = async {
            while asked() < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            *setup.provider.pages.lock().unwrap() = pages;
        };
        let resources = [&*segment; 4];
        let (got, ()) = tokio::join!(asked_with(&live, &setup, &resources, None), calms);
        assert_eq!(got, [Ok(200); 4]);
        assert_eq!(asked(), 5);
    }

    #[tokio::test]
    async fn who_waits_for_a_channel_shares_its_failure() {
        let all = recorded();
        let setup = set_up(&all, &all["scenarios"][0]["head"]).await;
        *setup.provider.pages.lock().unwrap() = json!({ "tv.invalid/x": { "status": 503 } });
        let live = Live::default();
        let cmd = "http://tv.invalid/x";
        let got = asked_at_once(&live, &setup, &[cmd; 5]).await;
        assert_eq!(got, [Ok(503); 5]);
        let asked = || setup.provider.asked.lock().unwrap().len();
        assert_eq!(asked(), 1);
        // Who comes later asks again.
        assert_eq!(asked_at_once(&live, &setup, &[cmd]).await, [Ok(503)]);
        assert_eq!(asked(), 2);
    }

    #[test]
    fn an_answer_is_read_as_axios_reads_it() {
        let read = |text: &str| as_axios_reads(text.into());
        for text in ["", "#EXTM3U\n", "[playlist]", "{x", "7 up", "false start"] {
            assert_eq!(read(text).as_deref(), Some(text));
        }
        let object = Some("[object Object]");
        assert_eq!(read(" {\"a\":1}\n").as_deref(), object);
        for text in ["7", "null", "[1,2]", "\"x\"", " true"] {
            assert_eq!(read(text), None, "{text}");
        }
    }

    #[test]
    fn what_decides_is_given_once() {
        let asked = |query: &str| asked_for(Some(query));
        assert_eq!(asked("t=a&play=1&id=7"), Some((true, None)));
        assert_eq!(asked("play=01"), Some((false, None)));
        assert_eq!(asked("subpath=a%2Fb"), Some((false, Some("a/b".into()))));
        assert_eq!(asked("play=1&play=1"), None);
        assert_eq!(asked_for(None), Some((false, None)));
    }
}
