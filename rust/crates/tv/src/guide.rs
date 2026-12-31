//! The TV guide: GET /api/v2/epg and /api/v2/epg/window as Node's routes/stalkerV2/epg.ts and
//! content/epgServe.ts answer them, and the walk over the guide's programmes that Sports uses
//! (`Guide::for_each`, `Guide::end`). rust/tests/cases/guide.json is recorded from Node's routes.
//!
//! What is held: one `Guide`, made from the newest stored guide (the epg_cache row of the active
//! profile) the first time it is asked for. Per programme four 32-bit numbers (start, stop, the
//! latest stop so far in its channel, and where its text starts), per channel three more, and the
//! programmes' JSON as one deflated block per channel (a window opens only the channels it
//! needs). Nothing else is kept except the built windows of the current hour (gzip, a few
//! hundred KB each) and, for ten minutes after the last request for it, the whole guide's gzip.
//!
//! What an admin chose per channel (guide_choice.rs: another channel's guide, or none) is laid over it: a list
//! of who shows which channel's programmes, made again when a choice changes. The columns stay as they are,
//! and every reader (the routes, Sports) goes through that list. The key, and with it every tag and what
//! Sports keeps, has the choices in it.
//!
//! What tells it the guide changed: nothing is sent. Every call reads the newest row's id and
//! time (an indexed query, never the data column) and compares them with the held guide's; a
//! new row means a new guide. The choices are read with it. The old one is dropped before the new one is made, so two are held
//! only while a request that already has the old one finishes.
//!
//! Left to Node (None): a request with a Range, a repeated `hours` or `ids`, an `hours` that is not
//! a plain number, more than one If-None-Match or Accept-Encoding; and a stored guide that is not
//! JSON. Such a guide is remembered by its row, so it is not tried again. A text cut inside a character
//! is written back as it was; Sports and Admin show it with U+FFFD.

use crate::api::{self, Stamp};
use crate::body::{self, Body};
use crate::catalog_route::decoded;
use crate::guide_choice::Choices;
use crate::js_json::{restringify, value_of};
use crate::time::{iso, parse_sequelize_date};
use crate::web_app::{Encoding, compress};
use bytes::Bytes;
use flate2::Compression;
use http_body_util::{BodyExt, Full};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use portalcast_base::catalog_build_json::number_of;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// epgServe.ts STALE_MS: an older guide is served only as long as it has programmes that have not ended.
const STALE_MS: i128 = 12 * 60 * 60 * 1000;
/// DEFAULT_WINDOW_HOURS and MAX_WINDOW_HOURS.
const DEFAULT_HOURS: u32 = 6;
const MAX_HOURS: u32 = 24;
/// MAX_IDS: the first this many `ids` count.
const MAX_IDS: usize = 5000;
const HOUR: u64 = 3600;
/// The whole guide's gzip is kept this long after the last request for it.
const FULL_KEPT: Duration = Duration::from_secs(600);
/// Built windows kept for the current hour (more are dropped all at once).
const MAX_WINDOWS: usize = 8;
const PATH_FULL: &str = "/api/v2/epg";
const PATH_WINDOW: &str = "/api/v2/epg/window";

#[derive(Clone, Debug, PartialEq)]
enum What {
    Full,
    Window { hours: u32, ids: Vec<String> },
}

/// A request for one of the two routes.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    what: What,
}

/// `Number(text)` read as parseWindowHours does: None when this can't say what JavaScript would.
fn hours_of(text: Option<&str>) -> Option<u32> {
    let Some(t) = text else {
        return Some(DEFAULT_HOURS);
    };
    // No digit: NaN, 0 or Infinity, all below 1 or not finite.
    if !t.bytes().any(|b| b.is_ascii_digit()) {
        return Some(DEFAULT_HOURS);
    }
    let (negative, plain) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t),
    };
    let (whole, fraction) = plain
        .split_once('.')
        .map_or((plain, None), |(w, f)| (w, Some(f)));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !fraction.is_none_or(digits) {
        return None;
    }
    if negative {
        return Some(DEFAULT_HOURS);
    }
    let n: f64 = plain.parse().ok()?;
    if !n.is_finite() || n.floor() < 1.0 {
        return Some(DEFAULT_HOURS);
    }
    Some(n.floor().min(f64::from(MAX_HOURS)) as u32)
}

/// JavaScript's String.prototype.trim: white space and line terminators.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    })
}

impl Asked {
    /// The request, when it is one of these and this reads it as hapi and the route do.
    pub fn read(method: &Method, path: &str, query: Option<&str>) -> Option<Asked> {
        if *method != Method::GET {
            return None;
        }
        let window = match path {
            PATH_FULL => false,
            PATH_WINDOW => true,
            _ => return None,
        };
        let (mut hours, mut ids): (Option<String>, Option<String>) = (None, None);
        for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let (key, value) = (decoded(key)?, decoded(value)?);
            let slot = match key.as_str() {
                "hours" if window => &mut hours,
                "ids" if window => &mut ids,
                _ => continue,
            };
            // A repeated name is a list to hapi.
            if slot.replace(value).is_some() {
                return None;
            }
        }
        if !window {
            return Some(Asked { what: What::Full });
        }
        let ids = ids
            .unwrap_or_default()
            .split(',')
            .map(js_trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        Some(Asked {
            what: What::Window {
                hours: hours_of(hours.as_deref())?,
                ids,
            },
        })
    }
}

/// What the stored guides give right now.
pub enum Current {
    /// The guide to answer from.
    Ready(Arc<Guide>),
    /// Node has none to serve either: no stored guide for the active profile, or one older than 12 h that has ended.
    Absent,
    /// There is one this can't read exactly: Node answers (and, in Sports, matches).
    Left,
}

/// The newest stored guide, as columns: every channel's own programmes.
struct Stored {
    /// `${profile}:${row id}:${stored time in ms}` (epgServe.ts rowKey): names the stored guide.
    row_key: String,
    row_id: i64,
    /// Programmes that ended at or before it were left out.
    drop_before: u64,
    /// JSON.stringify of the stored time.
    timestamp_json: String,
    /// Channel ids in the order of Object.keys of the stored guide.
    ids: Vec<String>,
    /// Programme index range of each channel (channels + 1 entries).
    chan_off: Vec<u32>,
    /// Where each channel's deflated block starts in `blob` (channels + 1 entries).
    block_off: Vec<u32>,
    /// Each channel's block, unpacked, in bytes.
    raw_len: Vec<u32>,
    /// Per programme, in each channel sorted by start (stable): seconds since 1970.
    start: Vec<u32>,
    stop: Vec<u32>,
    /// The latest `stop` up to and including this programme, within its channel.
    max_stop: Vec<u32>,
    /// Where the programme's text starts in its channel's unpacked block (they end at the next
    /// start minus the comma, or at the block's end).
    at: Vec<u32>,
    blob: Vec<u8>,
    /// The last programme end in the guide (epgServe.ts guideEnd).
    end: u32,
}

