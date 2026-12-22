//! The one log: a line on the console and, while an admin follows it, on the Admin log page
//! (src/infra/logger.ts and logSafe.ts). Written to move into the `base` crate with `front::log`
//! (docs/rust-crates-plan.md): it uses nothing of the front door.
//!
//! - `say(level, event)` takes a structured event. Every text in it goes through `clean`, the same
//!   cleaning as logSafe.ts: an address is cut to scheme and host, and what a user name, password, token
//!   or key is said to be is left out, in a query, in JSON or in plain words; so is a field with such a name. Nothing reaches the console or the page that has not been through it.
//! - `log(event)` is `say` at info level, the line `front::log` has always printed.
//! - The page keeps no history here, as today. While nobody follows it nothing is formatted or
//!   kept; while someone does, at most `PAGE_LINES_PER_SECOND` lines a second go to it (the rest are
//!   counted, and one line says how many) and at most `PAGE_WAITING` wait for the next send.
//!   Portal requests (`Feed::Requests`) travel the same way.
//! - `keep` looks every two seconds whether anyone follows (as Node asks), and sends what waits.
//!   `say` itself never takes a lock of the live connection, so a line logged inside it cannot
//!   wait for itself.

use crate::time::{iso, now_ms};
use regex::Regex;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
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

/// A longer text is cut before it is looked at (UTF-16 units, as JavaScript counts): a client can send 16 KB of
/// anything.
const MAX_TEXT: usize = 4000;

/// logSafe.ts's rules, which say what each is for; (?-u:\b) is JavaScript's.
struct Rules {
    start: Regex,
    tail: Regex,
    spaced: Regex,
    encoded: Regex,
    login: Regex,
    path: Regex,
    tag: Regex,
    line: Regex,
    scheme: Regex,
    next: Regex,
    pair: Regex,
    field: Regex,
    header: Regex,
    host: Regex,
}

