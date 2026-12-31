//! The guide download: content/epg.ts `fetchAndCacheEpg` (59-269), content/guideWait.ts, the guide's
//! storage in infra/storage.ts (222-268) and the due check of services/BackgroundJobService.ts (44-82).
//! rust/tests/cases/guide-download.json is recorded from Node's own functions (gen-guide-download.ts).
//!
//! One refresh asks the provider for each channel's programmes (op `epg`, one at a time, five to a
//! batch with a pause between), keeps each answer as one packed text per channel (never as parsed
//! objects), and replaces the profile's stored guide in one transaction. A bad or missing answer never
//! replaces a good guide: a channel the provider refuses twice keeps the programmes it had, a guide
//! most of whose channels were refused is stored as 5 hours old (and not at all when nobody answered),
//! a failed store leaves the old rows.
//!
//! A channel whose own guide nobody sees, by an admin's choice (guide_choice.rs `unseen`), is not asked for, by
//! hand neither, and keeps the programmes it had, so that taking the choice back shows them at once. A guide in
//! memory (`local`) costs no question: there all are asked. One that is shown on another channel is asked for also
//! where the group filter leaves its own channel out. A refresh takes long: the choices are read again at its end,
//! and what came into use meanwhile is asked for then. In between, `fetch_due` asks for such a guide alone.
//!
//! Differences from Node, on purpose:
//! - A channel refused twice keeps every programme of the stored guide's row (read back from it, only
//!   those channels), where Node keeps the running and upcoming ones from the served guide (a window,
//!   and none at all when the guide is over 12 hours old). Ended programmes are dropped when the guide
//!   is served, so apps see no difference.
//! - An answer with no `js`, or a false one (`{}`, `{"js":false}`, `null`), is a refusal; Node stores [] for
//!   the channel, marked `differs` in the recording.
//! - When channels were asked and none has programmes, the stored guide stays (`End::Kept`); in Node only while it has
//!   programmes that have not ended. As long as it has, neither notes a channel as one without a guide: after two such
//!   refreshes all would be left out. The next try comes after the 6 hours of any refresh (`Waits::empty`).
//!   A refresh that leaves every channel out stores nothing either.
//! - The profile's slot is taken once; a change at any question or answer, or before a store, is an `Err` and
//!   nothing is stored.
//! - A failed store sets the first wait (Node clears it first), so the next check does not start over.
//! - A database error reading the old programmes is an `Err`, not "no programmes".
//! - No channels (none listed, or none in the group filter): nothing is stored and `epg_empty_*` stays
//!   (`End::NoChannels`). Node stores an empty guide as fresh, which replaces a good one.
//! - An answer Node would take as an error without being one (`null`) is refused as Node does; a read
//!   of `epg_empty_*` that fails leaves the stored state alone instead of overwriting it with a new one.
//! - The store is retried when the database is busy (Node's `withBusyRetry`), with the waits passed in.
//! - Answers are told apart by `Reply` only: "away" is `Down` or `Paused`; a slot that is not the
//!   source's own (the profile was switched meanwhile) is a refusal. A slot Node did not tell is accepted.
//! - Time: `Pace::now_ms` (wall clock) gives the stored times; the waits after a mostly refused refresh
//!   use `mono`, a clock of its own that only goes on (Node's `monotonicMs`).
//! - Needs, in Cargo.toml: `serde = "1"` (already built for serde_json) and serde_json's `raw_value`
//!   feature, to copy a channel's programmes as written out of a stream.

#![allow(dead_code)] // wired by the lead

use crate::guide_choice::{self, Choices};
use crate::js_json::{JsObject, falsy, value_of};
use crate::list_source::{ListSource, NO_SLOT, Pace, Reply};
use crate::list_store;
use crate::provider_ids::portal_id;
use crate::time::{is_within, parse_sequelize_date, sequelize_date};
use flate2::Compression;
use flate2::read::{DeflateDecoder, MultiGzDecoder};
use flate2::write::{DeflateEncoder, GzEncoder};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// BackgroundJobService.ts EPG_UPDATE_INTERVAL_MS: a guide older than this is due.
pub const UPDATE_INTERVAL_MS: u64 = 6 * 3_600_000;
/// BackgroundJobService.ts IDLE_THRESHOLD_MS: what `idle` means to the provider's `isIdle`.
pub const IDLE_MS: u64 = 2 * 60_000;
/// epgServe.ts STALE_MS: the guide's stamp is none when the stored guide is older.
pub const STALE_MS: u64 = 12 * 3_600_000;
/// epg.ts REFUSED_AGE_MS.
const REFUSED_AGE_MS: u64 = 5 * 3_600_000;
/// epg.ts CONCURRENCY_LIMIT: channels to a batch.
const BATCH: usize = 5;
/// epg.ts EMPTY_IN_A_ROW.
const EMPTY_IN_A_ROW: u64 = 2;
/// epg.ts KEEP_PLAIN_BELOW: texts shorter than this are kept as they are, longer ones deflated.
const KEEP_PLAIN_BELOW: usize = 200;
/// guideWait.ts FIRST_MS and LONGEST_MS.
const FIRST_WAIT_MS: u64 = 30 * 60_000;
const LONGEST_WAIT_MS: u64 = 3 * 60 * 60_000;
/// guideWait.ts ASKED_LATELY_MS: a guide that is due is not asked for sooner after the channel's last question.
const ASKED_LATELY_MS: u64 = 30 * 60_000;
/// withBusyRetry: tries, and the wait after the n-th.
const STORE_TRIES: u32 = 6;
const STORE_WAIT_MS: u64 = 3000;
/// The provider's op for one channel's guide.
const OP: &str = "epg";

/// What a refresh needs besides the database and the provider.
#[derive(Clone, Debug, Default)]
pub struct Knobs {
    /// Setting `epgBatchDelayMs`.
    pub batch_delay_ms: u64,
    /// `epgEmptyRecheckHours` in ms; 0 asks every channel every time.
    pub recheck_ms: u64,
    /// The group filter (`initialConfig.groups`); empty: every channel.
    pub groups: Vec<String>,
    /// The provider's `localGuide`: its guide is in memory, no pause between batches.
    pub local: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The guide was stored. `asked`: channels asked; `skipped`: left out as empty or as not shown; `refused`:
    /// refused at first.
    Stored {
        asked: usize,
        skipped: usize,
        refused: usize,
    },
    /// Mostly refused and nobody answered: the stored guide is as it was.
    Kept,
    /// No channel to ask for: nothing was changed.
    NoChannels,
}

/// guideWait.ts: the wait after a refresh that was mostly refused, per profile, in memory.
#[derive(Default)]
pub struct Waits(
    Mutex<HashMap<Option<i64>, (u32, u64)>>,
    /// When each channel was asked for last.
    Mutex<HashMap<(Option<i64>, String), u64>>,
);

impl Waits {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Option<i64>, (u32, u64)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `guideWaitOver`: no wait, or its time has come (`mono`: a clock that only goes on).
    pub fn over(&self, profile: Option<i64>, mono: u64) -> bool {
        self.lock().get(&profile).is_none_or(|w| mono >= w.1)
    }

    /// `guideRefused`: `away`: the provider could not be asked (a try then costs it next to nothing, so
    /// the wait stays at its first length).
    pub fn refused(&self, profile: Option<i64>, away: bool, mono: u64) {
        let mut waits = self.lock();
        let in_a_row = if away {
            0
        } else {
            waits.get(&profile).map_or(0, |w| w.0).saturating_add(1)
        };
        let doubled = FIRST_WAIT_MS << in_a_row.saturating_sub(1).min(10);
        waits.insert(profile, (in_a_row, mono + doubled.min(LONGEST_WAIT_MS)));
    }

    /// `guideEmpty`: every answer was empty; the next try comes when the one after a good refresh would.
    pub fn empty(&self, profile: Option<i64>, mono: u64) {
        self.lock().insert(profile, (0, mono + UPDATE_INTERVAL_MS));
    }

    /// `guideRefreshed`.
    pub fn refreshed(&self, profile: Option<i64>) {
        self.lock().remove(&profile);
    }

    /// `forgetGuideWaits`: an admin's action; the next check may try at once.
    pub fn forget(&self) {
        self.lock().clear();
        self.last_asked().clear();
    }

    fn last_asked(&self) -> std::sync::MutexGuard<'_, HashMap<(Option<i64>, String), u64>> {
        self.1.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `guideAsked`: the provider was asked for this channel, whatever it said.
    fn asked(&self, profile: Option<i64>, channel: &str, mono: u64) {
        self.last_asked()
            .insert((profile, channel.to_string()), mono);
    }

    /// `askedLately`: in the last half hour, by a refresh or alone.
    fn asked_lately(&self, profile: Option<i64>, channel: &str) -> bool {
        self.last_asked()
            .contains_key(&(profile, channel.to_string()))
    }

    /// `forgetOldQuestions`.
    fn forget_old_questions(&self, mono: u64) {
        self.last_asked()
            .retain(|_, at| mono.saturating_sub(*at) < ASKED_LATELY_MS);
    }
}

/// `checkAndUpdateEpg`: a refresh nobody asked for starts when there is no stamp or it is over 6 hours
/// old, the wait is over, and the provider is idle. `stored_at`: the stored guide's time, none when
/// there is no guide or it is older than `STALE_MS` (epgServe.ts epgGuideStamp). A guide from a time
/// still to come (the clock was set back) is old too.
pub fn is_due(stored_at: Option<u64>, now: u64, waits_over: bool, idle: bool) -> bool {
    let old = stored_at.is_none_or(|at| !is_within(now, at, UPDATE_INTERVAL_MS + 1));
    old && waits_over && idle
}