/// The guide as it is shown: the stored one and what the admin chose. Made by `Guides`; shared by `Arc`.
pub struct Guide {
    stored: Arc<Stored>,
    choices: Choices,
    /// The stored guide's key and the choices' tag.
    row_key: String,
    /// Which channel shows which stored channel's programmes. None: each its own.
    shown: Option<Vec<(String, usize)>>,
    windows: Mutex<Windows>,
    full: Mutex<Option<(Instant, Bytes)>>,
}

#[derive(Default)]
struct Windows {
    /// The hour (seconds) the windows below were built for.
    hour: u64,
    gz: HashMap<u32, Bytes>,
}

/// Programmes of one channel as they are kept while a guide is made.
type Kept = Vec<(f64, f64, String)>;

/// epgServe.ts toSec for a value of the JSON the stored guide holds. None: no time, the programme is
/// left out (also one written as a list or in another base, which no guide has: the others stay).
fn seconds(value: Option<&Value>) -> Option<f64> {
    let n = match value? {
        Value::Bool(true) => 1.0,
        Value::Number(n) => n.as_f64()?,
        Value::String(text) => number_of(text).ok()?,
        _ => return None,
    };
    (n.is_finite() && n > 0.0).then(|| n.floor())
}

/// What a Uint32Array holds of a time.
fn in_u32(seconds: f64) -> u32 {
    seconds.rem_euclid(4_294_967_296.0) as u32
}

/// A scanner over JSON text that finds where each value ends and leaves what is inside it to
/// `restringify`, which also refuses whatever is not JSON.
struct Cur<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Cur<'a> {
    fn byte(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.byte() {
            self.at += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        (self.byte()? == c).then(|| self.at += 1)
    }

    fn string(&mut self) -> Option<()> {
        self.at += 1;
        loop {
            match self.byte()? {
                b'\\' => self.at += 2,
                b'"' => {
                    self.at += 1;
                    return Some(());
                }
                _ => self.at += 1,
            }
        }
    }

    /// One value's text. Brackets and strings are followed; a bare word runs to the next
    /// separator.
    fn value(&mut self) -> Option<&'a str> {
        let start = self.at;
        match self.byte()? {
            b'"' => self.string()?,
            b'{' | b'[' => {
                let mut depth = 0usize;
                loop {
                    match self.byte()? {
                        b'"' => {
                            self.string()?;
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => depth -= 1,
                        _ => {}
                    }
                    self.at += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            _ => {
                while let Some(c) = self.byte() {
                    if matches!(c, b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r') {
                        break;
                    }
                    self.at += 1;
                }
            }
        }
        (self.at > start).then(|| self.text.get(start..self.at))?
    }
}

/// Keys up to this are array indexes, which JavaScript orders first.
const MAX_INDEX: u64 = u32::MAX as u64 - 1;

fn js_index(key: &str) -> Option<u64> {
    let canonical = key == "0"
        || (!key.is_empty() && !key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()));
    if !canonical || key.len() > 10 {
        return None;
    }
    key.parse().ok().filter(|n| *n <= MAX_INDEX)
}

/// The channels of the stored text in the order of Object.keys(JSON.parse(text)): a key given
/// twice keeps its place and takes the last value; whole-number keys come first, ascending.
fn channels(text: &str) -> Option<Vec<(String, &str)>> {
    let mut cur = Cur { text, at: 0 };
    cur.space();
    cur.eat(b'{')?;
    cur.space();
    let mut list: Vec<(String, &str)> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    if cur.byte()? == b'}' {
        cur.at += 1;
    } else {
        loop {
            cur.space();
            if cur.byte()? != b'"' {
                return None;
            }
            let key = value_of(&restringify(cur.value()?)?).ok()?;
            let key = key.as_str()?.to_string();
            cur.space();
            cur.eat(b':')?;
            cur.space();
            let value = cur.value()?;
            match seen.get(&key) {
                Some(&i) => list[i].1 = value,
                None => {
                    seen.insert(key.clone(), list.len());
                    list.push((key, value));
                }
            }
            cur.space();
            match cur.byte()? {
                b',' => cur.at += 1,
                b'}' => {
                    cur.at += 1;
                    break;
                }
                _ => return None,
            }
        }
    }
    cur.space();
    (cur.at == text.len()).then_some(())?;
    list.sort_by_key(|(k, _)| js_index(k).map_or((1u8, 0u64), |n| (0, n)));
    Some(list)
}

/// One channel's programmes that have not ended by `drop_before` and have times, as JSON
/// JavaScript writes them back, sorted by start (stable). None: the value is not something this
/// reads exactly.
fn programmes(value: &str, drop_before: u64) -> Option<Kept> {
    let mut kept: Kept = Vec::new();
    if !value.starts_with('[') {
        // Not a list: no programmes; it still has to be JSON.
        restringify(value)?;
        return Some(kept);
    }
    let mut cur = Cur { text: value, at: 1 };
    cur.space();
    if cur.byte()? == b']' {
        return Some(kept);
    }
    loop {
        cur.space();
        let canonical = restringify(cur.value()?)?;
        if canonical.starts_with('{') {
            let Value::Object(fields) = value_of(&canonical).ok()? else {
                return None;
            };
            let start = seconds(fields.get("start_timestamp"));
            let stop = seconds(fields.get("stop_timestamp"));
            if let (Some(s), Some(e)) = (start, stop)
                && e > drop_before as f64
            {
                kept.push((s, e, canonical));
            }
        }
        cur.space();
        match cur.byte()? {
            b',' => cur.at += 1,
            b']' => break,
            _ => return None,
        }
    }
    kept.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some(kept)
}

impl Stored {
    /// The columns of a stored guide's text. `drop_before`: programmes that ended at or before
    /// it are not kept (windows only move forward).
    fn make(
        text: &str,
        drop_before: u64,
        row_key: String,
        row_id: i64,
        timestamp_ms: u64,
    ) -> Option<Stored> {
        let list = channels(text)?;
        let mut guide = Stored {
            row_key,
            row_id,
            drop_before,
            timestamp_json: format!("\"{}\"", iso(timestamp_ms)),
            ids: Vec::with_capacity(list.len()),
            chan_off: vec![0],
            block_off: vec![0],
            raw_len: Vec::with_capacity(list.len()),
            start: Vec::new(),
            stop: Vec::new(),
            max_stop: Vec::new(),
            at: Vec::new(),
            blob: Vec::new(),
            end: 0,
        };
        for (id, value) in list {
            let kept = programmes(value, drop_before)?;
            let mut raw: Vec<u8> = Vec::new();
            let mut run_max = 0.0f64;
            for (k, (s, e, json)) in kept.iter().enumerate() {
                if k > 0 {
                    raw.push(b',');
                }
                guide.at.push(u32::try_from(raw.len()).ok()?);
                raw.extend_from_slice(json.as_bytes());
                guide.start.push(in_u32(*s));
                guide.stop.push(in_u32(*e));
                run_max = run_max.max(*e);
                guide.max_stop.push(in_u32(run_max));
            }
            guide.end = guide.end.max(in_u32(run_max));
            guide.raw_len.push(u32::try_from(raw.len()).ok()?);
            if !raw.is_empty() {
                let mut packer =
                    flate2::write::DeflateEncoder::new(Vec::new(), Compression::new(3));
                packer.write_all(&raw).ok()?;
                guide.blob.extend_from_slice(&packer.finish().ok()?);
            }
            guide.ids.push(id);
            guide.chan_off.push(u32::try_from(guide.start.len()).ok()?);
            guide.block_off.push(u32::try_from(guide.blob.len()).ok()?);
        }
        guide.blob.shrink_to_fit();
        Some(guide)
    }

    /// What is held, in bytes (for the log).
    fn bytes(&self) -> usize {
        let numbers = self.start.len() * 4 * 4
            + (self.chan_off.len() + self.block_off.len() + self.raw_len.len()) * 4;
        numbers + self.blob.len() + self.ids.iter().map(|i| i.len() + 24).sum::<usize>()
    }

    /// The programmes of channel `c` that overlap [from, to) in time order: epgServe.ts
    /// windowJson's `lo..hi` and its `stop > from`.
    fn hits(&self, c: usize, from: u64, to: u64) -> Vec<usize> {
        let (a, b) = (self.chan_off[c] as usize, self.chan_off[c + 1] as usize);
        let lo = a + self.max_stop[a..b].partition_point(|&m| u64::from(m) <= from);
        let hi = lo + self.start[lo..b].partition_point(|&s| u64::from(s) < to);
        (lo..hi)
            .filter(|&i| u64::from(self.stop[i]) > from)
            .collect()
    }

    /// The channel's programmes' text, unpacked.
    fn inflate(&self, c: usize, out: &mut Vec<u8>) -> Option<()> {
        out.clear();
        out.reserve(self.raw_len[c] as usize);
        let (a, b) = (self.block_off[c] as usize, self.block_off[c + 1] as usize);
        flate2::read::DeflateDecoder::new(self.blob.get(a..b)?)
            .read_to_end(out)
            .ok()?;
        (out.len() == self.raw_len[c] as usize).then_some(())
    }

    /// Programme `i` of channel `c` in its unpacked block.
    fn text<'a>(&self, c: usize, block: &'a [u8], i: usize) -> &'a [u8] {
        let from = self.at[i] as usize;
        let to = if i + 1 < self.chan_off[c + 1] as usize {
            (self.at[i + 1] as usize).saturating_sub(1)
        } else {
            block.len()
        };
        block.get(from..to).unwrap_or(&[])
    }

    /// The same, read.
    fn programme(&self, c: usize, block: &[u8], i: usize) -> Option<Value> {
        let text = std::str::from_utf8(self.text(c, block, i)).ok()?;
        value_of(text).ok()
    }
}

