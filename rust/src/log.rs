//! The one log: a line on the console and, while an admin follows it, on the Admin log page
//! (src/infra/logger.ts and logSafe.ts). Written to move into the `base` crate with `front::log`
//! (docs/rust-crates-plan.md): it uses nothing of the front door.
//!
//! - `say(level, event)` takes a structured event. Every text in it goes through `clean`, the same
//!   cleaning as logSafe.ts: an address is cut to scheme and host, and a user name, password or token
//!   in a query is left out. Nothing reaches the console or the page that has not been through it.
//! - `log(event)` is `say` at info level, the line `front::log` has always printed.
//! - The page keeps no history here, as today. While nobody follows it nothing is formatted or
//!   kept; while someone does, at most `PAGE_LINES_PER_SECOND` lines a second go to it (the rest are
//!   counted, and one line says how many) and at most `PAGE_WAITING` wait for the next send.
//!   Portal requests (`Feed::Requests`) travel the same way.
//! - `keep` looks every two seconds whether anyone follows (as Node asks), and sends what waits.
//!   `say` itself never takes a lock of the live connection, so a line logged inside it cannot
//!   wait for itself.

#![allow(dead_code)] // wired by the lead

use crate::time::{iso, now_ms};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

// ── levels ──────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
            Level::Fatal => "fatal",
        }
    }

    /// A `LOG_LEVEL` value; "trace" is shown as debug. None for anything else.
    pub fn named(text: &str) -> Option<Level> {
        Some(match text.trim().to_ascii_lowercase().as_str() {
            "trace" | "debug" => Level::Debug,
            "info" => Level::Info,
            "warn" => Level::Warn,
            "error" => Level::Error,
            "fatal" => Level::Fatal,
            _ => return None,
        })
    }
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

fn is_on(level: Level) -> bool {
    level as u8 >= LEVEL.load(Ordering::Relaxed)
}

// ── cleaning (logSafe.ts) ───────────────────────────────────────────────────────

const SCHEMES: [&str; 9] = [
    "https", "http", "rtmps", "rtmp", "rtsps", "rtsp", "rtp", "udp", "mms",
];
const CREDENTIAL_KEYS: [&str; 10] = [
    "username",
    "password",
    "user",
    "pass",
    "pwd",
    "token",
    "mac",
    "play_token",
    "api_key",
    "apikey",
];
/// Deeper than this in an event is replaced by null: no deep recursion on a mistake.
const MAX_DEPTH: usize = 32;

/// JavaScript's `\s`.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    ) || ('\u{2000}'..='\u{200a}').contains(&c)
}

/// What ends an address or a value: `[^\s"'<>]` is everything else.
fn is_stopper(c: char) -> bool {
    is_js_space(c) || matches!(c, '"' | '\'' | '<' | '>')
}

/// JavaScript's ASCII `\w`.
fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `(?:\[[0-9a-f:.%]+\]|[\w.-]+)(?::\d+)?` at the start of `s`.
fn host_prefix(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    let mut end;
    if b.first() == Some(&b'[') {
        let mut j = 1;
        while j < b.len() && (b[j].is_ascii_hexdigit() || matches!(b[j], b':' | b'.' | b'%')) {
            j += 1;
        }
        if j == 1 || b.get(j) != Some(&b']') {
            return None;
        }
        end = j + 1;
    } else {
        let mut j = 0;
        while j < b.len() && (is_word(b[j]) || b[j] == b'.' || b[j] == b'-') {
            j += 1;
        }
        if j == 0 {
            return None;
        }
        end = j;
    }
    if b.get(end) == Some(&b':') {
        let mut j = end + 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > end + 1 {
            end = j;
        }
    }
    Some(&s[..end])
}

/// The address that starts at `at` (a letter after a non-word sign): the length of the scheme with
/// `://`, and of the whole address.
fn address_at(text: &str, at: usize) -> Option<(usize, usize)> {
    let rest = &text[at..];
    let head = rest.as_bytes();
    for scheme in SCHEMES {
        let n = scheme.len();
        if head.len() > n + 3
            && head[..n].eq_ignore_ascii_case(scheme.as_bytes())
            && head[n..n + 3] == *b"://"
        {
            let body = &rest[n + 3..];
            let len = body.find(is_stopper).unwrap_or(body.len());
            return (len > 0).then_some((n + 3, n + 3 + len));
        }
    }
    None
}