/// epg.ts `mostRefused`.
pub fn most_refused(refused: usize, asked: usize) -> bool {
    refused * 2 > asked
}

// ---- keys in the order JavaScript gives an object ----

/// A key `Object.keys` puts first, as its number.
fn index_of(key: &str) -> Option<u64> {
    let canonical =
        key == "0" || (!key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()));
    if !canonical || key.is_empty() || key.len() > 10 {
        return None;
    }
    key.parse().ok().filter(|n| *n <= 4_294_967_294)
}

/// The positions of `keys` in `Object.keys` order: whole numbers first, ascending, then the rest as given.
fn js_order(keys: &[&str]) -> Vec<usize> {
    let mut numbers: Vec<(u64, usize)> = Vec::new();
    let mut rest = Vec::new();
    for (at, key) in keys.iter().enumerate() {
        match index_of(key) {
            Some(n) => numbers.push((n, at)),
            None => rest.push(at),
        }
    }
    numbers.sort_by_key(|(n, _)| *n);
    numbers.into_iter().map(|(_, at)| at).chain(rest).collect()
}

fn json_key(key: &str) -> String {
    serde_json::to_string(key).unwrap_or_default()
}

// ---- the guide, one packed text per channel ----

struct Slot {
    key: String,
    at: usize,
    len: usize,
    deflated: bool,
}

/// One channel's programmes as `Pieces` holds them: plain when short, deflated when long.
struct Packed {
    bytes: Vec<u8>,
    deflated: bool,
}

fn pack(text: &str) -> Packed {
    let deflated = text.len() >= KEEP_PLAIN_BELOW;
    let bytes = if deflated {
        let mut z = DeflateEncoder::new(Vec::new(), Compression::new(1));
        // Writing to a Vec cannot fail.
        let _ = z.write_all(text.as_bytes());
        z.finish().unwrap_or_default()
    } else {
        text.as_bytes().to_vec()
    };
    Packed { bytes, deflated }
}

/// `JSON.stringify` of an object keyed by channel id, built one channel at a time (epg.ts GuidePieces):
/// each channel's programmes as JSON text in one arena, deflated when long.
#[derive(Default)]
struct Pieces {
    arena: Vec<u8>,
    slots: Vec<Slot>,
    index: HashMap<String, usize>,
}

impl Pieces {
    /// `data[id] = programmes`: a key keeps the place of its first assignment; the last value wins.
    fn set(&mut self, id: &str, text: &str) {
        // On a plain object this sets the prototype and is not written.
        if id == "__proto__" {
            return;
        }
        let at = self.arena.len();
        let deflated = text.len() >= KEEP_PLAIN_BELOW;
        if deflated {
            let mut z = DeflateEncoder::new(&mut self.arena, Compression::new(1));
            // Writing to a Vec cannot fail.
            let _ = z.write_all(text.as_bytes());
            let _ = z.finish();
        } else {
            self.arena.extend_from_slice(text.as_bytes());
        }
        let len = self.arena.len() - at;
        match self.index.get(id) {
            Some(&slot) => {
                let slot = &mut self.slots[slot];
                (slot.at, slot.len, slot.deflated) = (at, len, deflated);
            }
            None => {
                self.index.insert(id.to_string(), self.slots.len());
                self.slots.push(Slot {
                    key: id.to_string(),
                    at,
                    len,
                    deflated,
                });
            }
        }
    }

    /// A text packed by `pack`, set as `set` sets its own.
    fn set_packed(&mut self, id: &str, held: &Packed) {
        if id == "__proto__" {
            return;
        }
        let at = self.arena.len();
        self.arena.extend_from_slice(&held.bytes);
        let (len, deflated) = (held.bytes.len(), held.deflated);
        match self.index.get(id) {
            Some(&slot) => {
                let slot = &mut self.slots[slot];
                (slot.at, slot.len, slot.deflated) = (at, len, deflated);
            }
            None => {
                self.index.insert(id.to_string(), self.slots.len());
                self.slots.push(Slot {
                    key: id.to_string(),
                    at,
                    len,
                    deflated,
                });
            }
        }
    }

    /// What is held, in bytes.
    fn bytes(&self) -> usize {
        self.arena.len()
    }

    /// The guide's JSON text, gzipped, through a stream: the whole text never exists at once.
    fn gzip(&self) -> std::io::Result<Vec<u8>> {
        let mut z = GzEncoder::new(Vec::new(), Compression::default());
        z.write_all(b"{")?;
        let keys: Vec<&str> = self.slots.iter().map(|s| s.key.as_str()).collect();
        let mut text = Vec::new();
        for (n, at) in js_order(&keys).into_iter().enumerate() {
            let slot = &self.slots[at];
            z.write_all(
                format!("{}{}:", if n == 0 { "" } else { "," }, json_key(&slot.key)).as_bytes(),
            )?;
            let bytes = &self.arena[slot.at..slot.at + slot.len];
            if slot.deflated {
                text.clear();
                DeflateDecoder::new(bytes).read_to_end(&mut text)?;
                z.write_all(&text)?;
            } else {
                z.write_all(bytes)?;
            }
        }
        z.write_all(b"}")?;
        z.finish()
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut push = |n: u32, chars: usize| {
        for i in 0..4 {
            out.push(if i < chars {
                ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char
            } else {
                '='
            });
        }
    };
    let (whole, rest) = bytes.as_chunks::<3>();
    for c in whole {
        push(u32::from_be_bytes([0, c[0], c[1], c[2]]), 4);
    }
    match rest {
        [a] => push(u32::from(*a) << 16, 2),
        [a, b] => push((u32::from(*a) << 16) | (u32::from(*b) << 8), 3),
        _ => {}
    }
    out
}

// ---- reading the stored guide back, one channel at a time ----

/// Node's `Buffer.from(text, "base64")` as a stream: both alphabets, anything else skipped, the first `=` ends it.
struct Base64<'a> {
    src: &'a [u8],
    at: usize,
    n: u32,
    bits: u32,
}

impl<'a> Base64<'a> {
    fn new(text: &'a str) -> Self {
        Base64 {
            src: text.as_bytes(),
            at: 0,
            n: 0,
            bits: 0,
        }
    }
}

impl Read for Base64<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut written = 0;
        while written < buf.len() {
            let Some(&c) = self.src.get(self.at) else {
                break;
            };
            self.at += 1;
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                b'=' => {
                    self.at = self.src.len();
                    break;
                }
                _ => continue,
            };
            self.n = (self.n << 6) | u32::from(v);
            self.bits += 6;
            if self.bits >= 8 {
                self.bits -= 8;
                buf[written] = (self.n >> self.bits) as u8;
                written += 1;
                self.n &= (1 << self.bits) - 1;
            }
        }
        Ok(written)
    }
}

/// The stored guide's JSON text as a stream: the data column unpacked (base64, gzip), or as it is when
/// it is no gzip (the old uncompressed rows).
fn stored_reader(data: &str) -> Box<dyn Read + '_> {
    let mut probe = [0u8; 2];
    if Base64::new(data).read_exact(&mut probe).is_ok() && probe == [0x1f, 0x8b] {
        Box::new(MultiGzDecoder::new(Base64::new(data)))
    } else {
        Box::new(data.as_bytes())
    }
}

/// Walks the members of a JSON object: `found(key, value text as written)` for each whose key `want` accepts.
struct Members<'a> {
    want: &'a mut dyn FnMut(&str) -> bool,
    found: &'a mut dyn FnMut(String, String),
}