static RULES: LazyLock<Rules> = LazyLock::new(|| {
    const IS: &str = r#"(?:\[[^\]\s]{0,20}\])?(?:\\*["'])?\s*(?:[:=]|%(?:25)*3[ad])\s*"#;
    const NAMES: &str = r"password|passwd|passphrase|pwd|pass|secret|tokens?|jwt|session(?:[_-]?id)?|signature|api[_-]?keys?|(?:access|private|subtitles|subdl|omdb)[_-]?keys?|credentials?|user(?:[_-]?name)?|(?:(?-u:\b)|[_-])(?:key|sid|mac|pw|sn|auth|sig)";
    const HEADERS: &str = r"authorization|cookie|token|secret|password|api[_-]?key";
    let quoted = |q: char| {
        format!(
            r"\\+{q}(?:[^{q}\\]|\\+[^{q}\\]|\\*{q}+[^\s,;:)\]}}{q}\\])*(?:\\*{q})?|{q}(?:[^{q}\\]|\\[\s\S]|{q}+[^\s,;:)\]}}{q}])*{q}?"
        )
    };
    let quoted = format!("{}|{}", quoted('"'), quoted('\''));
    let other = r#"\[[^\]]*\]?|\{[^}]*\}?|[^\s"'<>&](?:[^\s"'<>&]|["'<>]+[^\s"'<>&,;:)\]}.])*"#;
    let made = |rule: &str| Regex::new(&format!("(?i){rule}")).expect("a rule of the log");
    Rules {
        start: made(r"[a-z][a-z0-9+.-]{0,20}://"),
        tail: made(r#"^(?:[^\s"'<>]|["'<>]+[^\s"'<>,;:)\]}.])*"#),
        spaced: made(r"^[^\s/@:]*:[^/@\r\n]{0,200}@"),
        encoded: made(
            r#"([a-z][a-z0-9+.-]{0,20})%(?:25)*3a(?:%(?:25)*2f){2}(?:[^\s&"'<>]|["'<>]+[^\s&"'<>,;:)\]}.])*"#,
        ),
        login: made(r#"[^\s:/@"'<>=&?,;(){}\[\]…]{1,64}:[^\s@"'<>]{1,256}@([a-z0-9\[])"#),
        path: made(r#"(/(?:live|movie|series|timeshift)/)[^/\s"'<>]{1,128}/[^/\s"'<>]{1,128}/"#),
        tag: made(&format!(
            r"(<[a-z0-9_:-]{{0,40}}(?:{NAMES}|authorization|cookies?)(?:\s[^<>]{{0,200}})?>)(?:<!\[CDATA\[[\s\S]*?(?:\]\]>|$)|[^<]+)"
        )),
        line: made(&format!(r"((?:authorization|cookie){IS})[^\r\n]+")),
        scheme: made(r#"(?-u:\b)(bearer|basic)\s+[^\s"'<>,;]+"#),
        next: made(&format!(r#"((?:{HEADERS})\\*["']\s*,\s*)(?:{quoted})"#)),
        // A value that is already the sign "…" (and nothing more before the next separator) is left as it is, so that
        // cleaning a cleaned text changes nothing; any other value, one that only starts with it too, is replaced.
        pair: made(&format!(
            r#"((?:{NAMES}){IS})(?:…([\s"'<>&,;:)\]}}]|$)|{quoted}|{other})"#
        )),
        field: made(&format!("(?:{NAMES}|authorization|cookies?)$")),
        header: made(&format!("^[a-z0-9_-]*(?:{HEADERS})$")),
        host: made(r"^(?:\[[0-9a-f:.%]+\]|[a-z0-9_.-]+)(?::[0-9]+)?"),
    }
});

/// The first MAX_TEXT signs, up to the last space in them: half a word could be half a secret.
fn cut(text: &str) -> Cow<'_, str> {
    if text.len() <= MAX_TEXT {
        return Cow::Borrowed(text);
    }
    let mut units = 0;
    let mut end = 0;
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > MAX_TEXT {
            return Cow::Owned(format!("{}…", &text[..end]));
        }
        if is_js_space(c) {
            end = at + c.len_utf8();
        }
    }
    Cow::Borrowed(text)
}

/// Every address cut down to scheme and host. One look at each place: the last @ of a run is found once.
fn cut_addresses(text: &str) -> Cow<'_, str> {
    let rules = &*RULES;
    let mut out = String::new();
    let (mut at, mut run_end, mut last_at) = (0, 0, None);
    while let Some(start) = rules.start.find_at(text, at) {
        let begin = start.end();
        if begin >= run_end {
            let run = &text[begin..];
            let run = &run[..run.find(is_js_space).unwrap_or(run.len())];
            run_end = begin + run.len();
            last_at = run.rfind('@').map(|at| begin + at);
        }
        // With an @ anywhere in the run, all before the last one is taken for a user and password.
        let (mut from, mut tail) = (begin, begin);
        if let Some(last_at) = last_at.filter(|last_at| *last_at >= begin) {
            tail = last_at + 1;
        } else if let Some(login) = rules.spaced.find(&text[begin..]) {
            from = begin + login.end();
            tail = from;
        }
        // "http://…&" is what is left of an encoded address (`encoded`): what follows is not part of it.
        let end = if tail == begin && text[tail..].starts_with("…&") {
            tail + '…'.len_utf8()
        } else {
            tail + rules.tail.find(&text[tail..]).map_or(0, |tail| tail.end())
        };
        out.push_str(&text[at..start.start()]);
        out.push_str(&shortened(start.as_str(), &text[from..end]));
        at = end;
    }
    if at == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[at..]);
    Cow::Owned(out)
}

/// An address as logged: scheme, host, and "/…" when there was more. A host that may be part of a password
/// is "?".
fn shortened(scheme: &str, body: &str) -> String {
    let end = body.find(['/', '?', '#', '\\']).unwrap_or(body.len());
    let (authority, rest) = body.split_at(end);
    let at = authority.rfind('@');
    let is_unsure =
        rest.contains('@') && (at.is_some() || authority.contains([':', '"', '\'', '<', '>']));
    let place = &authority[at.map_or(0, |at| at + 1)..];
    let host = if is_unsure {
        "?"
    } else if place.starts_with('…') {
        "…"
    } else {
        RULES.host.find(place).map_or("?", |host| host.as_str())
    };
    let more = if rest.chars().any(|c| c != '/') {
        "/…"
    } else {
        ""
    };
    format!("{scheme}{host}{more}")
}

/// logSafe.ts `withoutAddresses`: the text with every address cut down to scheme and host, and without what a
/// password, token or key is said to be. Borrowed when there was nothing to cut.
pub fn clean(text: &str) -> Cow<'_, str> {
    let rules = &*RULES;
    let mut cleaned = cut(text);
    if let Cow::Owned(shorter) = cut_addresses(&cleaned) {
        cleaned = Cow::Owned(shorter);
    }
    for (rule, with) in [
        (&rules.encoded, "${1}://…"),
        (&rules.login, "…@${1}"),
        (&rules.path, "${1}…/…/"),
        (&rules.tag, "${1}…"),
        (&rules.line, "${1}…"),
        (&rules.scheme, "${1} …"),
        (&rules.next, "${1}…"),
        (&rules.pair, "${1}…${2}"),
    ] {
        if let Cow::Owned(shorter) = rule.replace_all(&cleaned, with) {
            cleaned = Cow::Owned(shorter);
        }
    }
    cleaned
}

/// Every text and every field's name in the value cleaned, in place; a field named like a secret says nothing,
/// whatever it holds.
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
        Value::Array(list) => {
            // A list of headers: names and values in turn.
            let mut is_value = false;
            for item in list {
                let is_name = item.as_str().is_some_and(|s| RULES.header.is_match(s));
                if is_value && item.is_string() {
                    *item = "…".into();
                } else {
                    scrub(item, depth + 1);
                }
                is_value = is_name;
            }
        }
        Value::Object(map) => {
            for (name, mut value) in std::mem::take(map) {
                if RULES.field.is_match(&name) {
                    value = "…".into();
                } else {
                    scrub(&mut value, depth + 1);
                }
                map.insert(clean(&name).into_owned(), value);
            }
        }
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
#[allow(dead_code)] // for what is still Node's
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
#[allow(dead_code)] // for what is still Node's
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
            serde_json::from_str(include_str!("../../../tests/cases/admin-figures.json")).unwrap();
        let cleaned = cases["clean"].as_array().unwrap();
        assert!(cleaned.len() >= 40);
        for case in cleaned {
            let text = case["in"].as_str().unwrap();
            assert_eq!(clean(text), case["out"].as_str().unwrap(), "{text}");
        }
        for case in cases["logged"].as_array().unwrap() {
            let mut event = case["in"].clone();
            scrub(&mut event, 0);
            assert_eq!(event, case["out"]);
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
    fn a_secret_says_nothing_wherever_it_stands() {
        // Every one of these was printed, whole or in part, before the review of 2026-12-22.
        let s = "hunter2x9";
        let texts = [
            format!("Authorization: Bearer {s}"),
            format!("sent Bearer {s} to it"),
            format!("cookie: a=1; b={s}"),
            format!(r#"{{"password":"{s}","x":1}}"#),
            format!(r#"{{"body":"{{\"password\":\"a\\\"{s}\"}}"}}"#),
            format!(r#"{{"password":"a\", {s}"}}"#),
            format!("password=ab\"{s} failed"),
            format!("token={s}"),
            format!("access_token={s} refreshToken={s} sid={s} key: {s}"),
            format!("u=http%3A%2F%2Fa.invalid%2F{s}"),
            format!("u=http%253A%252F%252Fa.invalid%252F{s}&x=1"),
            format!("socks5://u:{s}@p.invalid:1080"),
            format!("ftp://a.invalid/{s} ws://a.invalid/{s}"),
            format!("http://u:p\"{s}@a.invalid/x"),
            format!("http://u:p\", {s}@a.invalid/x").replace(", ", ","),
            format!("http://u:p/{s}@a.invalid/x"),
            format!("http://a.invalid/x?q=a\"{s}"),
            format!("password:\t{s} password:\n{s} password:\u{a0}{s} Bearer\u{a0}{s} Bearer\n{s}"),
            format!("tokens={s} jwt={s} session={s} signature={s} password[]={s} sig={s}"),
            format!(r#"{{"tokens":["a","{s}"],"token":{{"a":"{s}"}}}}"#),
            format!("ann:{s}@a.invalid and ann:{s}@[::1]:80"),
            format!("http://ann:my {s}@a.invalid/x"),
            format!("GET /live/ann/{s}/1.ts and /movie/{s}/{s}/2.mkv"),
            format!(
                "<password>{s}</password><a:token x=\"1\">{s}</a:token><pass><![CDATA[{s}]]></pass>"
            ),
            format!("<pass><![CDATA[a]b<{s}]]></pass> <pass><![CDATA[a]{s}"),
            format!("x?password%3D{s} password%253D{s}"),
            format!(r#"["Host","a","Authorization","Basic {s}","X-Api-Key","{s}"]"#),
            format!("{} token={s}", "x ".repeat(3000)),
            format!("ann:{}{s}@a.invalid", "y".repeat(4000)),
        ];
        for text in texts {
            let cleaned = clean(&text);
            assert!(!cleaned.contains(s), "{text} -> {cleaned}");
            assert_eq!(clean(&cleaned), cleaned, "cleaned twice");
        }
        let mut event = json!({
            "password": s, "smtpPass": [s], "token": { "a": s }, "sid": 5, "event": "secret",
            format!("http://u:{s}@a.invalid/"): 1, "groupKey": "kept", "users": 3,
            "rawHeaders": ["Host", "a", "Authorization", s],
        });
        scrub(&mut event, 0);
        assert!(!event.to_string().contains(s), "{event}");
        assert_eq!(event["sid"], "…");
        assert_eq!(event["groupKey"], "kept");
        assert_eq!(event["rawHeaders"][1], "a");
        assert_eq!(
            (&event["event"], &event["users"]),
            (&json!("secret"), &json!(3))
        );
    }

    #[test]
    fn the_worst_texts_take_no_time() {
        clean("a://b");
        let worst = [
            "a://',",
            "a://",
            "a://@",
            "a@",
            "a:",
            "a:b@",
            "aaaaaaaaaaaaaaaa",
            "pass",
            "key ",
            "pass=\\\\",
            "\\",
            "\"",
            "token=\"",
            "%25",
            "a%253a",
            "a%3a%2f%2f'",
            "bearer ",
            "authorization:",
            "password[",
            "a://b:c ",
            "'<>",
            "\u{a0}",
            "é:é@",
            "/live/a/",
            "/live/",
            "<password>",
            "<a",
            "<pass ",
            "[\"token\",",
        ];
        for piece in worst {
            for text in [
                piece.repeat(100_000 / piece.len()),
                piece.repeat(3900 / piece.len()),
            ] {
                let started = std::time::Instant::now();
                clean(&text);
                let took = started.elapsed();
                assert!(took < Duration::from_millis(20), "{piece}: {took:?}");
            }
        }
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