/// An address as logged: scheme and host, and "/…" when there was more.
fn shorten(address: &str, start: usize) -> String {
    let after = &address[start..];
    let authority_len = after
        .find(|c: char| matches!(c, '/' | '?' | '#' | '\\'))
        .unwrap_or(after.len());
    let authority = &after[..authority_len];
    let host_part = &authority[authority.rfind('@').map_or(0, |i| i + 1)..];
    let host = host_prefix(host_part).unwrap_or("?");
    let has_more = after[authority_len..].chars().any(|c| c != '/');
    format!(
        "{}{}{}",
        &address[..start],
        host,
        if has_more { "/…" } else { "" }
    )
}

/// logSafe.ts `withoutAddresses`, first half: every address cut down to scheme and host.
fn cut_addresses(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied) = (0, 0);
    while i < b.len() {
        if b[i].is_ascii_alphabetic()
            && (i == 0 || !is_word(b[i - 1]))
            && let Some((start, len)) = address_at(text, i)
        {
            out.push_str(&text[copied..i]);
            out.push_str(&shorten(&text[i..i + len], start));
            i += len;
            copied = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

/// The name before the `=` of a `?name=value` or `&name=value` at `at`, with where the value ends.
fn credential_at(text: &str, at: usize) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    if !matches!(b[at], b'?' | b'&') {
        return None;
    }
    let longest = CREDENTIAL_KEYS.iter().map(|k| k.len()).max().unwrap_or(0);
    let eq = at
        + 1
        + b[at + 1..]
            .iter()
            .take(longest + 1)
            .position(|c| *c == b'=')?;
    let name = &text[at + 1..eq];
    if !CREDENTIAL_KEYS
        .iter()
        .any(|key| name.eq_ignore_ascii_case(key))
    {
        return None;
    }
    let value = &text[eq + 1..];
    let len = value
        .find(|c: char| c == '&' || is_stopper(c))
        .unwrap_or(value.len());
    (len > 0).then_some((eq + 1, eq + 1 + len))
}

/// logSafe.ts, second half: the value of a user name, password or token in a query left out.
fn cut_credentials(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied) = (0, 0);
    while i < b.len() {
        if let Some((keep, end)) = credential_at(text, i) {
            out.push_str(&text[copied..keep]);
            out.push('…');
            i = end;
            copied = end;
            continue;
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

/// logSafe.ts `withoutAddresses`: the text with every address cut down to scheme and host and no
/// credential in a query. Borrowed when there was nothing to cut.
pub fn clean(text: &str) -> Cow<'_, str> {
    let has_address = text.contains("://");
    if !has_address && !text.contains('=') {
        return Cow::Borrowed(text);
    }
    let first = if has_address {
        Cow::Owned(cut_addresses(text))
    } else {
        Cow::Borrowed(text)
    };
    if first.contains('=') {
        Cow::Owned(cut_credentials(&first))
    } else {
        first
    }
}

/// Every text in the value cleaned, in place.
pub fn scrub(value: &mut Value, depth: usize) {
    if depth > MAX_DEPTH {
        *value = Value::Null;
        return;
    }
    match value {
        Value::String(text) => {
            let cleaned = match clean(text) {
                Cow::Owned(c) => Some(c),
                Cow::Borrowed(_) => None,
            };
            if let Some(c) = cleaned {
                *text = c;
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|v| scrub(v, depth + 1)),
        Value::Object(map) => map.values_mut().for_each(|v| scrub(v, depth + 1)),
        _ => {}
    }
}

/// logSafe.ts `hostOf`: host[:port] of the first http address in the text.
pub fn host_of(address: &str) -> Option<String> {
    let lower = address.to_ascii_lowercase();
    let at = [lower.find("http://"), lower.find("https://")]
        .into_iter()
        .flatten()
        .min()?;
    let rest = &address[at..];
    let end = rest
        .find(|c: char| is_js_space(c) || matches!(c, '"' | '\''))
        .unwrap_or(rest.len());
    let url = url::Url::parse(&rest[..end]).ok()?;
    let host = url.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// logSafe.ts `hostLabel`.
pub fn host_label(address: &str) -> String {
    host_of(address).unwrap_or_else(|| "a portal link".into())
}

/// The first `units` UTF-16 units of the text, never cutting a character.
fn first_units(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += c.len_utf16();
        if used > units {
            break;
        }
        out.push(c);
    }
    out
}

/// logSafe.ts `reasonOf`, for what an HTTP client gave: the status of the answer, its error code and message.
pub fn reason_of(status: Option<u16>, code: Option<&str>, message: &str) -> String {
    if let Some(status) = status.filter(|s| *s != 0) {
        return format!("HTTP {status}");
    }
    let message = first_units(&clean(message), 300);
    match code {
        Some(code) if !code.is_empty() && !message.contains(code) => {
            format!("{code} {message}").trim().to_string()
        }
        _ => message,
    }
}

// ── the page ────────────────────────────────────────────────────────────────────

/// What an admin can follow live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    Log,
    Requests,
}

impl Feed {
    const ALL: [Feed; 2] = [Feed::Log, Feed::Requests];

    fn at(self) -> usize {
        match self {
            Feed::Log => 0,
            Feed::Requests => 1,
        }
    }

    fn room(self) -> &'static str {
        match self {
            Feed::Log => "logging",
            Feed::Requests => "portal-metrics",
        }
    }

    fn event(self) -> &'static str {
        match self {
            Feed::Log => "server_log",
            Feed::Requests => "portal_request",
        }
    }
}