impl<'de> serde::de::Visitor<'de> for Members<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if (self.want)(&key) {
                let value: Box<serde_json::value::RawValue> = map.next_value()?;
                (self.found)(key, value.get().to_string());
            } else {
                map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

/// The members of a JSON object read from `from` as a stream (serde_json): `found(key, value text)` for
/// each member whose key `want` accepts (a key given twice is found twice); the others are skipped
/// without being held. None: it is no object, or not JSON as far as it was read.
fn members(
    from: &mut dyn Read,
    want: &mut dyn FnMut(&str) -> bool,
    found: &mut dyn FnMut(String, String),
) -> Option<()> {
    let reader = std::io::BufReader::with_capacity(64 * 1024, from);
    serde::Deserializer::deserialize_map(
        &mut serde_json::Deserializer::from_reader(reader),
        Members { want, found },
    )
    .ok()
}

// ---- channels without a guide (epg_empty_*) ----

/// What is stored for a channel: the number of empty answers in a row and when it was last asked; any
/// other form is kept as it is and never taken as a reason to skip.
enum Entry {
    Pair(u64, u64),
    Raw(String),
}

/// `epg_empty_<profile>`: channel id -> entry, in the order a JavaScript object keeps them.
#[derive(Default)]
struct Empty {
    slots: Vec<Option<(String, Entry)>>,
    index: HashMap<String, usize>,
}

impl Empty {
    fn parse(text: &str) -> Option<Empty> {
        let mut empty = Empty::default();
        members(&mut text.as_bytes(), &mut |_| true, &mut |key, value| {
            let entry = match serde_json::from_str::<Value>(&value) {
                Ok(Value::Array(pair)) if pair.len() == 2 => {
                    match (pair[0].as_u64(), pair[1].as_u64()) {
                        (Some(n), Some(at)) => Entry::Pair(n, at),
                        _ => Entry::Raw(value),
                    }
                }
                _ => Entry::Raw(value),
            };
            empty.put(&key, entry);
        })?;
        Some(empty)
    }

    fn put(&mut self, id: &str, entry: Entry) {
        match self.index.get(id) {
            Some(&at) => self.slots[at] = Some((id.to_string(), entry)),
            None => {
                self.index.insert(id.to_string(), self.slots.len());
                self.slots.push(Some((id.to_string(), entry)));
            }
        }
    }

    fn get(&self, id: &str) -> Option<&Entry> {
        let at = *self.index.get(id)?;
        self.slots[at].as_ref().map(|(_, e)| e)
    }

    fn remove(&mut self, id: &str) {
        if let Some(at) = self.index.remove(id) {
            self.slots[at] = None;
        }
    }

    /// epg.ts `skipEmpty`: no guide at the last answers, asked less than `recheck_ms` ago.
    fn skip(&self, id: &str, recheck_ms: u64, now: u64) -> bool {
        match self.get(id) {
            Some(&Entry::Pair(n, at)) => {
                recheck_ms > 0 && n >= EMPTY_IN_A_ROW && is_within(now, at, recheck_ms)
            }
            _ => false,
        }
    }

    /// epg.ts `noteAnswer`: a guide clears the channel's run, an empty answer extends it.
    fn note(&mut self, id: &str, has_programmes: bool, now: u64) {
        if has_programmes {
            self.remove(id);
        } else {
            let n = match self.get(id) {
                Some(&Entry::Pair(n, _)) => n,
                _ => 0,
            };
            self.put(id, Entry::Pair(n.saturating_add(1), now));
        }
    }

    /// Channels no longer listed are forgotten.
    fn keep_listed(&mut self, listed: &HashSet<&str>) {
        let gone: Vec<String> = self
            .slots
            .iter()
            .flatten()
            .filter(|(k, _)| !listed.contains(k.as_str()))
            .map(|(k, _)| k.clone())
            .collect();
        for id in gone {
            self.remove(&id);
        }
    }

    /// `JSON.stringify` of the object.
    fn to_json(&self) -> String {
        let live: Vec<&(String, Entry)> = self.slots.iter().flatten().collect();
        let keys: Vec<&str> = live.iter().map(|(k, _)| k.as_str()).collect();
        let mut out = String::from("{");
        for (n, at) in js_order(&keys).into_iter().enumerate() {
            let (key, entry) = live[at];
            if n > 0 {
                out.push(',');
            }
            out.push_str(&json_key(key));
            out.push(':');
            match entry {
                Entry::Pair(n, at) => out.push_str(&format!("[{n},{at}]")),
                Entry::Raw(text) => out.push_str(text),
            }
        }
        out.push('}');
        out
    }
}

fn empty_key(profile: Option<i64>) -> String {
    match profile {
        Some(p) => format!("epg_empty_{p}"),
        None => "epg_empty_none".to_string(),
    }
}

// ---- the database ----

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(e) => Err(e.to_string()),
    }
}

fn open(db: &Path) -> Result<Connection, String> {
    crate::db::open(db).map_err(|e| format!("the database could not be opened: {e}"))
}

/// readChannels: the id without its profile (`^\d+_`).
fn bare_id(id: &str) -> &str {
    let digits = id.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && id.as_bytes().get(digits) == Some(&b'_') {
        &id[digits + 1..]
    } else {
        id
    }
}

/// Whose guides are needed.
struct Plan {
    /// The channels, in the table's order: the profile's (all when there is none), narrowed to the groups when there
    /// are any, and those whose guide is shown on one of them.
    listed: Vec<String>,
    /// Of any channels, those whose own guide nobody sees.
    unseen: HashSet<String>,
    /// Those whose own guide is shown on another.
    sources: HashSet<String>,
}

fn plan_of(db: &Path, profile: Option<i64>, k: &Knobs) -> Result<Plan, String> {
    let c = open(db)?;
    let groups = &k.groups;
    let wanted: HashSet<&str> = groups.iter().map(String::as_str).collect();
    let genre_ok: HashMap<String, bool> = if groups.is_empty() {
        HashMap::new()
    } else {
        list_store::genres(&c, "channel", profile)
            .map_err(|e| format!("the genres could not be read: {e}"))?
            .into_iter()
            .map(|g| {
                let ok = g
                    .title
                    .as_str()
                    .is_some_and(|t| !t.is_empty() && wanted.contains(t));
                (g.id, ok)
            })
            .collect()
    };
    let sql = if profile.is_some() {
        "SELECT id, tv_genre_id FROM channels WHERE profileId = ?1 ORDER BY rowid"
    } else {
        "SELECT id, tv_genre_id FROM channels WHERE ?1 IS NULL ORDER BY rowid"
    };
    let mut statement = c.prepare(sql).map_err(|e| e.to_string())?;
    let mut rows = statement.query([profile]).map_err(|e| e.to_string())?;
    // Each with whether the groups have it.
    let mut all: Vec<(String, bool)> = Vec::new();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let ValueRef::Text(id) = row.get_ref(0).map_err(|e| e.to_string())? else {
            continue;
        };
        let id = bare_id(&String::from_utf8_lossy(id)).to_string();
        let is_in = groups.is_empty()
            || match row.get_ref(1).map_err(|e| e.to_string())? {
                ValueRef::Text(genre) => {
                    genre_ok.get(String::from_utf8_lossy(genre).as_ref()) == Some(&true)
                }
                _ => false,
            };
        all.push((id, is_in));
    }
    let choices = Choices::read(&c, profile)
        .map_err(|e| format!("the guides chosen could not be read: {e}"))?;
    let shown: HashSet<&str> = all
        .iter()
        .filter(|(_, is_in)| *is_in)
        .map(|(id, _)| id.as_str())
        .collect();
    let sources = choices.sources(|id| shown.contains(id));
    let owned = |ids: HashSet<&str>| ids.into_iter().map(String::from).collect::<HashSet<_>>();
    let unseen = if k.local {
        HashSet::new()
    } else {
        owned(choices.unseen(&sources))
    };
    let sources = owned(sources);
    let is_needed = |(id, is_in): &(String, bool)| *is_in || sources.contains(id);
    all.retain(is_needed);
    Ok(Plan {
        listed: all.into_iter().map(|(id, _)| id).collect(),
        unseen,
        sources,
    })
}