/// A programme for Admin: its name and its times in seconds.
#[derive(Debug, PartialEq)]
pub struct Programme {
    pub name: String,
    pub start: u32,
    pub stop: u32,
}

impl Guide {
    fn of(stored: Arc<Stored>, choices: Choices) -> Guide {
        Guide {
            row_key: format!("{}{}", stored.row_key, choices.tag()),
            shown: (!choices.is_empty()).then(|| choices.shown(&stored.ids)),
            stored,
            choices,
            windows: Mutex::default(),
            full: Mutex::default(),
        }
    }

    pub fn row_key(&self) -> &str {
        &self.row_key
    }

    /// The last programme end in the stored guide, in seconds (epgServe.ts guideEnd): games after it
    /// cannot match.
    pub fn end(&self) -> u32 {
        self.stored.end
    }

    /// Each channel that has a guide, and whose programmes in `stored` it shows.
    fn channels(&self) -> impl Iterator<Item = (&str, usize)> {
        let own = self.shown.is_none().then_some(&self.stored.ids);
        let own = own.into_iter().flatten().enumerate();
        let chosen = self.shown.iter().flatten();
        own.map(|(c, id)| (id.as_str(), c))
            .chain(chosen.map(|(id, c)| (id.as_str(), *c)))
    }

    /// What the provider gives for a channel, whatever is chosen for it: at most `most` programmes, from the one
    /// that runs at `now` (seconds) on, a day ahead.
    pub fn own_programmes(&self, channel: &str, now: u64, most: usize) -> Vec<Programme> {
        let stored = &self.stored;
        let mut block = Vec::new();
        let Some(c) = stored.ids.iter().position(|id| id == channel) else {
            return Vec::new();
        };
        let hits = stored.hits(c, now, now + 24 * HOUR);
        if hits.is_empty() || stored.inflate(c, &mut block).is_none() {
            return Vec::new();
        }
        hits.into_iter()
            .take(most)
            .map(|i| {
                let fields = stored.programme(c, &block, i);
                let name = fields.and_then(|f| f["name"].as_str().map(String::from));
                Programme {
                    name: name.unwrap_or_default(),
                    start: stored.start[i],
                    stop: stored.stop[i],
                }
            })
            .collect()
    }

    /// Calls `visit(channel id, name, start, stop)` for every programme on any channel that
    /// overlaps [from, to) (seconds) and has a name that is a non-empty string, channel by
    /// channel in the guide's order, each channel by start (epgServe.ts forEachProgramme).
    /// Opens only the channels that have something in range; takes a moment on a whole guide, so
    /// call it from a thread that may block.
    pub fn for_each(&self, from: u64, to: u64, mut visit: impl FnMut(&str, &str, u32, u32)) {
        let stored = &self.stored;
        let mut block = Vec::new();
        for (id, c) in self.channels() {
            let hits = stored.hits(c, from, to);
            if hits.is_empty() || stored.inflate(c, &mut block).is_none() {
                continue;
            }
            for i in hits {
                let Some(Value::Object(fields)) = stored.programme(c, &block, i) else {
                    continue;
                };
                if let Some(Value::String(name)) = fields.get("name")
                    && !name.is_empty()
                {
                    visit(id, name, stored.start[i], stored.stop[i]);
                }
            }
        }
    }

    /// `{"timestamp":..,"windowStart":..,"windowEnd":..,"data":{..}}` for [from, to), for the
    /// channels in `only` or all (epgServe.ts windowJson).
    fn window_bytes(&self, from: u64, to: u64, only: Option<&HashSet<&str>>) -> Option<Vec<u8>> {
        let stored = &self.stored;
        let mut out = format!(
            "{{\"timestamp\":{},\"windowStart\":{from},\"windowEnd\":{to},\"data\":{{",
            stored.timestamp_json
        )
        .into_bytes();
        let mut block = Vec::new();
        let mut first = true;
        for (id, c) in self.channels() {
            if only.is_some_and(|set| !set.contains(id)) {
                continue;
            }
            let hits = stored.hits(c, from, to);
            if hits.is_empty() {
                continue;
            }
            stored.inflate(c, &mut block)?;
            if !first {
                out.push(b',');
            }
            first = false;
            out.extend_from_slice(serde_json::to_string(id).ok()?.as_bytes());
            out.extend_from_slice(b":[");
            for (n, i) in hits.into_iter().enumerate() {
                if n > 0 {
                    out.push(b',');
                }
                out.extend_from_slice(stored.text(c, &block, i));
            }
            out.push(b']');
        }
        out.extend_from_slice(b"}}");
        Some(out)
    }