/// The live connection, as the page needs it (live_connection.rs: `devices()` has `logging` and
/// `portalMetrics`, `push` takes a list of `{room, event, data}`).
pub trait Follow: Send + Sync {
    fn follows(&self, feed: Feed) -> bool;
    fn push(&self, message: &[u8]) -> bool;
}

/// Lines a second that go to the page.
pub const PAGE_LINES_PER_SECOND: u32 = 200;
/// Waiting for the next send; the oldest go first.
const PAGE_WAITING: usize = 500;
/// In one message.
const PAGE_TOGETHER: usize = 100;
/// A line's text on the page.
const MESSAGE_UNITS: usize = 4000;
const LOOK: Duration = Duration::from_secs(2);
const GATHER: Duration = Duration::from_millis(100);

struct Queue {
    second: u64,
    sent: u32,
    dropped: u32,
    waiting: VecDeque<Value>,
}

impl Queue {
    const fn new() -> Queue {
        Queue {
            second: 0,
            sent: 0,
            dropped: 0,
            waiting: VecDeque::new(),
        }
    }
}

pub struct Pages {
    followed: [AtomicBool; 2],
    queues: Mutex<[Queue; 2]>,
    wake: Notify,
}

static PAGES: Pages = Pages::new();

impl Pages {
    const fn new() -> Pages {
        Pages {
            followed: [AtomicBool::new(false), AtomicBool::new(false)],
            queues: Mutex::new([Queue::new(), Queue::new()]),
            wake: Notify::const_new(),
        }
    }

    fn queues(&self) -> MutexGuard<'_, [Queue; 2]> {
        self.queues.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_followed(&self, feed: Feed) -> bool {
        self.followed[feed.at()].load(Ordering::Relaxed)
    }

    /// One thing for the page. Nothing happens when nobody follows the feed.
    fn offer(&self, feed: Feed, data: Value, now: u64) {
        if !self.is_followed(feed) {
            return;
        }
        {
            let mut queues = self.queues();
            let queue = &mut queues[feed.at()];
            let second = now / 1000;
            if queue.second != second {
                queue.second = second;
                queue.sent = 0;
                let dropped = std::mem::take(&mut queue.dropped);
                if dropped > 0 && feed == Feed::Log {
                    queue.sent += 1;
                    queue.waiting.push_back(json!({
                        "level": Level::Warn.name(),
                        "message": format!("{dropped} log lines were not shown here"),
                        "timestamp": iso(now),
                    }));
                }
            }
            if queue.sent >= PAGE_LINES_PER_SECOND {
                queue.dropped = queue.dropped.saturating_add(1);
                return;
            }
            queue.sent += 1;
            if queue.waiting.len() >= PAGE_WAITING {
                queue.waiting.pop_front();
            }
            queue.waiting.push_back(data);
        }
        self.wake.notify_one();
    }