fn read_empty(db: &Path, key: &str) -> Result<Empty, String> {
    let c = open(db)?;
    let text: Option<Option<String>> = c
        .query_row(
            "SELECT value FROM system_config WHERE key = ?1",
            [key],
            |r| {
                Ok(match r.get_ref(0)? {
                    ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
                    _ => None,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(text
        .flatten()
        .and_then(|t| Empty::parse(&t))
        .unwrap_or_default())
}

fn write_empty(db: &Path, key: &str, value: &str, now: u64) -> Result<(), String> {
    let at = sequelize_date(now);
    open(db)?
        .execute(
            "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
            params![key, value, at],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The stored guide's time (epg_cache, newest of the profile's rows); None when there is none.
pub(crate) fn stored_stamp(db: &Path, profile: Option<i64>) -> Result<Option<u64>, String> {
    let text: Option<String> = open(db)?
        .query_row(
            "SELECT timestamp FROM epg_cache WHERE profileId IS ?1 ORDER BY timestamp DESC LIMIT 1",
            [profile],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(text.and_then(|t| parse_sequelize_date(&t)))
}

/// The programmes the stored guide holds for `wanted` channels, packed as they are read (a stream, so
/// only those channels are ever in memory, and never as plain text all at once). Empty when there is no
/// guide or its text cannot be read; a database error is an `Err`: refused channels must not become [].
fn old_programmes(
    db: &Path,
    profile: Option<i64>,
    wanted: &HashSet<String>,
) -> Result<HashMap<String, Packed>, String> {
    let data: Option<String> = open(db)?
        .query_row(
            "SELECT data FROM epg_cache WHERE profileId IS ?1 ORDER BY timestamp DESC LIMIT 1",
            [profile],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("the stored guide could not be read: {e}"))?;
    let Some(data) = data else {
        return Ok(HashMap::new());
    };
    let mut found = HashMap::new();
    let read = members(
        &mut *stored_reader(&data),
        &mut |key| wanted.contains(key),
        &mut |key, value| {
            found.insert(key, pack(&value));
        },
    );
    Ok(if read.is_some() {
        found
    } else {
        HashMap::new()
    })
}

/// Whether one of these programmes (JSON text) has not ended.
fn has_upcoming(programmes: &str, now_ms: u64) -> bool {
    let runs = |programme: &Value| {
        let stop = &programme["stop_timestamp"];
        let stop = stop.as_f64().or_else(|| stop.as_str()?.trim().parse().ok());
        stop.is_some_and(|stop| stop * 1000.0 > now_ms as f64)
    };
    value_of(programmes).is_ok_and(|all| all.as_array().is_some_and(|all| all.iter().any(runs)))
}

/// Whether the stored guide has a programme that has not ended (epg.ts hasProgrammesLeft).
fn has_programmes(db: &Path, profile: Option<i64>, now_ms: u64) -> Result<bool, String> {
    let data: Option<String> = open(db)?
        .query_row(
            "SELECT data FROM epg_cache WHERE profileId IS ?1 ORDER BY timestamp DESC LIMIT 1",
            [profile],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(data) = data else {
        return Ok(false);
    };
    let mut has = false;
    members(
        &mut *stored_reader(&data),
        &mut |_| true,
        &mut |_, value| {
            has = has || has_upcoming(&value, now_ms);
        },
    );
    Ok(has)
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// storage.ts storeEpgGzip: the profile's old rows go and the new one comes, in one transaction.
fn replace_guide(
    db: &Path,
    profile: Option<i64>,
    stamp: u64,
    data: &str,
    now: u64,
) -> Result<(), rusqlite::Error> {
    let mut c = crate::db::open(db)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM epg_cache WHERE profileId IS ?1", [profile])?;
    let at = sequelize_date(now);
    tx.execute(
        "INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![sequelize_date(stamp), data, profile, at],
    )?;
    tx.commit()
}

// ---- asking the provider ----

enum Got {
    /// The programmes as JSON text, and whether there are any (`programmes.length` is not 0).
    Programmes(String, bool),
    Refused {
        away: bool,
    },
}

/// What `epg.js || []` is, from what the provider's client gave (text as JSON.stringify wrote it).
fn programmes_of(given: &str) -> Got {
    // `epg.js` of null is an error: refused.
    if given == "null" {
        return Got::Refused { away: false };
    }
    // No `js`, or a false one (`{}`, `{"js":false}`): not an answer. Node stores [] for it as if the channel
    // had no guide; here it is a refusal, so that a provider that answers nothing replaces nothing.
    let js = JsObject::from_js(given).and_then(|o| o.get("js").map(str::to_string));
    let Some(text) = js.filter(|t| !falsy(t)) else {
        return Got::Refused { away: false };
    };
    // `.length` is there for an array and a text only.
    let has = (text.starts_with('[') && text != "[]") || text.starts_with('"');
    Got::Programmes(text, has)
}

const SWITCHED: &str = "the profile was switched while the guide was fetched";

/// One channel. `Err`: the profile is not the one the refresh began with (at the question, at the answer,
/// or by the answer's own slot): nothing of this refresh may be stored.
async fn ask_one<S: ListSource>(source: &S, id: &str, slot: u64) -> Result<Got, String> {
    if source.slot() != slot {
        return Err(SWITCHED.to_string());
    }
    let reply = source.ask(OP, json!({ "id": portal_id(id, slot) })).await;
    if source.slot() != slot {
        return Err(SWITCHED.to_string());
    }
    Ok(match reply {
        Reply::Ok(given) => {
            let other = |s: i64| u64::try_from(s).ok() != Some(slot);
            if slot != NO_SLOT && given.slot.is_some_and(other) {
                return Err(SWITCHED.to_string());
            }
            programmes_of(&given)
        }
        Reply::Down | Reply::Paused => Got::Refused { away: true },
        Reply::Failed(_) => Got::Refused { away: false },
    })
}

/// The day's time with its pauses, and milliseconds that never go back (for `Waits`).
pub struct Clocks<'a, P> {
    pub pace: &'a P,
    pub mono: &'a (dyn Fn() -> u64 + Send + Sync),
}

/// Fetches the guide of the profile's channels and stores it (epg.ts `fetchAndCacheEpg`). `full`: every
/// channel is asked, the ones known to have no guide too. `Err`: nothing was stored and `epg_empty_*`
/// is as it was. The caller keeps one refresh at a time and starts it when `is_due` (or by hand).
pub async fn refresh<S: ListSource, P: Pace>(
    db: &Path,
    source: &S,
    clocks: Clocks<'_, P>,
    profile: Option<i64>,
    full: bool,
    k: &Knobs,
    waits: &Waits,
) -> Result<End, String> {
    let Clocks { pace, mono } = clocks;
    // The profile this refresh is for: one slot, asked once.
    let slot = source.slot();
    let path: PathBuf = db.to_path_buf();
    let plan = || {
        let (path, k) = (path.clone(), k.clone());
        blocking(move || plan_of(&path, profile, &k))
    };
    let first = plan().await?;
    let listed = &first.listed;
    if listed.is_empty() {
        return Ok(End::NoChannels);
    }
    let key = empty_key(profile);
    let (mut empty, keep_empty) = {
        let (path, key) = (path.clone(), key.clone());
        match blocking(move || read_empty(&path, &key)).await {
            Ok(empty) => (empty, true),
            Err(_) => (Empty::default(), false),
        }
    };

    let fetch_now = pace.now_ms();
    let mut pieces = Pieces::default();
    let mut to_fetch: Vec<&str> = Vec::new();
    for id in listed {
        if first.unseen.contains(id) || (!full && empty.skip(id, k.recheck_ms, fetch_now)) {
            pieces.set(id, "[]");
        } else {
            to_fetch.push(id);
        }
    }

    // Channels refused (a failed sign-in, a 429 that outlasted the retries) are asked once more after
    // the rest; any still refused keep the programmes they had.
    let mut refused: Vec<&str> = Vec::new();
    let mut with_programmes = 0usize;
    for (n, batch) in to_fetch.chunks(BATCH).enumerate() {
        for &id in batch {
            let got = ask_one(source, id, slot).await?;
            waits.asked(profile, id, mono());
            match got {
                Got::Programmes(text, has) => {
                    with_programmes += usize::from(has);
                    empty.note(id, has, pace.now_ms());
                    pieces.set(id, &text);
                }
                Got::Refused { .. } => {
                    refused.push(id);
                    pieces.set(id, "[]");
                }
            }
        }
        if k.batch_delay_ms > 0 && !k.local && (n + 1) * BATCH < to_fetch.len() {
            pace.wait(k.batch_delay_ms).await;
        }
    }

    let mut kept: Vec<&str> = Vec::new();
    let mut away = 0;
    for &id in &refused {
        let got = ask_one(source, id, slot).await?;
        waits.asked(profile, id, mono());
        match got {
            Got::Programmes(text, has) => {
                with_programmes += usize::from(has);
                pieces.set(id, &text);
                empty.note(id, has, pace.now_ms());
            }
            Got::Refused { away: gone } => {
                kept.push(id);
                away += usize::from(gone);
            }
        }
    }

    // What an admin chose meanwhile. What cannot be read again is as it was.
    let last = plan().await.ok();
    let last = last.as_ref().unwrap_or(&first);
    let was_listed: HashSet<&str> = listed.iter().map(String::as_str).collect();
    let was_asked: HashSet<&str> = to_fetch.iter().copied().collect();
    let mut not_shown: Vec<&str> = Vec::new();
    let (mut asked, mut counted) = (to_fetch.len(), listed.len());
    let mut late_refused = 0;
    for id in &last.listed {
        let is_new = !was_listed.contains(id.as_str());
        if was_asked.contains(id.as_str()) || (is_new && !last.sources.contains(id)) {
            continue;
        }
        counted += usize::from(is_new);
        if last.unseen.contains(id) {
            not_shown.push(id);
            continue;
        }
        if !is_new && !first.unseen.contains(id) {
            continue; // left out as one without a guide
        }
        pieces.set(id, "[]");
        if !full && empty.skip(id, k.recheck_ms, fetch_now) {
            continue;
        }
        asked += 1;
        let got = ask_one(source, id, slot).await?;
        waits.asked(profile, id, mono());
        match got {
            Got::Programmes(text, has) => {
                with_programmes += usize::from(has);
                pieces.set(id, &text);
                empty.note(id, has, pace.now_ms());
            }
            Got::Refused { away: gone } => {
                late_refused += 1;
                kept.push(id);
                away += usize::from(gone);
            }
        }
    }
    let skipped = counted - asked;
    if !kept.is_empty() || !not_shown.is_empty() {
        let as_before = || kept.iter().chain(&not_shown);
        let (path, wanted) = (
            path.clone(),
            as_before().map(|id| id.to_string()).collect::<HashSet<_>>(),
        );
        let old = blocking(move || old_programmes(&path, profile, &wanted)).await?;
        for id in as_before() {
            match old.get(*id) {
                Some(held) => pieces.set_packed(id, held),
                None => pieces.set(id, "[]"),
            }
        }
    }

    let failed = most_refused(kept.len(), asked);
    // Not one channel has programmes (`{"js":[]}` for all, or all left out): nothing worth replacing the
    // guide with.
    let nothing = with_programmes == 0;
    let now = pace.now_ms();
    let outcome: Result<bool, String> = async {
        // Noted before anything that can fail: a refused refresh is not begun again at each check.
        if failed {
            waits.refused(profile, most_refused(away, kept.len()), mono());
        } else if nothing && asked > 0 {
            waits.empty(profile, mono());
        }
        let stamp = if failed {
            let path = path.clone();
            let older = blocking(move || stored_stamp(&path, profile))
                .await?
                .unwrap_or(0);
            older.max(now.saturating_sub(REFUSED_AGE_MS))
        } else {
            now
        };
        // Not one answer, or nothing but empty ones: the stored guide stays as it is.
        let stored = !nothing && (kept.len() < asked || !failed);
        if stored {
            let packed = blocking(move || {
                let gz = pieces
                    .gzip()
                    .map_err(|e| format!("the guide could not be packed: {e}"))?;
                drop(pieces);
                Ok(base64(&gz))
            })
            .await?;
            let data: Arc<str> = packed.into();
            let mut tries = 1;
            loop {
                // Packing takes seconds, a busy database longer.
                if source.slot() != slot {
                    return Err(SWITCHED.to_string());
                }
                let (path, data) = (path.clone(), Arc::clone(&data));
                let at = pace.now_ms();
                let done = match tokio::task::spawn_blocking(move || {
                    replace_guide(&path, profile, stamp, &data, at)
                })
                .await
                {
                    Ok(done) => done.map_err(|e| (is_busy(&e), e.to_string())),
                    Err(e) => Err((false, e.to_string())),
                };
                match done {
                    Ok(()) => break,
                    Err((true, _)) if tries < STORE_TRIES => {
                        pace.wait(STORE_WAIT_MS * u64::from(tries)).await;
                        tries += 1;
                    }
                    Err((_, e)) => return Err(format!("the guide could not be stored: {e}")),
                }
            }
            // Cleared only once the guide is stored.
            if !failed {
                waits.refreshed(profile);
            }
        }
        Ok(stored)
    }
    .await;
    let stored = match outcome {
        Ok(stored) => stored,
        Err(e) => {
            // A store that cannot succeed (a full disk) must not restart the whole download at each check.
            if !failed && !nothing && e != SWITCHED {
                waits.refused(profile, false, mono());
            }
            return Err(e);
        }
    };

    // Answers, and every one empty: more likely the provider's trouble than the end of a guide there was.
    let is_hollow = nothing && kept.len() < asked && {
        let path = path.clone();
        blocking(move || has_programmes(&path, profile, now))
            .await
            .unwrap_or(true)
    };
    if keep_empty && !is_hollow {
        let all = listed.iter().chain(&last.listed);
        empty.keep_listed(&all.map(String::as_str).collect());
        let (value, at) = (empty.to_json(), pace.now_ms());
        // Not kept: asked again next time, nothing else.
        let _ = blocking(move || write_empty(&path, &key, &value, at)).await;
    }
    Ok(if stored {
        End::Stored {
            asked,
            skipped,
            refused: refused.len() + late_refused,
        }
    } else {
        End::Kept
    })
}

/// The stored guide with other programmes for some channels: a new row with the old one's time, so that the next
/// refresh comes when it would. False: the guide is another one by now, and nothing is changed.
fn put_into_guide(
    db: &Path,
    profile: Option<i64>,
    answers: &[(String, String)],
    now: u64,
) -> Result<bool, String> {
    let mut c = open(db)?;
    let row: Option<(i64, String, String)> = c
        .query_row(
            "SELECT id, timestamp, data FROM epg_cache WHERE profileId IS ?1 ORDER BY timestamp DESC LIMIT 1",
            [profile],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((id, stamp, data)) = row else {
        return Ok(false);
    };
    let mut pieces = Pieces::default();
    members(
        &mut *stored_reader(&data),
        &mut |_| true,
        &mut |key, value| {
            pieces.set(&key, &value);
        },
    )
    .ok_or("the stored guide could not be read")?;
    drop(data);
    for (channel, programmes) in answers {
        pieces.set(channel, programmes);
    }
    let packed = pieces.gzip().map_err(|e| e.to_string())?;
    drop(pieces);
    let data = base64(&packed);
    let at = sequelize_date(now);
    let mut store = || -> rusqlite::Result<bool> {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute("DELETE FROM epg_cache WHERE id = ?1", [id])? == 0 {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![stamp, data, profile, at],
        )?;
        tx.commit()?;
        Ok(true)
    };
    store().map_err(|e| format!("the guide could not be stored: {e}"))
}

/// Asks for the guides that came back into use (guide_choice.rs `due`) and have no programme left: one question
/// each. Not while the wait after a refused refresh goes on, nor within half an hour of the channel's last question,
/// whoever asked it: such a channel stays due, as one the provider refuses. An empty answer settles it, and does not
/// count towards leaving the channel out as one without a guide. Whether the stored guide changed. The caller keeps
/// this and a refresh apart.
pub async fn fetch_due<S: ListSource, P: Pace>(
    db: &Path,
    source: &S,
    clocks: Clocks<'_, P>,
    profile: Option<i64>,
    k: &Knobs,
    waits: &Waits,
) -> Result<bool, String> {
    let Clocks { pace, mono } = clocks;
    waits.forget_old_questions(mono());
    if !waits.over(profile, mono()) {
        return Ok(false);
    }
    let slot = source.slot();
    let (path, key, now) = (db.to_path_buf(), empty_key(profile), pace.now_ms());
    let found = {
        let (path, key, k) = (path.clone(), key.clone(), k.clone());
        blocking(move || {
            let due = guide_choice::due(&open(&path)?, profile).map_err(|e| e.to_string())?;
            // Without a guide a refresh is due, which asks for these too.
            if due.is_empty() || stored_stamp(&path, profile)?.is_none() {
                return Ok(None);
            }
            let plan = plan_of(&path, profile, &k)?;
            let empty = read_empty(&path, &key)?;
            let data: String = open(&path)?
                .query_row(
                    "SELECT data FROM epg_cache WHERE profileId IS ?1 ORDER BY timestamp DESC LIMIT 1",
                    [profile],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            let mut has_some: HashSet<String> = HashSet::new();
            members(
                &mut *stored_reader(&data),
                &mut |id| due.iter().any(|one| one == id),
                &mut |id, programmes| {
                    if has_upcoming(&programmes, now) {
                        has_some.insert(id);
                    }
                },
            );
            let (ask, settled): (Vec<String>, Vec<String>) = due.into_iter().partition(|id| {
                plan.listed.contains(id)
                    && !plan.unseen.contains(id)
                    && !has_some.contains(id)
                    && !empty.skip(id, k.recheck_ms, now)
            });
            Ok(Some((ask, settled, empty)))
        })
        .await?
    };
    let Some((ask, mut settled, mut empty)) = found else {
        return Ok(false);
    };
    let mut answers: Vec<(String, String)> = Vec::new();
    for id in ask {
        if waits.asked_lately(profile, &id) {
            continue;
        }
        let got = ask_one(source, &id, slot).await?;
        waits.asked(profile, &id, mono());
        let Got::Programmes(text, has) = got else {
            continue;
        };
        if has {
            empty.note(&id, true, pace.now_ms());
            answers.push((id.clone(), text));
        }
        settled.push(id);
    }
    if source.slot() != slot {
        return Err(SWITCHED.to_string());
    }
    let at = pace.now_ms();
    blocking(move || {
        let has_answers = !answers.is_empty();
        if has_answers {
            if !put_into_guide(&path, profile, &answers, at)? {
                return Ok(false); // they stay due
            }
            write_empty(&path, &key, &empty.to_json(), at)?;
        }
        let c = open(&path)?;
        for id in &settled {
            guide_choice::forget_due(&c, profile, id).map_err(|e| e.to_string())?;
        }
        Ok(has_answers)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_door::Given;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn recorded() -> Value {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("guide-download.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// The stored guide's text, as the apps' side reads it.
    fn unpacked(data: &str) -> String {
        let mut text = String::new();
        stored_reader(data).read_to_string(&mut text).unwrap();
        text
    }

    fn pairs(text: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        members(&mut text.as_bytes(), &mut |_| true, &mut |k, v| {
            out.push((k, v))
        })
        .expect(text);
        out
    }

    #[derive(Debug, PartialEq)]
    enum Ev {
        Ask(String, u64),
        Wait(u64, u64),
    }

    /// The provider and the clock of a recorded case: answers by channel in the order asked, each
    /// question taking a second.
    struct Replay {
        clock: AtomicU64,
        begun: u64,
        replies: Mutex<HashMap<String, (Vec<Value>, usize)>>,
        events: Mutex<Vec<Ev>>,
        /// The profile's slot (a real one, not 0), and the question after which another profile is active.
        slot: AtomicU64,
        switch_after: usize,
        /// Where Rust asks again what Node asked once (a refusal Node takes as an answer): the last
        /// answer goes on.
        repeat: bool,
        /// What an admin chooses in the middle: after how many questions, the choices, and the database.
        during: Option<(usize, Value)>,
        db: Mutex<PathBuf>,
    }

    const SLOT: u64 = 5;

    impl Replay {
        fn new(case: &Value) -> Replay {
            let replies = case["answers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(id, list)| (id.clone(), (list.as_array().unwrap().clone(), 0)))
                .collect();
            let begun = case["now"].as_u64().unwrap();
            Replay {
                clock: AtomicU64::new(begun),
                begun,
                replies: Mutex::new(replies),
                events: Mutex::default(),
                slot: AtomicU64::new(SLOT),
                switch_after: usize::MAX,
                repeat: case["differs"] == true,
                during: case["during"]["after"]
                    .as_u64()
                    .map(|after| (after as usize, case["during"]["choices"].clone())),
                db: Mutex::default(),
            }
        }

        fn switching_after(mut self, questions: usize) -> Replay {
            self.switch_after = questions;
            self
        }

        fn events(&self) -> Vec<Ev> {
            std::mem::take(&mut *self.events.lock().unwrap())
        }
    }

    impl ListSource for Replay {
        async fn ask(&self, op: &'static str, args: Value) -> Reply {
            assert_eq!(op, "epg");
            assert_eq!(args.as_object().unwrap().len(), 1, "{args}");
            let id = args["id"].as_str().unwrap().to_string();
            let at = self.clock.load(Ordering::SeqCst) - self.begun;
            let asked = {
                let mut events = self.events.lock().unwrap();
                events.push(Ev::Ask(id.clone(), at));
                events.len()
            };
            if let Some((after, choices)) = &self.during
                && *after == asked
            {
                let c = Connection::open(&*self.db.lock().unwrap()).unwrap();
                for (channel, other) in choices.as_object().unwrap() {
                    if other == "own" {
                        guide_choice::own_guide(&c, channel).unwrap();
                    } else {
                        guide_choice::choose_guide(&c, channel, other.as_str(), 1).unwrap();
                    }
                }
            }
            if asked == self.switch_after {
                self.slot.store(SLOT + 1, Ordering::SeqCst);
            }
            let one = {
                let mut replies = self.replies.lock().unwrap();
                let (list, n) = replies
                    .get_mut(&id)
                    .unwrap_or_else(|| panic!("Rust asked for {id}, which Node did not"));
                let at = if self.repeat {
                    (*n).min(list.len() - 1)
                } else {
                    *n
                };
                let one = list
                    .get(at)
                    .unwrap_or_else(|| panic!("{id} asked more often than Node did"))
                    .clone();
                *n += 1;
                one
            };
            self.clock.fetch_add(1000, Ordering::SeqCst);
            match &one {
                Value::String(s) if s == "down" => Reply::Down,
                Value::String(_) => Reply::Paused,
                v if v.get("failed").is_some() => {
                    Reply::Failed(v["failed"].as_u64().map(|n| n as u16))
                }
                v => Reply::Ok(Given {
                    json: v["ok"].as_str().unwrap().to_string(),
                    slot: Some(SLOT as i64),
                }),
            }
        }

        fn slot(&self) -> u64 {
            self.slot.load(Ordering::SeqCst)
        }
    }

    impl Pace for Replay {
        fn now_ms(&self) -> u64 {
            self.clock.load(Ordering::SeqCst)
        }

        async fn wait(&self, ms: u64) {
            let at = self.clock.load(Ordering::SeqCst) - self.begun;
            self.events.lock().unwrap().push(Ev::Wait(ms, at));
            self.clock.fetch_add(ms, Ordering::SeqCst);
        }
    }

    fn knobs(case: &Value) -> Knobs {
        let k = &case["knobs"];
        Knobs {
            batch_delay_ms: k["batch_delay_ms"].as_u64().unwrap(),
            recheck_ms: k["recheck_ms"].as_u64().unwrap(),
            groups: k["groups"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g.as_str().unwrap().to_string())
                .collect(),
            local: k["local"] == true,
        }
    }

    fn events_of(case: &Value) -> Vec<Ev> {
        case["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| match e["ask"].as_str() {
                Some(id) => Ev::Ask(id.to_string(), e["at"].as_u64().unwrap()),
                None => Ev::Wait(e["wait"].as_u64().unwrap(), e["at"].as_u64().unwrap()),
            })
            .collect()
    }

    fn folder(name: &str) -> PathBuf {
        use std::sync::atomic::AtomicUsize;
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = crate::db::test_folder().join(format!(
            "pc-guide-download-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A database made from the schema and the case's tables as Node had them.
    fn install(dir: &Path, tables: &Value) -> PathBuf {
        let path = dir.join("database.db");
        let conn = crate::db::for_tests(&path);
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        portalcast_base::testing::fill(&conn, tables);
        path
    }

    /// The tables a refresh changes, as the case records them after.
    fn after_of(db: &Path) -> Value {
        let c = Connection::open(db).unwrap();
        let guides: Vec<Value> = c
            .prepare("SELECT timestamp, profileId, createdAt, updatedAt, data FROM epg_cache ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok(json!({
                    "timestamp": r.get::<_, String>(0)?,
                    "profileId": r.get::<_, Option<i64>>(1)?,
                    "createdAt": r.get::<_, String>(2)?,
                    "updatedAt": r.get::<_, String>(3)?,
                    "guide": unpacked(&r.get::<_, String>(4)?),
                }))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let config: Vec<Value> = c
            .prepare("SELECT key, value, createdAt, updatedAt FROM system_config WHERE key LIKE 'epg_empty_%' ORDER BY rowid")
            .unwrap()
            .query_map([], |r| {
                Ok(json!({
                    "key": r.get::<_, String>(0)?,
                    "value": r.get::<_, String>(1)?,
                    "createdAt": r.get::<_, String>(2)?,
                    "updatedAt": r.get::<_, String>(3)?,
                }))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        json!({ "epg_cache": guides, "system_config": config })
    }

    fn run(db: &Path, replay: &Replay, case: &Value) -> Result<End, String> {
        run_with(db, replay, case, &Waits::default())
    }

    fn run_with(db: &Path, replay: &Replay, case: &Value, waits: &Waits) -> Result<End, String> {
        *replay.db.lock().unwrap() = db.to_path_buf();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(refresh(
            db,
            replay,
            Clocks {
                pace: replay,
                mono: &|| 1_000,
            },
            case["profile"].as_i64(),
            case["full"] == true,
            &knobs(case),
            waits,
        ))
    }

    /// Node's guide text with the channels refused twice given the programmes the stored guide held.
    fn expected_guide(case: &Value, guide: &str) -> String {
        let kept: Vec<&str> = case["kept"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap())
            .collect();
        let profile = case["profile"].as_i64();
        let old = case["before"]["epg_cache"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["profileId"].as_i64() == profile)
            .max_by_key(|r| r["timestamp"].as_str().unwrap().to_string())
            .map(|r| pairs(&unpacked(r["data"].as_str().unwrap())))
            .unwrap_or_default();
        let mut out = String::from("{");
        for (n, (key, value)) in pairs(guide).into_iter().enumerate() {
            let value = if kept.contains(&key.as_str()) {
                old.iter()
                    .rfind(|(k, _)| *k == key)
                    .map_or("[]".to_string(), |(_, v)| v.clone())
            } else {
                value
            };
            out.push_str(&format!(
                "{}{}:{}",
                if n > 0 { "," } else { "" },
                json_key(&key),
                value
            ));
        }
        out.push('}');
        out
    }

    #[test]
    fn recorded_refreshes_end_as_nodes_do() {
        let recording = recorded();
        let mut checked = 0;
        let (mut stored, mut kept_seen, mut left_seen, mut differs_seen) = (0, 0, 0, 0);
        for case in recording["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let dir = folder("replay");
            let db = install(&dir, &case["before"]);
            let before = after_of(&db);
            let replay = Replay::new(case);
            let end = run(&db, &replay, case);
            let after = after_of(&db);
            if case["differs"] == true {
                // Rust refuses answers without a guide and keeps the stored guide where Node stores a new one.
                assert_eq!(end, Ok(End::Kept), "{name}");
                assert_eq!(after["epg_cache"], before["epg_cache"], "{name}");
                differs_seen += 1;
                continue;
            }
            if case["left"] == true {
                // Rust ends this one on purpose where Node stores an empty guide.
                assert_eq!(end, Ok(End::NoChannels), "{name}");
                assert_eq!(after, before, "{name}");
                assert!(replay.events().is_empty(), "{name}");
                left_seen += 1;
                continue;
            }
            assert_eq!(replay.events(), events_of(case), "{name}");
            let want = &case["end"];
            let asked = want["asked"].as_u64().unwrap() as usize;
            let (skipped, refused) = (
                want["skipped"].as_u64().unwrap() as usize,
                want["refused"].as_u64().unwrap() as usize,
            );
            let expect = if case["wrote"] == true {
                stored += 1;
                End::Stored {
                    asked,
                    skipped,
                    refused,
                }
            } else {
                kept_seen += 1;
                End::Kept
            };
            assert_eq!(end, Ok(expect), "{name}");
            let mut want_after = case["after"].clone();
            for row in want_after["epg_cache"].as_array_mut().unwrap() {
                let guide = row["guide"].as_str().unwrap().to_string();
                row["guide"] = expected_guide(case, &guide).into();
            }
            assert_eq!(
                after["system_config"], want_after["system_config"],
                "{name}"
            );
            // The guide Node wrote before and after is unchanged text; compare it as text, row by row.
            assert_eq!(after["epg_cache"], want_after["epg_cache"], "{name}");
            let _ = std::fs::remove_dir_all(&dir);
            checked += 1;
        }
        assert!(
            checked >= 20 && stored >= 18 && kept_seen >= 4 && left_seen == 2 && differs_seen == 1,
            "{checked} {stored} {kept_seen} {left_seen} {differs_seen}"
        );
    }

    #[test]
    fn a_refused_channel_keeps_every_old_programme() {
        let recording = recorded();
        let case = recording["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "refused twice, keeping the old programmes")
            .unwrap();
        let dir = folder("kept");
        let db = install(&dir, &case["before"]);
        run(&db, &Replay::new(case), case).unwrap();
        let guide = after_of(&db)["epg_cache"][0]["guide"]
            .as_str()
            .unwrap()
            .to_string();
        // The ended programme, which Node's window drops, and one that starts earlier than the one
        // before it in the list, in the order stored.
        let two = pairs(&guide).into_iter().find(|(k, _)| k == "2").unwrap().1;
        assert!(
            two.contains("\"Ended\"") && two.contains("Earlier start listed last"),
            "{two}"
        );
        assert!(two.find("Ended").unwrap() < two.find("Running").unwrap());
        assert!(!guide.contains("Not listed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_disk_keeps_the_old_guide() {
        let recording = recorded();
        let case = recording["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "refused twice, keeping the old programmes")
            .unwrap();
        let dir = folder("full");
        let db = install(&dir, &case["before"]);
        let before = after_of(&db);
        Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE TRIGGER disk_full BEFORE INSERT ON epg_cache BEGIN SELECT RAISE(ABORT, 'disk full'); END")
            .unwrap();
        let waits = Waits::default();
        let end = run_with(&db, &Replay::new(case), case, &waits);
        assert!(end.unwrap_err().contains("disk full"));
        assert_eq!(after_of(&db), before);
        // The next check does not start the whole download again at once: the wait is the first one.
        assert!(!waits.over(case["profile"].as_i64(), 1_000));
        assert!(waits.over(case["profile"].as_i64(), 1_000 + FIRST_WAIT_MS));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn case_named<'a>(recording: &'a Value, name: &str) -> &'a Value {
        recording["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()
    }

    #[test]
    fn a_profile_switched_meanwhile_stores_nothing() {
        let recording = recorded();
        let case = case_named(&recording, "refused twice, keeping the old programmes");
        for after_questions in [1, 4, 9] {
            let dir = folder("switched");
            let db = install(&dir, &case["before"]);
            let before = after_of(&db);
            let replay = Replay::new(case).switching_after(after_questions);
            let waits = Waits::default();
            let end = run_with(&db, &replay, case, &waits);
            assert!(end.unwrap_err().contains("switched"), "{after_questions}");
            // It stops at the question that showed it, and nothing is stored, the empty state included.
            assert_eq!(replay.events().len(), after_questions);
            assert_eq!(after_of(&db), before, "{after_questions}");
            assert!(waits.over(case["profile"].as_i64(), 0));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Three refreshes of a provider that answers every channel with nothing: the guide there was stays, and
    /// every channel is asked again each time. Then it is well again.
    #[test]
    fn a_run_of_empty_answers_costs_no_guide() {
        let recording = recorded();
        let empty = case_named(&recording, "nothing but empty answers: the old guide stays");
        let dir = folder("hollow");
        let db = install(&dir, &empty["before"]);
        let before = after_of(&db);
        let two_years = 2 * 365 * 24 * 3_600_000;
        let (profile, now) = (empty["profile"].as_i64(), empty["now"].as_u64().unwrap());
        assert!(has_programmes(&db, profile, now).unwrap());
        assert!(!has_programmes(&db, profile, now + two_years).unwrap());
        for turn in 0..3 {
            let replay = Replay::new(empty);
            assert_eq!(run(&db, &replay, empty), Ok(End::Kept), "{turn}");
            assert_eq!(replay.events().len(), 3, "{turn}: all are asked");
            assert_eq!(after_of(&db), before, "{turn}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Without a guide to lose, the channels are noted; and when all are left out nothing is stored.
    #[test]
    fn a_refresh_that_asks_nobody_stores_nothing() {
        let recording = recorded();
        let empty = case_named(&recording, "nothing but empty answers: the old guide stays");
        let dir = folder("nobody");
        let db = install(&dir, &empty["before"]);
        let c = Connection::open(&db).unwrap();
        c.execute("DELETE FROM epg_cache", []).unwrap();
        for asked in [3, 3, 0] {
            let replay = Replay::new(empty);
            assert_eq!(run(&db, &replay, empty), Ok(End::Kept));
            assert_eq!(replay.events().len(), asked);
        }
        assert_eq!(after_of(&db)["epg_cache"], json!([]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The profile is edited after the last answer, while the guide is packed or waits for the database.
    #[test]
    fn a_guide_of_the_old_portal_is_not_stored() {
        let recording = recorded();
        let case = case_named(&recording, "exactly five channels, no pause");
        let dir = folder("late");
        let db = install(&dir, &case["before"]);
        let before = after_of(&db);
        let replay = Late {
            replay: Replay::new(case),
            looks: AtomicU64::new(0),
        };
        let waits = Waits::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let clocks = Clocks {
            pace: &replay.replay,
            mono: &|| 1_000,
        };
        let profile = case["profile"].as_i64();
        let knobs = knobs(case);
        let end = refresh(&db, &replay, clocks, profile, false, &knobs, &waits);
        assert!(runtime.block_on(end).unwrap_err().contains("switched"));
        assert_eq!(after_of(&db), before);
        assert!(waits.over(profile, 0), "an edited profile has no wait");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A guide nobody saw for days is seen again: one question, once, and the rest of the guide and its time stay.
    #[test]
    fn a_guide_that_is_seen_again_is_asked_for_alone() {
        let recording = recorded();
        let case = case_named(&recording, "exactly five channels, no pause");
        let mut case = case.clone();
        let now = case["now"].as_u64().unwrap();
        let show = |name: &str, end: u64| json!([{ "name": name, "start_timestamp": now / 1000 - 9000, "stop_timestamp": end / 1000 }]);
        let (over, later) = (now - 1000, now + 3_600_000);
        let guide = json!({ "1": show("Over", over), "2": show("On", later), "3": show("Over", over), "4": show("Over", over) });
        case["before"]["epg_cache"] = json!([{
            "id": 9, "timestamp": sequelize_date(now - 3_600_000), "data": guide.to_string(), "profileId": case["profile"],
        }]);
        let dir = folder("due");
        let db = install(&dir, &case["before"]);
        let profile = case["profile"].as_i64();
        let c = Connection::open(&db).unwrap();
        // 1 has run out; 2 has not; 4 is not seen; 77 is no channel. 3 has run out, too, but nobody chose anything.
        guide_choice::choose_guide(&c, "4", None, 1).unwrap();
        for id in ["1", "2", "4", "77"] {
            guide_choice::mark_due(&c, profile, id, 1).unwrap();
        }
        let waits = Waits::default();
        let fetch_at = |replay: &Replay, minute: u64| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let k = knobs(&case);
            let clocks = Clocks {
                pace: replay,
                mono: &|| minute * 60_000,
            };
            runtime.block_on(fetch_due(&db, replay, clocks, profile, &k, &waits))
        };
        let fetch = |replay: &Replay| fetch_at(replay, 90);
        // Not while the wait after a refused refresh goes on (a paused sign-in).
        let mut away = case.clone();
        away["answers"]["1"] = json!(["down"]);
        let replay = Replay::new(&away);
        waits.refused(profile, true, 0);
        assert_eq!(fetch_at(&replay, 29), Ok(false));
        assert!(replay.events().is_empty());
        // Refused: it stays due, alone, and is not asked again within half an hour, whatever an admin chooses.
        assert_eq!(fetch_at(&replay, 30), Ok(false));
        assert_eq!(fetch_at(&replay, 59), Ok(false));
        assert_eq!(replay.events(), [Ev::Ask("1".into(), 0)]);
        assert_eq!(guide_choice::due(&c, profile).unwrap(), ["1"]);

        let before = after_of(&db)["epg_cache"][0].clone();
        let replay = Replay::new(&case);
        assert_eq!(fetch(&replay), Ok(true));
        assert_eq!(replay.events(), [Ev::Ask("1".into(), 0)]);
        let after = after_of(&db)["epg_cache"].clone();
        assert_eq!(after.as_array().unwrap().len(), 1);
        assert_eq!(after[0]["timestamp"], before["timestamp"]);
        let (old, new) = (
            pairs(before["guide"].as_str().unwrap()),
            pairs(after[0]["guide"].as_str().unwrap()),
        );
        assert_eq!(old[1..], new[1..]);
        assert!(new[0].1.contains("Channel 1 0"), "{}", new[0].1);
        // Another row: what is held of the guide is read again (guide.rs).
        let id: i64 = c
            .query_row("SELECT id FROM epg_cache", [], |r| r.get(0))
            .unwrap();
        assert_ne!(id, 9);

        let replay = Replay::new(&case);
        assert_eq!(fetch(&replay), Ok(false));
        assert!(replay.events().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A channel a refresh has just asked for is not asked again right after it; and an empty answer to the one
    /// question later does not make it one without a guide, left out for days.
    #[test]
    fn a_refresh_and_a_due_guide_do_not_ask_twice() {
        let recording = recorded();
        let mut case = case_named(&recording, "exactly five channels, no pause").clone();
        case["answers"]["1"] = json!([{ "ok": r#"{"js":[]}"# }, { "ok": r#"{"js":[]}"# }]);
        let dir = folder("twice");
        let db = install(&dir, &case["before"]);
        let (profile, waits) = (case["profile"].as_i64(), Waits::default());
        let replay = Replay::new(&case);
        let end = run_with(&db, &replay, &case, &waits);
        assert!(matches!(end, Ok(End::Stored { .. })), "{end:?}");
        let c = Connection::open(&db).unwrap();
        guide_choice::mark_due(&c, profile, "1", 1).unwrap();
        replay.events();
        let noted = after_of(&db)["system_config"][0]["value"].clone();
        for (minute, asked) in [(1, 0), (29, 0), (31, 1), (32, 0)] {
            let clocks = Clocks {
                pace: &replay,
                mono: &|| minute * 60_000,
            };
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let k = knobs(&case);
            let done = runtime.block_on(fetch_due(&db, &replay, clocks, profile, &k, &waits));
            assert_eq!(done, Ok(false), "{minute}");
            assert_eq!(replay.events().len(), asked, "{minute}");
        }
        assert!(guide_choice::due(&c, profile).unwrap().is_empty());
        assert_eq!(after_of(&db)["system_config"][0]["value"], noted);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Another profile's from the first look after the last answer on: one at the start, two a question.
    struct Late {
        replay: Replay,
        looks: AtomicU64,
    }

    impl ListSource for Late {
        async fn ask(&self, op: &'static str, args: Value) -> Reply {
            self.replay.ask(op, args).await
        }

        fn slot(&self) -> u64 {
            let looks = self.looks.fetch_add(1, Ordering::SeqCst);
            if looks > 10 { SLOT + 1 } else { SLOT }
        }
    }

    #[test]
    fn an_unreadable_database_is_not_taken_for_no_programmes() {
        let recording = recorded();
        let case = case_named(&recording, "refused twice, keeping the old programmes");
        let dir = folder("unreadable");
        let db = install(&dir, &case["before"]);
        Connection::open(&db)
            .unwrap()
            .execute_batch("ALTER TABLE epg_cache RENAME COLUMN data TO moved")
            .unwrap();
        let end = run(&db, &Replay::new(case), case);
        assert!(end.unwrap_err().contains("stored guide could not be read"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_refresh_waits_even_when_the_old_guides_date_is_unreadable() {
        let recording = recorded();
        let case = case_named(&recording, "mostly refused, the old guide 2 h old");
        let dir = folder("undated");
        let db = install(&dir, &case["before"]);
        Connection::open(&db)
            .unwrap()
            .execute_batch("UPDATE epg_cache SET timestamp = x'00'")
            .unwrap();
        let waits = Waits::default();
        assert!(run_with(&db, &Replay::new(case), case, &waits).is_err());
        assert!(!waits.over(case["profile"].as_i64(), 1_000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_programmes_are_held_packed() {
        let long = format!("[{{\"descr\":\"{}\"}}]", "x".repeat(400));
        let (short, packed) = (pack("[1]"), pack(&long));
        assert!(!short.deflated && packed.deflated && packed.bytes.len() < 100);
        let mut a = Pieces::default();
        a.set("1", &long);
        a.set("2", "[1]");
        let mut b = Pieces::default();
        b.set_packed("1", &packed);
        b.set_packed("2", &short);
        assert_eq!(b.bytes(), a.bytes());
        assert_eq!(b.gzip().unwrap().len(), a.gzip().unwrap().len());
    }

    #[test]
    fn waits_follow_the_recorded_ones() {
        let recording = recorded();
        let waits = Waits::default();
        let mut queries = 0;
        for step in recording["waits"].as_array().unwrap() {
            let profile = step["profile"].as_i64();
            let at = step["at"].as_u64().unwrap();
            match step["op"].as_str().unwrap() {
                "refused" => waits.refused(profile, step["away"] == true, at),
                "empty" => waits.empty(profile, at),
                "refreshed" => waits.refreshed(profile),
                _ => waits.forget(),
            }
            for q in step["queries"].as_array().unwrap() {
                let who = q["profile"].as_i64();
                assert_eq!(
                    waits.over(who, q["at"].as_u64().unwrap()),
                    q["over"] == true,
                    "{step} {q}"
                );
                queries += 1;
            }
        }
        assert!(queries == 330, "{queries}");
    }

    #[test]
    fn due_follows_nodes_check() {
        let recording = recorded();
        let now = 1_800_000_000_000u64;
        let due = recording["due"].as_array().unwrap();
        for case in due {
            let stored_at = case["age"]
                .as_u64()
                .filter(|age| *age <= recording["stale_ms"].as_u64().unwrap())
                .map(|age| now - age);
            let got = is_due(
                stored_at,
                now,
                case["waitOver"] == true,
                case["idle"] == true,
            );
            assert_eq!(got, case["started"] == true, "{case}");
        }
        assert_eq!(due.len(), 40);
    }

    #[test]
    fn a_guide_stored_by_a_clock_that_was_ahead_is_due() {
        let now = 1_800_000_000_000u64;
        assert!(is_due(Some(now + 11 * 3_600_000), now, true, true));
        // A request's own clock may be a moment behind.
        assert!(!is_due(Some(now + 30_000), now, true, true));
    }

    #[test]
    fn a_stored_guide_is_read_a_channel_at_a_time() {
        let text = r#" {"a" : [1, {"b": "}]\"" }] ,"éé":"x,y" , "n":12 ,"a":[], "z" :{"q":{}}} "#;
        let found = pairs(text);
        let keys: Vec<&str> = found.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["a", "éé", "n", "a", "z"]);
        assert_eq!(found[0].1, r#"[1, {"b": "}]\"" }]"#);
        assert_eq!(found[1].1, "\"x,y\"");
        assert_eq!(found[2].1, "12");
        assert_eq!(found[4].1, r#"{"q":{}}"#);
        assert_eq!(pairs("{}").len(), 0);
        for bad in ["", "[1]", "{\"a\":1", "{\"a\" 1}", "{\"a\":[1}", "x"] {
            assert!(
                members(&mut bad.as_bytes(), &mut |_| true, &mut |_, _| {}).is_none(),
                "{bad}"
            );
        }
        let mut seen = Vec::new();
        members(&mut text.as_bytes(), &mut |k| k == "n", &mut |k, v| {
            seen.push((k, v))
        })
        .unwrap();
        assert_eq!(seen, [("n".to_string(), "12".to_string())]);
    }

    #[test]
    fn keys_are_ordered_as_javascript_orders_them() {
        let keys = [
            "b",
            "10",
            "2",
            "0",
            "007",
            "4294967294",
            "4294967295",
            "-1",
            "1.5",
            "",
            "a",
        ];
        let order: Vec<&str> = js_order(&keys).into_iter().map(|i| keys[i]).collect();
        assert_eq!(
            order,
            [
                "0",
                "2",
                "10",
                "4294967294",
                "b",
                "007",
                "4294967295",
                "-1",
                "1.5",
                "",
                "a"
            ]
        );
    }

    #[test]
    fn a_packed_guide_reads_back_as_it_was_written() {
        let mut pieces = Pieces::default();
        pieces.set("b", "[1]");
        pieces.set("2", &format!("[\"{}\"]", "x".repeat(500)));
        pieces.set("a", "[]");
        pieces.set("__proto__", "[1]");
        pieces.set("b", "[2]");
        let data = base64(&pieces.gzip().unwrap());
        assert_eq!(
            unpacked(&data),
            format!("{{\"2\":[\"{}\"],\"b\":[2],\"a\":[]}}", "x".repeat(500))
        );
        // Base64 as Node reads it: padding, odd lengths.
        for n in 0..6u8 {
            let bytes: Vec<u8> = (0..n).collect();
            let mut back = Vec::new();
            Base64::new(&base64(&bytes)).read_to_end(&mut back).unwrap();
            assert_eq!(back, bytes);
        }
        // An old row holds the text itself.
        assert_eq!(unpacked("{\"1\":[]}"), "{\"1\":[]}");
    }

    #[test]
    fn answers_are_read_as_epg_js_or_empty() {
        let got = |text: &str| match programmes_of(text) {
            Got::Programmes(t, has) => format!("{t} {has}"),
            Got::Refused { away } => format!("refused {away}"),
        };
        assert_eq!(got(r#"{"js":[{"a":1}]}"#), r#"[{"a":1}] true"#);
        assert_eq!(got(r#"{"js":[]}"#), "[] false");
        assert_eq!(got(r#"{"js":false}"#), "refused false");
        assert_eq!(got("{}"), "refused false");
        assert_eq!(got(r#"{"js":null}"#), "refused false");
        assert_eq!(got(r#"{"js":0}"#), "refused false");
        assert_eq!(got(r#"{"js":""}"#), "refused false");
        assert_eq!(got(r#"{"js":"text"}"#), "\"text\" true");
        assert_eq!(got(r#"{"js":{"data":[1]}}"#), r#"{"data":[1]} false"#);
        assert_eq!(got(r#"{"x":1}"#), "refused false");
        assert_eq!(got("5"), "refused false");
        assert_eq!(got("null"), "refused false");
    }

    #[test]
    fn empty_state_is_kept_in_javascript_order() {
        let mut empty = Empty::parse(r#"{"b":[2,100],"7":[3,200],"c":"odd","a":[1,50]}"#).unwrap();
        assert!(
            empty.skip("7", 1000, 500) && !empty.skip("7", 1000, 2000) && !empty.skip("7", 0, 500)
        );
        assert!(
            !empty.skip("a", 1000, 60) && !empty.skip("c", 1000, 60) && !empty.skip("zz", 1000, 60)
        );
        // Asked with a clock that was ahead.
        let ahead = Empty::parse(r#"{"b":[2,100000]}"#).unwrap();
        assert!(!ahead.skip("b", 1000, 500));
        empty.note("a", false, 300);
        empty.note("b", true, 300);
        empty.note("new", false, 300);
        empty.note("3", false, 300);
        let listed: HashSet<&str> = ["a", "7", "c", "new", "3"].into();
        empty.keep_listed(&listed);
        assert_eq!(
            empty.to_json(),
            r#"{"3":[1,300],"7":[3,200],"c":"odd","a":[2,300],"new":[1,300]}"#
        );
        assert!(Empty::parse("[1]").is_none() && Empty::parse("null").is_none());
    }

    /// The guide of a made-up portal with this many channels, as the provider's client gives it.
    fn made_up(channel: usize) -> String {
        let programmes: Vec<String> = (0..40)
            .map(|i| {
                format!(
                    "{{\"id\":\"{channel}-{i}\",\"name\":\"Programme {i} of channel {channel}\",\"descr\":\"A made-up description of programme {i} that runs for a while\",\"start_timestamp\":{},\"stop_timestamp\":{}}}",
                    1_800_000_000 + i * 1800,
                    1_800_001_800 + i * 1800
                )
            })
            .collect();
        format!("{{\"js\":[{}]}}", programmes.join(","))
    }

    #[test]
    fn a_large_guide_is_held_packed() {
        let channels = if cfg!(feature = "measure") {
            10_000
        } else {
            1_000
        };
        let mut pieces = Pieces::default();
        let mut raw = 0;
        for c in 0..channels {
            let text = made_up(c);
            let Got::Programmes(text, true) = programmes_of(&text) else {
                panic!()
            };
            raw += text.len();
            pieces.set(&c.to_string(), &text);
        }
        // What is held is well under what parsed answers (or the text itself) would take.
        assert!(pieces.bytes() * 4 < raw, "{} of {raw}", pieces.bytes());
        let started = std::time::Instant::now();
        let gz = pieces.gzip().unwrap();
        let data = base64(&gz);
        if cfg!(feature = "measure") {
            println!(
                "{{\"channels\":{channels},\"raw_mb\":{},\"held_mb\":{},\"gz_mb\":{},\"pack_ms\":{}}}",
                raw >> 20,
                pieces.bytes() >> 20,
                gz.len() >> 20,
                started.elapsed().as_millis()
            );
            // Aim: under 60 MB above idle for 10,000 channels (what is held, the gzip and its base64).
            assert!((pieces.bytes() + gz.len() + data.len()) >> 20 < 60);
        }
        assert!(unpacked(&data).starts_with("{\"0\":[{\"id\":\"0-0\""));
    }
}