    /// The whole-channel window of `hours` for the hour starting at `from`, gzipped, built once
    /// an hour.
    fn window(&self, hours: u32, from: u64, to: u64) -> Option<Bytes> {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        if windows.hour != from {
            windows.gz.clear();
            windows.hour = from;
        }
        if let Some(gz) = windows.gz.get(&hours) {
            return Some(gz.clone());
        }
        let gz = compress(&self.window_bytes(from, to, None)?, Encoding::Gzip);
        if windows.gz.len() >= MAX_WINDOWS {
            windows.gz.clear();
        }
        windows.gz.insert(hours, gz.clone());
        Some(gz)
    }

    /// Drops what is kept only for a quiet while.
    fn trim(&self) {
        let mut full = self.full.lock().unwrap_or_else(PoisonError::into_inner);
        if full
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() > FULL_KEPT)
        {
            *full = None;
        }
    }

    /// `{"timestamp":..,"data":<the stored text>}`: written in pieces to `sink`. As it is, or each channel with
    /// what it shows.
    fn write_full(&self, conn: &Connection, sink: &mut impl Write) -> Option<()> {
        let text = stored_text(conn, self.stored.row_id)?;
        let stamp = &self.stored.timestamp_json;
        write!(sink, "{{\"timestamp\":{stamp},\"data\":").ok()?;
        if self.shown.is_none() {
            sink.write_all(text.as_bytes()).ok()?;
        } else {
            // In the order of `stored.ids`, which came from the same text.
            let list = channels(&text)?;
            let mut before = "{";
            for (id, c) in self.channels() {
                let id = serde_json::to_string(id).ok()?;
                write!(sink, "{before}{id}:{}", list.get(c)?.1).ok()?;
                before = ",";
            }
            let end = if before == "{" { "{}" } else { "}" };
            sink.write_all(end.as_bytes()).ok()?;
        }
        sink.write_all(b"}").ok()
    }

    /// The whole guide's response body, gzipped; kept for ten minutes.
    fn full_gz(&self, conn: &Connection) -> Option<Bytes> {
        let mut kept = self.full.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, gz)) = kept.as_mut() {
            *at = Instant::now();
            return Some(gz.clone());
        }
        let mut packer = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
        self.write_full(conn, &mut packer)?;
        let gz = Bytes::from(packer.finish().ok()?);
        *kept = Some((Instant::now(), gz.clone()));
        Some(gz)
    }

    /// The whole guide's response body.
    fn full_json(&self, conn: &Connection) -> Option<String> {
        let mut out = Vec::new();
        self.write_full(conn, &mut out)?;
        String::from_utf8(out).ok()
    }
}

/// Node's Buffer.from(text, "base64"): both alphabets, anything else skipped, the first `=` ends it.
fn lenient_base64(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut n, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        n = (n << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
            n &= (1 << bits) - 1;
        }
    }
    out
}

/// The stored guide's JSON text: the data column gunzipped, or as it is when it does not gunzip
/// (the old uncompressed rows). None where the column holds anything but text or the text is not UTF-8.
fn stored_text(conn: &Connection, id: i64) -> Option<String> {
    let data: String = conn
        .prepare_cached("SELECT data FROM epg_cache WHERE id = ?1")
        .ok()?
        .query_row([id], |r| r.get(0))
        .ok()?;
    let packed = lenient_base64(&data);
    if packed.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        if flate2::read::MultiGzDecoder::new(&packed[..])
            .read_to_end(&mut out)
            .is_ok()
        {
            return String::from_utf8(out).ok();
        }
    }
    Some(data)
}

/// The newest stored guide's row.
struct Row {
    id: i64,
    /// The active profile.
    profile: Option<i64>,
    timestamp_ms: u64,
}

/// The newest row for the active profile (any row when none is active): Some(None) when there
/// is none; None when it can't be read as Node reads it.
fn newest(conn: &Connection) -> Option<Option<Row>> {
    let profile: Option<i64> = conn
        .prepare_cached("SELECT id FROM config_profiles WHERE isActive = 1 LIMIT 1")
        .ok()?
        .query_row([], |r| r.get(0))
        .optional()
        .ok()?;
    let read = |r: &rusqlite::Row| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?));
    let found = match profile {
        Some(p) => conn
            .prepare_cached("SELECT id, timestamp FROM epg_cache WHERE profileId = ?1 ORDER BY timestamp DESC LIMIT 1")
            .ok()?
            .query_row([p], read),
        None => conn
            .prepare_cached("SELECT id, timestamp FROM epg_cache ORDER BY timestamp DESC LIMIT 1")
            .ok()?
            .query_row([], read),
    }
    .optional()
    .ok()?;
    let Some((id, stamp)) = found else {
        return Some(None);
    };
    Some(Some(Row {
        id,
        profile,
        timestamp_ms: parse_sequelize_date(&stamp)?,
    }))
}

#[derive(Default)]
struct Slot {
    guide: Option<Arc<Guide>>,
    /// The row key of a guide that could not be read.
    left: Option<String>,
    /// Of one that has ended, and when that was seen: a clock may be set back.
    ended: Option<(String, u64)>,
}

/// The one guide held.
#[derive(Default)]
pub struct Guides {
    slot: Mutex<Slot>,
}