    /// What waits, as `{room, event, data}`, at most `PAGE_TOGETHER`; a feed nobody follows keeps nothing.
    fn take(&self) -> Vec<Value> {
        let mut queues = self.queues();
        let mut out = Vec::new();
        for feed in Feed::ALL {
            let queue = &mut queues[feed.at()];
            if !self.is_followed(feed) {
                queue.waiting.clear();
                continue;
            }
            while out.len() < PAGE_TOGETHER {
                let Some(data) = queue.waiting.pop_front() else {
                    break;
                };
                out.push(json!({ "room": feed.room(), "event": feed.event(), "data": data }));
            }
        }
        out
    }

    /// Looks who follows, then sends what waits. True when something was sent.
    fn deliver(&self, follow: &dyn Follow) -> bool {
        for feed in Feed::ALL {
            self.followed[feed.at()].store(follow.follows(feed), Ordering::Relaxed);
        }
        let messages = self.take();
        if messages.is_empty() {
            return false;
        }
        follow.push(Value::Array(messages).to_string().as_bytes());
        true
    }

    fn is_anyone(&self) -> bool {
        Feed::ALL.into_iter().any(|feed| self.is_followed(feed))
    }
}

/// Sends the page what it follows. Run once, for the life of the program.
pub async fn keep(follow: Arc<dyn Follow>) {
    loop {
        PAGES.deliver(follow.as_ref());
        if PAGES.is_anyone() {
            tokio::select! {
                () = PAGES.wake.notified() => tokio::time::sleep(GATHER).await,
                () = tokio::time::sleep(LOOK) => {}
            }
        } else {
            tokio::time::sleep(LOOK).await;
        }
    }
}

/// A portal request for the admins who follow them (RequestMetrics.ts `broadcastPortalRequest`).
pub fn offer_request(event: Value) {
    PAGES.offer(Feed::Requests, event, now_ms());
}

/// Whether anyone follows portal requests now, so that a caller need not build the event.
pub fn is_following_requests() -> bool {
    PAGES.is_followed(Feed::Requests)
}

/// logger.ts `inline`: the event as one line, without a stack.
fn without_stack(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "stack")
                .map(|(key, v)| (key.clone(), without_stack(v)))
                .collect(),
        ),
        Value::Array(list) => Value::Array(list.iter().map(without_stack).collect()),
        other => other.clone(),
    }
}

/// The page's line: `{level, message, timestamp}`.
fn page_line(level: Level, event: &Value, now: u64) -> Value {
    json!({
        "level": level.name(),
        "message": first_units(&without_stack(event).to_string(), MESSAGE_UNITS),
        "timestamp": iso(now),
    })
}

// ── saying ──────────────────────────────────────────────────────────────────────

/// One event to the console and, while an admin follows the log, to the page. Texts are cleaned first.
pub fn say(level: Level, mut event: Value) {
    if !is_on(level) {
        return;
    }
    scrub(&mut event, 0);
    if level != Level::Info
        && let Some(map) = event.as_object_mut()
    {
        map.entry("level").or_insert_with(|| level.name().into());
    }
    eprintln!("{event}");
    if PAGES.is_followed(Feed::Log) {
        let now = now_ms();
        PAGES.offer(Feed::Log, page_line(level, &event, now), now);
    }
}

/// What `front::log` was: an event at info level.
pub fn log(event: Value) {
    say(Level::Info, event);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// logSafe.ts's own answers (rust/tests/cases/gen-admin-figures.ts).
    #[test]
    fn cleaning_gives_logsafes_answers() {
        let cases: Value =
            serde_json::from_str(include_str!("../tests/cases/admin-figures.json")).unwrap();
        let cleaned = cases["clean"].as_array().unwrap();
        assert!(cleaned.len() >= 40);
        for case in cleaned {
            let text = case["in"].as_str().unwrap();
            assert_eq!(clean(text), case["out"].as_str().unwrap(), "{text}");
        }
        let reasons = cases["reasons"].as_array().unwrap();
        assert!(reasons.len() >= 8);
        for case in reasons {
            let status = case["status"].as_u64().map(|s| s as u16);
            let got = reason_of(
                status,
                case["code"].as_str(),
                case["message"].as_str().unwrap(),
            );
            assert_eq!(got, case["out"].as_str().unwrap(), "{case}");
        }
        for case in cases["hosts"].as_array().unwrap() {
            let text = case["in"].as_str().unwrap();
            assert_eq!(host_of(text).as_deref(), case["host"].as_str(), "{text}");
            assert_eq!(host_label(text), case["label"].as_str().unwrap(), "{text}");
        }
    }

    #[test]
    fn a_link_with_a_password_never_reaches_the_log() {
        let secret = "hunter2-not-real";
        let mut event = json!({
            "event": "failed",
            "error": format!("GET http://user:{secret}@portal.invalid:8080/c/?type=itv&password={secret} failed"),
            "nested": [{"link": format!("rtsp://cam.invalid/live?token={secret}&x=1")}],
        });
        scrub(&mut event, 0);
        let text = event.to_string();
        assert!(!text.contains(secret), "{text}");
        assert!(text.contains("http://portal.invalid:8080/…"));
        assert!(text.contains("rtsp://cam.invalid/…"));
        let line = page_line(Level::Error, &event, 1_800_000_000_000);
        assert!(!line["message"].as_str().unwrap().contains(secret));
    }

    #[test]
    fn a_very_deep_event_is_cut() {
        let mut value = json!("http://a.invalid/x?password=abc");
        for _ in 0..40 {
            value = json!([value]);
        }
        scrub(&mut value, 0);
        assert!(!value.to_string().contains("abc"));
    }

    struct Page {
        wants: [bool; 2],
        got: Mutex<Vec<String>>,
    }

    impl Follow for Page {
        fn follows(&self, feed: Feed) -> bool {
            self.wants[feed.at()]
        }

        fn push(&self, message: &[u8]) -> bool {
            self.got
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(message).into_owned());
            true
        }
    }

    fn page(log: bool, requests: bool) -> Page {
        Page {
            wants: [log, requests],
            got: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn nothing_is_kept_while_nobody_follows() {
        let pages = Pages::new();
        pages.offer(Feed::Log, json!({"message": "a"}), 5000);
        let nobody = page(false, false);
        assert!(!pages.deliver(&nobody));
        assert!(pages.queues()[0].waiting.is_empty());
        assert!(nobody.got.lock().unwrap().is_empty());
    }

    #[test]
    fn a_follower_gets_lines_then_the_limit_holds() {
        let pages = Pages::new();
        let follower = page(true, false);
        assert!(!pages.deliver(&follower));
        for i in 0..250 {
            pages.offer(Feed::Log, json!({ "message": i }), 5000);
        }
        // Only the first 200 of that second wait, and 100 go in one message.
        assert!(pages.deliver(&follower));
        assert!(pages.deliver(&follower));
        assert!(!pages.deliver(&follower));
        let got = follower.got.lock().unwrap();
        assert_eq!(got.len(), 2);
        let first: Value = serde_json::from_str(&got[0]).unwrap();
        assert_eq!(first.as_array().unwrap().len(), 100);
        assert_eq!(first[0]["room"], "logging");
        assert_eq!(first[0]["event"], "server_log");
        drop(got);
        // The next second says how many were left out, once.
        pages.offer(Feed::Log, json!({"message": "next"}), 6000);
        assert!(pages.deliver(&follower));
        let got = follower.got.lock().unwrap();
        let next: Value = serde_json::from_str(&got[2]).unwrap();
        assert_eq!(next.as_array().unwrap().len(), 2);
        assert_eq!(
            next[0]["data"]["message"],
            "50 log lines were not shown here"
        );
    }

    #[test]
    fn what_waits_is_bounded_and_stops_when_the_follower_goes() {
        let pages = Pages::new();
        let follower = page(true, true);
        pages.deliver(&follower);
        for second in 0..10u64 {
            for i in 0..200 {
                pages.offer(Feed::Requests, json!(i), second * 1000);
            }
        }
        assert_eq!(pages.queues()[1].waiting.len(), PAGE_WAITING);
        let gone = page(false, false);
        pages.deliver(&gone);
        assert!(pages.queues()[1].waiting.is_empty());
        assert!(!pages.is_anyone());
    }

    #[test]
    fn levels_are_named_and_ordered() {
        assert_eq!(Level::named(" WARN "), Some(Level::Warn));
        assert_eq!(Level::named("trace"), Some(Level::Debug));
        assert_eq!(Level::named("loud"), None);
        assert!(Level::Error > Level::Info);
    }
}