impl Guides {
    /// The guide to serve now. Reads the newest row's id and time, and the choices; when they are not the held
    /// guide's, drops it and makes the new one (a second or two for a big guide: call from a
    /// thread that may block; other callers wait for it).
    pub fn current(&self, conn: &Connection, now_ms: u64) -> Current {
        let Some(newest) = newest(conn) else {
            return Current::Left;
        };
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(row) = newest else {
            *slot = Slot::default();
            return Current::Absent;
        };
        let Ok(choices) = Choices::read(conn, row.profile) else {
            return Current::Left;
        };
        // epgServe.ts profileKey.
        let profile = row
            .profile
            .map_or_else(|| "none".to_string(), |p| p.to_string());
        let key = format!("{profile}:{}:{}", row.id, row.timestamp_ms);
        if let Some((ended, at)) = &slot.ended
            && *ended == key
            && now_ms >= *at
        {
            return Current::Absent;
        }
        let is_fresh = i128::from(now_ms) - i128::from(row.timestamp_ms) <= STALE_MS;
        let is_served = |guide: &Stored| is_fresh || u64::from(guide.end) * 1000 > now_ms;
        let over = || Slot {
            ended: Some((key.clone(), now_ms)),
            ..Slot::default()
        };
        // A clock set back to before what was left out: made anew.
        if let Some(guide) = &slot.guide
            && guide.stored.row_key == key
            && now_ms / 1000 >= guide.stored.drop_before
        {
            if !is_served(&guide.stored) {
                *slot = over();
                return Current::Absent;
            }
            guide.trim();
            if guide.choices == choices {
                return Current::Ready(guide.clone());
            }
            let guide = Arc::new(Guide::of(guide.stored.clone(), choices));
            slot.guide = Some(guide.clone());
            return Current::Ready(guide);
        }
        if slot.left.as_deref() == Some(key.as_str()) {
            return Current::Left;
        }
        // The old guide goes before the new one is made.
        *slot = Slot::default();
        let now = now_ms / 1000;
        let started = std::time::Instant::now();
        let made = stored_text(conn, row.id).and_then(|text| {
            Stored::make(
                &text,
                now - now % HOUR,
                key.clone(),
                row.id,
                row.timestamp_ms,
            )
        });
        match made {
            Some(guide) => {
                crate::log::log(serde_json::json!({
                    "event": "guide_made",
                    "channels": guide.ids.len(),
                    "programmes": guide.start.len(),
                    "bytes": guide.bytes(),
                    "ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                }));
                if !is_served(&guide) {
                    *slot = over();
                    return Current::Absent;
                }
                let guide = Arc::new(Guide::of(Arc::new(guide), choices));
                slot.guide = Some(guide.clone());
                Current::Ready(guide)
            }
            None => {
                slot.left = Some(key);
                Current::Left
            }
        }
    }

    /// What the held guide takes, in bytes (0 when none).
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        let slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        slot.guide.as_ref().map_or(0, |g| g.stored.bytes())
    }

    /// The answer, or None when Node must give it. `http` is what the envelope depends on in the
    /// request; `now_ms` the clock.
    pub fn answer(
        &self,
        conn: &Connection,
        asked: &Asked,
        http: &api::Asked,
        stamp: Option<&Stamp>,
        now_ms: u64,
    ) -> Option<Response<Body>> {
        // hapi cuts ranges itself; and these headers are read only when sent once.
        if http.headers.contains_key(header::RANGE) || http.headers.contains_key(header::IF_RANGE) {
            return None;
        }
        let none_match = single(http.headers, header::IF_NONE_MATCH)?;
        let accepts = single(http.headers, header::ACCEPT_ENCODING)?;
        let gzip = accepts.is_some_and(has_gzip_word);
        let (hours, ids) = match &asked.what {
            What::Full => (0, &[][..]),
            What::Window { hours, ids } => (*hours, &ids[..]),
        };
        let (from, to) = bounds(hours, now_ms);
        let guide = match self.current(conn, now_ms) {
            Current::Left => return None,
            Current::Absent => {
                let json = match asked.what {
                    What::Full => "[]".to_string(),
                    What::Window { .. } => format!(
                        "{{\"timestamp\":null,\"windowStart\":{from},\"windowEnd\":{to},\"data\":{{}}}}"
                    ),
                };
                return Some(api::answer(http, stamp, StatusCode::OK, json));
            }
            Current::Ready(guide) => guide,
        };
        match &asked.what {
            What::Full => {
                let etag = etag_of(&format!("full:{}", guide.row_key));
                if etag_matches(none_match, &etag) {
                    return Some(not_modified(http, stamp, &etag, "accept-encoding,origin"));
                }
                if gzip {
                    Some(gzip_answer(http, stamp, guide.full_gz(conn)?, &etag))
                } else {
                    Some(plain_answer(http, stamp, guide.full_json(conn)?, &etag))
                }
            }
            What::Window { .. } if ids.is_empty() => {
                let etag = etag_of(&format!("win:{}:{hours}:{from}", guide.row_key));
                if etag_matches(none_match, &etag) {
                    return Some(not_modified(http, stamp, &etag, "accept-encoding,origin"));
                }
                let built = guide.window(hours, from, to)?;
                if gzip {
                    Some(gzip_answer(http, stamp, built, &etag))
                } else {
                    let mut json = String::new();
                    flate2::read::GzDecoder::new(&built[..])
                        .read_to_string(&mut json)
                        .ok()?;
                    Some(plain_answer(http, stamp, json, &etag))
                }
            }
            What::Window { .. } => {
                let want: HashSet<&str> = ids.iter().take(MAX_IDS).map(String::as_str).collect();
                // `[...want].sort()`: by UTF-16 code units.
                let mut sorted: Vec<&str> = want.iter().copied().collect();
                sorted.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                let key: String = Sha1::digest(sorted.join(",").as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                let etag = etag_of(&format!("win:{}:{hours}:{from}:{key}", guide.row_key));
                if etag_matches(none_match, &etag) {
                    return Some(not_modified(http, stamp, &etag, "origin,accept-encoding"));
                }
                let json = String::from_utf8(guide.window_bytes(from, to, Some(&want))?).ok()?;
                let mut response = api::answer(http, stamp, StatusCode::OK, json);
                set(&mut response, "etag", &etag);
                Some(response)
            }
        }
    }
}

/// epgServe.ts windowBounds: the hour the clock is in, and `hours + 1` hours on.
fn bounds(hours: u32, now_ms: u64) -> (u64, u64) {
    let now = now_ms / 1000;
    let from = now - now % HOUR;
    (from, from + (u64::from(hours) + 1) * HOUR)
}

fn etag_of(text: &str) -> String {
    let hash = Sha1::digest(text.as_bytes());
    format!("W/\"{}\"", &crate::secret::b64url(&hash)[..22])
}

/// epgServe.ts etagMatches: weak comparison, a list, and `*`.
fn etag_matches(header: Option<&str>, etag: &str) -> bool {
    let Some(header) = header.filter(|h| !h.is_empty()) else {
        return false;
    };
    let strip = |t: &str| {
        let t = js_trim(t);
        t.strip_prefix("W/").unwrap_or(t).to_string()
    };
    let want = strip(etag);
    header
        .split(',')
        .any(|t| js_trim(t) == "*" || strip(t) == want)
}

/// The header's only value: Some(None) when it is not sent; None when it is sent more than once
/// or is not plain text.
fn single(headers: &HeaderMap, name: header::HeaderName) -> Option<Option<&str>> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Some(None);
    };
    if values.next().is_some() {
        return None;
    }
    Some(Some(first.to_str().ok()?))
}

/// `/\bgzip\b/i`.
fn has_gzip_word(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut from = 0;
    while let Some(i) = lower[from..].find("gzip") {
        let at = from + i;
        if (at == 0 || !word(bytes[at - 1])) && bytes.get(at + 4).is_none_or(|c| !word(*c)) {
            return true;
        }
        from = at + 1;
    }
    false
}

fn set(response: &mut Response<Body>, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, v);
    }
}

/// A gzipped body sent as it is (hapi `.compressed("gzip")`): the content type, tag and CORS
/// of any JSON answer, and ranges offered.
fn gzip_answer(http: &api::Asked, stamp: Option<&Stamp>, gz: Bytes, etag: &str) -> Response<Body> {
    let mut response = api::answer(http, stamp, StatusCode::OK, String::new());
    set(&mut response, "etag", etag);
    set(&mut response, "vary", "accept-encoding,origin");
    set(&mut response, "content-encoding", "gzip");
    set(&mut response, "content-length", &gz.len().to_string());
    *response.body_mut() = Full::new(gz).map_err(|never| match never {}).boxed_unsync();
    response
}

/// A body hapi may compress itself (a deflate-only client, 1 KiB or more).
fn plain_answer(
    http: &api::Asked,
    stamp: Option<&Stamp>,
    json: String,
    etag: &str,
) -> Response<Body> {
    let mut response = api::answer(http, stamp, StatusCode::OK, json);
    set(&mut response, "etag", etag);
    set(&mut response, "vary", "accept-encoding,origin");
    response
}

/// The route's own 304: the tag and what any /api answer carries, no body headers.
fn not_modified(
    http: &api::Asked,
    stamp: Option<&Stamp>,
    etag: &str,
    vary: &str,
) -> Response<Body> {
    let mut response = api::answer(http, stamp, StatusCode::OK, String::new());
    *response.status_mut() = StatusCode::NOT_MODIFIED;
    for name in ["content-type", "content-length", "accept-ranges"] {
        response.headers_mut().remove(name);
    }
    set(&mut response, "etag", etag);
    set(&mut response, "vary", vary);
    *response.body_mut() = body::empty();
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use hyper::header::HeaderName;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn guide_of(text: &str, now: u64) -> Guide {
        let drop_before = now - now % HOUR;
        let stored = Stored::make(text, drop_before, "k".into(), 1, 1_000);
        Guide::of(
            Arc::new(stored.expect("a readable guide")),
            Choices::default(),
        )
    }

    #[test]
    fn hours_are_read_as_parse_window_hours_does() {
        for (text, want) in [
            (None, Some(6)),
            (Some(""), Some(6)),
            (Some("abc"), Some(6)),
            (Some("Infinity"), Some(6)),
            (Some("0"), Some(6)),
            (Some("0.9"), Some(6)),
            (Some("-3"), Some(6)),
            (Some("1"), Some(1)),
            (Some("2.7"), Some(2)),
            (Some("5."), Some(5)),
            (Some(".5"), Some(6)),
            (Some("24"), Some(24)),
            (Some("25"), Some(24)),
            (Some("99999999999999999999"), Some(24)),
            (Some("0x10"), None),
            (Some("1e1"), None),
            (Some("+5"), None),
            (Some(" 5"), None),
        ] {
            assert_eq!(hours_of(text), want, "{text:?}");
        }
        let long = "9".repeat(400);
        assert_eq!(hours_of(Some(&long)), Some(6));
    }

    #[test]
    fn requests_are_read_as_hapi_and_the_route_do() {
        let read = |p: &str, q: Option<&str>| Asked::read(&Method::GET, p, q);
        assert_eq!(read(PATH_FULL, None), Some(Asked { what: What::Full }));
        assert_eq!(
            read(PATH_FULL, Some("a=%20b&hours=x")),
            Some(Asked { what: What::Full })
        );
        assert_eq!(read(PATH_FULL, Some("a=%zz")), None);
        assert_eq!(read("/api/v2/epg/", None), None);
        assert_eq!(Asked::read(&Method::POST, PATH_FULL, None), None);
        let window = |hours, ids: &[&str]| {
            Some(Asked {
                what: What::Window {
                    hours,
                    ids: ids.iter().map(|s| s.to_string()).collect(),
                },
            })
        };
        assert_eq!(read(PATH_WINDOW, None), window(6, &[]));
        assert_eq!(
            read(PATH_WINDOW, Some("hours=3&ids=%20a%20,,b,")),
            window(3, &["a", "b"])
        );
        assert_eq!(
            read(PATH_WINDOW, Some("ids=%C2%A0a%C2%A0")),
            window(6, &["a"])
        );
        assert_eq!(read(PATH_WINDOW, Some("hours=1&hours=2")), None);
        assert_eq!(read(PATH_WINDOW, Some("ids=a&ids=b")), None);
        assert_eq!(read(PATH_WINDOW, Some("hours=0x1")), None);
    }

    #[test]
    fn keys_come_in_javascripts_order() {
        let text =
            r#"{"b":[],"10":[],"2":[], "a":[],"b":[1],"01":[],"4294967295":[],"4294967294":[]}"#;
        let list = channels(text).unwrap();
        let keys: Vec<&str> = list.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            ["2", "10", "4294967294", "b", "a", "01", "4294967295"]
        );
        assert_eq!(list[3].1, "[1]");
        assert!(channels("[1]").is_none());
        assert!(channels(r#"{"a":[]} x"#).is_none());
        assert!(channels(r#"{"a":[],}"#).is_none());
        assert!(channels(r#"{"a" [] }"#).is_none());
        assert_eq!(channels(r#"{"a\/b":[]}"#).unwrap()[0].0, "a/b");
        assert!(channels("{}").unwrap().is_empty());
    }

    #[test]
    fn base64_is_read_as_node_reads_it() {
        assert_eq!(lenient_base64("aGVsbG8="), b"hello");
        assert_eq!(lenient_base64("aGVs\nbG8"), b"hello");
        assert_eq!(lenient_base64("aGVsbG8=junk"), b"hello");
        assert_eq!(lenient_base64("-_-_"), lenient_base64("+/+/"));
    }

    #[test]
    fn the_gzip_word_is_found_as_the_route_finds_it() {
        for (text, want) in [
            ("gzip", true),
            ("GZIP", true),
            ("x-gzip", true),
            ("gzip;q=0", true),
            ("deflate, gzip, br", true),
            ("nogzip", false),
            ("gzipped", false),
            ("gzip_x", false),
            ("deflate", false),
            ("", false),
        ] {
            assert_eq!(has_gzip_word(text), want, "{text}");
        }
    }

    #[test]
    fn tags_match_as_epg_serve_matches_them() {
        let tag = "W/\"abc\"";
        assert!(etag_matches(Some(tag), tag));
        assert!(etag_matches(Some("\"abc\""), tag));
        assert!(etag_matches(Some(" W/\"x\" , \"abc\" "), tag));
        assert!(etag_matches(Some("*"), tag));
        assert!(!etag_matches(Some("W/\"abd\""), tag));
        assert!(!etag_matches(Some(""), tag));
        assert!(!etag_matches(None, tag));
    }

    #[test]
    fn programmes_are_walked_by_time_window() {
        let text = r#"{"b":[{"name":"Late","start_timestamp":7300,"stop_timestamp":9000},
            {"name":"Long","start_timestamp":3700,"stop_timestamp":9999},{"name":"","start_timestamp":4000,"stop_timestamp":5000},
            {"name":5,"start_timestamp":4000,"stop_timestamp":5000},{"name":"Gone","start_timestamp":10,"stop_timestamp":3600}],
            "a":[{"name":"Café 日本","start_timestamp":"3800","stop_timestamp":"4200.5"}],"c":[]}"#;
        let guide = guide_of(text, 3700);
        // "Gone" ended at 3600, the start of the hour the guide was made in.
        assert_eq!(guide.stored.ids.len(), 3);
        assert_eq!(guide.stored.start.len(), 5);
        assert_eq!(guide.end(), 9999);
        let mut seen = Vec::new();
        guide.for_each(3900, 7300, |c, n, s, e| {
            seen.push((c.to_string(), n.to_string(), s, e))
        });
        let want = |c: &str, n: &str, s, e| (c.to_string(), n.to_string(), s, e);
        assert_eq!(
            seen,
            [
                want("b", "Long", 3700, 9999),
                want("a", "Café 日本", 3800, 4200)
            ]
        );
        let mut late = 0;
        guide.for_each(9000, 20_000, |_, _, _, _| late += 1);
        assert_eq!(late, 1);
        let window = String::from_utf8(guide.window_bytes(3600, 7200, None).unwrap()).unwrap();
        assert!(window.starts_with(r#"{"timestamp":"1970-01-01T00:00:01.000Z","windowStart":3600,"windowEnd":7200,"data":{"b":["#));
    }

    /// One odd programme does not take the guide of every channel away.
    #[test]
    fn an_odd_programme_is_one_programme() {
        let good = r#"{"name":"Good","start_timestamp":3700,"stop_timestamp":7000}"#;
        for (odd, kept) in [
            (
                r#"{"x":1,"x":2,"start_timestamp":3600,"stop_timestamp":7000}"#,
                2,
            ),
            (
                r#"{"x":1e21,"start_timestamp":3600,"stop_timestamp":7000}"#,
                2,
            ),
            (r#"{"start_timestamp":true,"stop_timestamp":7000}"#, 2),
            (r#"{"start_timestamp":"3.6e3","stop_timestamp":7000}"#, 2),
            // In milliseconds, past what 32 bits hold.
            (
                r#"{"start_timestamp":3600,"stop_timestamp":1797933600000}"#,
                2,
            ),
            (r#"{"start_timestamp":"3600s","stop_timestamp":7000}"#, 1),
            (
                r#"{"start_timestamp":"2026-12-22 10:00","stop_timestamp":7000}"#,
                1,
            ),
            (r#"{"start_timestamp":[3600],"stop_timestamp":7000}"#, 1),
        ] {
            let text = format!(r#"{{"a":[{good},{odd}]}}"#);
            let made = Stored::make(&text, 3600, "k".into(), 1, 0);
            assert_eq!(made.expect(odd).start.len(), kept, "{odd}");
        }
        assert_eq!(in_u32(4_294_967_297.0), 1);
    }

    #[test]
    fn a_guide_that_cannot_be_read_exactly_is_left_out() {
        for text in [r#"{"a":[1,2"#, r#"{"a":[{"x":"\ud80"}]}"#, "[1]"] {
            assert!(
                Stored::make(text, 3600, "k".into(), 1, 0).is_none(),
                "{text}"
            );
        }
    }

    #[test]
    fn a_name_cut_inside_a_character_stays_in_the_guide() {
        let cut = r#"{"name":"Final \ud83d","start_timestamp":3700,"stop_timestamp":7000}"#;
        let text = format!(r#"{{"a":[{cut}],"b":[]}}"#);
        let stored = Stored::make(&text, 3600, "k".into(), 1, 0).unwrap();
        let guide = Guide::of(Arc::new(stored), Choices::default());
        let window = guide.window_bytes(3600, 7200, None).unwrap();
        assert!(String::from_utf8(window).unwrap().contains(cut));
        let mut seen = Vec::new();
        guide.for_each(3600, 7200, |id, name, _, _| {
            seen.push((id.to_string(), name.to_string()));
        });
        assert_eq!(seen, [("a".to_string(), "Final \u{fffd}".to_string())]);
        assert_eq!(guide.own_programmes("a", 3700, 5)[0].name, "Final \u{fffd}");
    }

    #[test]
    fn the_whole_guide_is_written_from_the_stored_text() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let text = r#"{ "a" : [ ] }"#;
        conn.execute(
            "INSERT INTO epg_cache (id, timestamp, data, profileId, createdAt, updatedAt) VALUES (7, '2026-12-22 10:15:00.000 +00:00', ?1, NULL, '', '')",
            [text],
        )
        .unwrap();
        let guides = Guides::default();
        let now = parse_sequelize_date("2026-12-22 10:20:00.000 +00:00").unwrap();
        let Current::Ready(guide) = guides.current(&conn, now) else {
            panic!("a guide");
        };
        assert_eq!(guide.row_key(), "none:7:1797934500000");
        assert_eq!(
            guide.full_json(&conn).unwrap(),
            r#"{"timestamp":"2026-12-22T10:15:00.000Z","data":{ "a" : [ ] }}"#
        );
        // Twelve hours and a millisecond on, there is none.
        assert!(matches!(
            guides.current(&conn, now + 12 * 3_600_000 - 300_000 + 1),
            Current::Absent
        ));
        assert_eq!(guides.bytes(), 0);
    }

    #[test]
    fn an_old_guide_is_served_until_its_last_programme_ends() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let start = parse_sequelize_date("2026-12-22 10:00:00.000 +00:00").unwrap();
        let hour = 3_600_000;
        let end = start + 30 * hour;
        let programme = json!({ "start_timestamp": start / 1000, "stop_timestamp": end / 1000 });
        conn.execute(
            "INSERT INTO epg_cache (id, timestamp, data, profileId, createdAt, updatedAt) VALUES (7, '2026-12-22 10:00:00.000 +00:00', ?1, NULL, '', '')",
            [json!({ "1": [programme] }).to_string()],
        )
        .unwrap();
        let guides = Guides::default();
        let is_served = |at| matches!(guides.current(&conn, at), Current::Ready(_));
        assert!(is_served(start + 13 * hour));
        assert!(is_served(end - 1));
        assert!(!is_served(end));
        assert_eq!(guides.bytes(), 0);
        assert!(!is_served(end + hour));
        // The clock was ahead.
        assert!(is_served(start + 14 * hour));
        assert!(!is_served(end));
    }

    #[test]
    fn a_clock_set_back_brings_what_was_left_out() {
        let (conn, now) = chosen(&[]);
        let guides = Guides::default();
        let shown = |at| match guides.current(&conn, at) {
            Current::Ready(guide) => names(&guide, at).len(),
            _ => panic!("a guide"),
        };
        // Made three hours on: what ran at `now` has ended and is not kept.
        assert_eq!(shown(now + 3 * 3_600_000), 0);
        assert_eq!(shown(now), 3);
    }

    /// A guide of three channels that show matches and films, all of them now, in a database with choices.
    fn chosen(choices: &[(&str, Option<&str>)]) -> (Connection, u64) {
        let conn = crate::guide_choice::tests::database(&["1", "2", "3", "4"], choices);
        let start = parse_sequelize_date("2026-12-22 10:00:00.000 +00:00").unwrap();
        let one = |name: &str| json!([{ "name": name, "start_timestamp": start / 1000, "stop_timestamp": start / 1000 + 7200 }]);
        let guide = json!({ "1": one("Live Football: Northtown v Southtown"), "2": one("A film"), "3": one("The news") });
        conn.execute(
            "INSERT INTO epg_cache (id, timestamp, data, profileId, createdAt, updatedAt) VALUES (7, '2026-12-22 10:00:00.000 +00:00', ?1, 1, '', '')",
            [guide.to_string()],
        )
        .unwrap();
        (conn, start + 60_000)
    }

    /// What each channel shows, by for_each: what Live TV's window and Sports go through too.
    fn names(guide: &Guide, now_ms: u64) -> Vec<(String, String)> {
        let mut seen = Vec::new();
        guide.for_each(now_ms / 1000, now_ms / 1000 + 1, |channel, name, _, _| {
            seen.push((channel.to_string(), name.to_string()));
        });
        seen
    }

    #[test]
    fn a_choice_counts_at_once_and_so_does_taking_it_back() {
        let (conn, now) = chosen(&[]);
        let guides = Guides::default();
        let current = || match guides.current(&conn, now) {
            Current::Ready(guide) => guide,
            _ => panic!("a guide"),
        };
        let before = current();
        crate::override_store::choose_guide(&conn, "4", Some("2"), 5).unwrap();
        crate::override_store::choose_guide(&conn, "3", None, 5).unwrap();
        let after = current();
        let pair = |channel: &str, name: &str| (channel.to_string(), name.to_string());
        let game = "Live Football: Northtown v Southtown";
        let want = [pair("1", game), pair("2", "A film"), pair("4", "A film")];
        assert_eq!(names(&after, now), want);
        // Every tag and what Sports keeps is made from it. The columns are not read again.
        assert_ne!(before.row_key(), after.row_key());
        assert!(Arc::ptr_eq(&before.stored, &after.stored));
        assert!(
            Arc::ptr_eq(&after, &current()),
            "kept while nothing changes"
        );
        // Admin sees what the provider gives, whatever is chosen.
        assert_eq!(after.own_programmes("3", now / 1000, 2)[0].name, "The news");
        assert!(after.own_programmes("4", now / 1000, 2).is_empty());
        for channel in ["3", "4"] {
            crate::override_store::own_guide(&conn, channel).unwrap();
        }
        let back = current();
        assert_eq!(back.row_key(), before.row_key());
        assert_eq!(names(&back, now), names(&before, now));
    }

    /// Two channels with one guide both carry the game: it is one game with two channels. The channel whose own
    /// guide is replaced has none of its matches any more.
    #[test]
    fn a_game_on_two_channels_with_one_guide_is_one_game() {
        use crate::sports_match::guide_games_all;
        let games = |choices: &[(&str, Option<&str>)]| {
            let (conn, now) = chosen(choices);
            let guides = Guides::default();
            let Current::Ready(guide) = guides.current(&conn, now) else {
                panic!("a guide");
            };
            let now = i64::try_from(now / 1000).unwrap();
            let games = guide_games_all(&*guide, &std::collections::HashSet::new(), now).unwrap();
            let on = games.iter().map(|g| {
                let on: Vec<String> = g.channels.iter().map(|c| c.channel_id.clone()).collect();
                on.join(",")
            });
            on.collect::<Vec<_>>()
        };
        assert_eq!(games(&[]), ["1"]);
        assert_eq!(games(&[("2", Some("1"))]), ["1,2"]);
        assert_eq!(games(&[("1", None), ("2", Some("1"))]), ["2"]);
        assert!(games(&[("1", Some("3"))]).is_empty());
    }

    fn body_bytes(body: Body) -> Vec<u8> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(body.collect()).unwrap().to_bytes().to_vec()
    }

    /// Every request of rust/tests/cases/guide.json (gen-guide.ts), in order, against the stored
    /// guides it sets.
    #[test]
    fn answers_match_nodes_routes() {
        let dir = portalcast_base::testing::cases();
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("guide.json")).unwrap())
                .unwrap();
        let stamp = Stamp {
            iptv: "online".into(),
            ..Default::default()
        };
        let (mut answered, mut left) = (0, 0);
        for scenario in data["scenarios"].as_array().unwrap() {
            let name = scenario["name"].as_str().unwrap();
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            let guides = Guides::default();
            for step in scenario["steps"].as_array().unwrap() {
                if let Some(set) = step.get("set") {
                    conn.execute_batch(
                        "DELETE FROM epg_cache; DELETE FROM config_profiles; DELETE FROM channels; DELETE FROM content_overrides;",
                    )
                    .unwrap();
                    fill(&conn, &set["tables"]);
                    continue;
                }
                let ask = &step["ask"];
                let label = format!("{name}: {}", ask["name"].as_str().unwrap());
                let url = ask["url"].as_str().unwrap();
                let (path, query) = match url.split_once('?') {
                    Some((p, q)) => (p, Some(q)),
                    None => (url, None),
                };
                let mut headers = HeaderMap::new();
                for (k, v) in ask["headers"].as_object().unwrap() {
                    headers.insert(
                        HeaderName::from_bytes(k.as_bytes()).unwrap(),
                        HeaderValue::from_str(v.as_str().unwrap()).unwrap(),
                    );
                }
                let http = api::Asked {
                    method: &Method::GET,
                    headers: &headers,
                    secure: false,
                };
                let at = ask["at"].as_u64().unwrap();
                let got = Asked::read(&Method::GET, path, query)
                    .and_then(|asked| guides.answer(&conn, &asked, &http, Some(&stamp), at));
                if ask["left"].as_bool().unwrap() {
                    assert!(got.is_none(), "{label}: left to Node");
                    left += 1;
                    continue;
                }
                let got = got.unwrap_or_else(|| panic!("{label}: answered"));
                let want = &ask["answer"];
                assert_eq!(
                    u64::from(got.status().as_u16()),
                    want["status"].as_u64().unwrap(),
                    "{label}"
                );
                let mut got_headers: BTreeMap<String, String> = got
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap().to_string()))
                    .collect();
                let mut want_headers: BTreeMap<String, String> = want["headers"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                    .collect();
                got_headers.remove("x-iptv");
                for h in [&mut got_headers, &mut want_headers] {
                    h.remove("connection");
                    h.remove("transfer-encoding");
                    if h.contains_key("content-encoding") {
                        h.remove("content-length");
                    }
                }
                assert_eq!(got_headers, want_headers, "{label}");
                let encoding = got_headers.get("content-encoding").cloned();
                let bytes = body_bytes(got.into_body());
                let mut text = String::new();
                match encoding.as_deref() {
                    Some("gzip") => {
                        flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut text)
                    }
                    Some("deflate") => {
                        flate2::read::ZlibDecoder::new(&bytes[..]).read_to_string(&mut text)
                    }
                    _ => (&bytes[..]).read_to_string(&mut text),
                }
                .unwrap();
                let expected = match want["body"].as_str() {
                    Some(body) => body.to_string(),
                    None => {
                        let packed = lenient_base64(want["gz"].as_str().unwrap());
                        let mut out = String::new();
                        flate2::read::GzDecoder::new(&packed[..])
                            .read_to_string(&mut out)
                            .unwrap();
                        out
                    }
                };
                assert_eq!(text, expected, "{label}");
                answered += 1;
            }
        }
        assert!(
            answered >= 150 && left >= 11,
            "{answered} answered, {left} left"
        );
    }
}
