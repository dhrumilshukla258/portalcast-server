//! What Rust tells Node about the streams it serves itself: "Now watching" (StreamTracker.ts) and
//! which streams played or failed (StreamFailures.ts). Both stay in Node: the admin pages, the
//! scanner and auto-hide read them there. And the security events of a refused stream link.
//!
//! `POST /__front/stream-events {seq, touches, results}` (src/infra/streamTokenOwner.ts). Touches go every
//! 2 s, one per session however many parts it asked for; results at once. A batch is sent again,
//! with the same number, until Node has answered, and Node applies a number once: a result is
//! neither lost nor counted twice. One that Node refuses (4xx) would be refused again: it is
//! dropped. While Node cannot be told, touches collapse by session and the
//! oldest results are dropped past RESULTS_MAX; the streams themselves never wait.
//!
//! An attempt that played is remembered here as in Node, so a film's parts cost one message, not
//! one each. No provider address goes out in an error text: only its host is sent.

use crate::security::Event;
use crate::stream_tokens::{Entry, Found, ItemType, Kind, Token, meta_json};
use crate::watching::Watching;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

const TOUCHES_EVERY: Duration = Duration::from_secs(2);
const CALL_LIMIT: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(1);
const TOUCHES_MAX: usize = 10_000;
const RESULTS_MAX: usize = 1000;
/// Results in one message.
const BATCH: usize = 200;
/// The touches and results of one message, as JSON; Node reads twice this (EVENTS_MAX_BYTES).
const MESSAGE_BYTES: usize = 512 * 1024;

// StreamFailures.ts.
const LIVE_ATTEMPT_BUCKET_MS: u64 = 10 * 60 * 1000;
const HEALTHY_TTL_VOD_MS: u64 = 6 * 60 * 60 * 1000;
const HEALTHY_TTL_LIVE_MS: u64 = 10 * 60 * 1000;
/// As much of an error text as Node stores.
const ERROR_MAX: usize = 300;

/// For the live replays: a channel counts anew when the clock enters the next ten minutes, which must
/// not happen in the middle of a sequence. Waits those few seconds out.
#[cfg(test)]
pub(crate) async fn away_from_a_new_count() {
    let left = LIVE_ATTEMPT_BUCKET_MS - crate::time::now_ms() % LIVE_ATTEMPT_BUCKET_MS;
    if left < 8000 {
        tokio::time::sleep(std::time::Duration::from_millis(left + 1)).await;
    }
}

/// What a route answered here records when it refuses a link, as proxy.ts and live.ts do:
/// nothing for a token that ended by age, and only an unknown one counts toward a ban. Call it with
/// `Found::Unknown` only once Node does not have the token either; a route that leaves those to Node
/// leaves it their event too.
pub fn refusal(found: &Found, path: &str, ip: &str, agent: Option<&str>) -> Option<Event> {
    let (kind, detail) = match found {
        Found::Entry(_) | Found::Ended => return None,
        Found::Unknown => ("stream_token_invalid", None),
        Found::WrongNetwork(kind) => (
            "stream_token_wrong_network",
            kind.map(|k: Kind| k.as_str().to_string()),
        ),
    };
    Some(Event {
        kind: kind.into(),
        ip: ip.into(),
        user_id: None,
        path: Some(path.into()),
        detail,
        user_agent: agent.map(String::from),
    })
}

/// StreamTracker's session key: transport, client, resource.
type Session = (&'static str, String, String);

#[derive(Default)]
struct Waiting {
    touches: HashMap<Session, Value>,
    results: VecDeque<Value>,
    dropped: u64,
    /// Attempts known to play, until when.
    healthy: HashMap<String, u64>,
    seq: u64,
}

#[derive(Default)]
pub struct StreamEvents {
    waiting: Mutex<Waiting>,
    /// "Now watching", when it is kept here (admin_desk.rs); Node hears of each touch all the same.
    pub watching: OnceLock<Arc<Watching>>,
    wake: Notify,
}

fn attempt_key(token: &Token, entry: &Entry, now: u64) -> String {
    let base = entry.attempt_id(token).unwrap_or_else(|| token.hex());
    if entry.meta.item_type == Some(ItemType::Live) {
        format!("{base}@{}", now / LIVE_ATTEMPT_BUCKET_MS)
    } else {
        base
    }
}

/// An item the failures can be counted for.
fn is_counted(entry: &Entry) -> bool {
    entry.meta.item_type.is_some() && entry.meta.item_id.as_ref().is_some_and(|id| !id.is_empty())
}

/// host[:port] of an address (logSafe.ts hostOf).
fn host_of(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// Its bytes in a message, with the comma.
fn size_of_json(value: &Value) -> usize {
    value.to_string().len() + 1
}

/// Whether Node's answer was a 4xx (`call` gives other statuses as "400 Bad Request").
fn is_refused(error: &str) -> bool {
    matches!(error.as_bytes(), [b'4', b'0'..=b'9', b'0'..=b'9', rest @ ..] if rest.first().is_none_or(|c| *c == b' '))
}

/// Every http address in the text replaced, as Node's sanitizeError does.
fn without_addresses(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = [rest.find("http://"), rest.find("https://")]
        .into_iter()
        .flatten()
        .min()
    {
        out.push_str(&rest[..at]);
        out.push_str("<url>");
        let end = rest[at..]
            .find(char::is_whitespace)
            .map_or(rest.len(), |n| at + n);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out.chars().take(ERROR_MAX).collect()
}

impl StreamEvents {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// streamTracker.touch: `transport` is "proxy", "live" or "vod", `ip` the front door's peer (as
    /// Node's request.info.remoteAddress), `resource` the session's key text.
    pub fn touch(&self, transport: &'static str, ip: &str, resource: &str, entry: &Entry) {
        if let Some(watching) = self.watching.get() {
            let meta = crate::watching::Meta {
                kind: entry.meta.kind.map(Kind::as_str),
                label: entry.meta.label.as_deref(),
                category: entry.meta.category.as_deref(),
            };
            let (user, now) = (Some(&*entry.user), crate::time::now_ms());
            watching.touch(transport, ip, resource, user, meta, now);
        }
        let session = (transport, ip.to_string(), resource.to_string());
        let mut waiting = self.waiting();
        if waiting.touches.len() >= TOUCHES_MAX && !waiting.touches.contains_key(&session) {
            return;
        }
        let meta = &entry.meta;
        let mut touch = serde_json::json!({
            "type": transport, "ip": ip, "resource": resource, "user": &*entry.user,
            "meta": {
                "kind": meta.kind.map(Kind::as_str),
                "label": meta.label.as_deref(),
                "category": meta.category.as_deref(),
            },
        });
        // A live segment has no name: what waits for its channel stays, as in StreamTracker.
        if let Some(before) = waiting.touches.get(&session) {
            for what in ["kind", "label", "category"] {
                if touch["meta"][what].is_null() {
                    touch["meta"][what] = before["meta"][what].clone();
                }
            }
        }
        waiting.touches.insert(session, touch);
    }

    /// recordSuccess: bytes of the stream are flowing.
    pub fn succeeded(&self, token: &Token, entry: &Entry, now: u64) {
        if !is_counted(entry) {
            return;
        }
        let attempt = attempt_key(token, entry, now);
        let mut waiting = self.waiting();
        if waiting.healthy.get(&attempt).is_some_and(|t| *t > now) {
            return;
        }
        let ttl = if entry.meta.item_type == Some(ItemType::Live) {
            HEALTHY_TTL_LIVE_MS
        } else {
            HEALTHY_TTL_VOD_MS
        };
        waiting.healthy.insert(attempt, now + ttl);
        self.result(waiting, token, entry, serde_json::json!({ "ok": true }));
    }

    /// recordFailure. `status`: the provider's; `address`: what was asked (only its host is sent).
    pub fn failed(
        &self,
        token: &Token,
        entry: &Entry,
        status: Option<u16>,
        error: &str,
        address: Option<&str>,
        now: u64,
    ) {
        if !is_counted(entry) {
            return;
        }
        let attempt = attempt_key(token, entry, now);
        let mut waiting = self.waiting();
        let played = waiting.healthy.get(&attempt).is_some_and(|t| *t > now);
        if played && entry.meta.item_type != Some(ItemType::Live) {
            return;
        }
        waiting.healthy.remove(&attempt);
        let failure = serde_json::json!({
            "ok": false,
            "status": status,
            "error": without_addresses(error),
            "host": address.and_then(host_of),
        });
        self.result(waiting, token, entry, failure);
    }

    fn result(
        &self,
        mut waiting: MutexGuard<'_, Waiting>,
        token: &Token,
        entry: &Entry,
        mut result: Value,
    ) {
        result["token"] = token.hex().into();
        result["meta"] = Value::Object(meta_json(&entry.meta, entry.attempt_id(token)));
        if waiting.results.len() >= RESULTS_MAX {
            waiting.results.pop_front();
            waiting.dropped += 1;
        }
        waiting.results.push_back(result);
        drop(waiting);
        self.wake.notify_one();
    }

    /// Forgets attempts whose time is over; with StreamTokens::sweep.
    pub fn sweep(&self, now: u64) {
        self.waiting().healthy.retain(|_, until| *until >= now);
    }

    /// The next message; None when there is nothing to tell.
    fn take(&self) -> Option<Value> {
        let mut waiting = self.waiting();
        if waiting.touches.is_empty() && waiting.results.is_empty() {
            return None;
        }
        waiting.seq += 1;
        let mut room = MESSAGE_BYTES;
        let mut results = Vec::new();
        while results.len() < BATCH
            && let Some(size) = waiting.results.front().map(size_of_json)
        {
            if size > room && !results.is_empty() {
                break;
            }
            let result = waiting.results.pop_front();
            if size > room {
                waiting.dropped += 1; // alone too big for any message
            } else {
                room -= size;
                results.extend(result);
            }
        }
        // What does not fit goes in the next message.
        let mut full = false;
        let touches: Vec<Value> = waiting
            .touches
            .extract_if(|_, touch| {
                let size = size_of_json(touch);
                if size > MESSAGE_BYTES {
                    return true;
                }
                full = full || size > room;
                if !full {
                    room -= size;
                }
                !full
            })
            .map(|(_, touch)| touch)
            .filter(|touch| size_of_json(touch) <= MESSAGE_BYTES)
            .collect();
        Some(serde_json::json!({ "seq": waiting.seq, "touches": touches, "results": results }))
    }

    fn take_dropped(&self) -> u64 {
        std::mem::take(&mut self.waiting().dropped)
    }
}

/// Tells Node, one message at a time, as long as the server runs. `call` sends the body to
/// `POST /__front/stream-events` and is Ok on a 200; any other status is the error, as text.
pub async fn tell_node<F, Fut>(events: Arc<StreamEvents>, call: F)
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut refused = false;
    loop {
        tokio::select! {
            () = events.wake.notified() => {}
            () = tokio::time::sleep(TOUCHES_EVERY) => {}
        }
        while let Some(message) = events.take() {
            let mut failing = false;
            loop {
                let answered = match tokio::time::timeout(CALL_LIMIT, call(message.clone())).await {
                    Ok(answered) => answered,
                    Err(_) => Err("no answer in time".into()),
                };
                match answered {
                    Ok(()) => {
                        refused = false;
                        break;
                    }
                    Err(error) if is_refused(&error) => {
                        if !refused {
                            crate::front::log(
                                serde_json::json!({ "event": "stream_events_refused", "error": error }),
                            );
                        }
                        refused = true;
                        break;
                    }
                    Err(error) => {
                        if !failing {
                            crate::front::log(
                                serde_json::json!({ "event": "stream_events_not_told", "error": error }),
                            );
                        }
                        failing = true;
                        tokio::time::sleep(RETRY).await;
                    }
                }
            }
            if failing {
                crate::front::log(serde_json::json!({
                    "event": "stream_events_told", "dropped": events.take_dropped(),
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream_tokens::{Meta, Own, StreamTokens};

    fn stream(item_type: ItemType) -> (Token, Arc<Entry>) {
        let tokens = StreamTokens::default();
        let meta = Arc::new(Meta {
            kind: Some(Kind::Movie),
            label: Some("A film".into()),
            item_type: Some(item_type),
            item_id: Some("7".into()),
            ..Meta::default()
        });
        let token = tokens.mint("http://a.invalid/1", "v", None, &meta, Own::default(), 0);
        match tokens.resolve(&token, "", 0) {
            Found::Entry(entry) => (token, entry),
            _ => panic!("just minted"),
        }
    }

    #[test]
    fn a_play_is_one_result_and_one_session() {
        let events = StreamEvents::default();
        let (token, entry) = stream(ItemType::Movie);
        assert!(events.take().is_none());
        for part in 0..50 {
            events.touch("proxy", "10.0.0.2", "http://a.invalid", &entry);
            events.succeeded(&token, &entry, part);
        }
        // Once it played, a part that fails is not a strike.
        events.failed(&token, &entry, Some(404), "gone", None, 100);
        let message = events.take().unwrap();
        assert_eq!(message["seq"], 1);
        assert_eq!(message["touches"].as_array().unwrap().len(), 1);
        assert_eq!(message["touches"][0]["meta"]["label"], "A film");
        assert_eq!(
            message["results"],
            serde_json::json!([{"ok": true, "token": token.hex(), "meta": {
                "kind": "movie", "label": "A film", "itemType": "movie", "itemId": "7", "attemptId": token.hex(),
            }}])
        );
        assert!(events.take().is_none());
        events.sweep(HEALTHY_TTL_VOD_MS + 1);
        events.failed(
            &token,
            &entry,
            Some(404),
            "gone",
            None,
            HEALTHY_TTL_VOD_MS + 1,
        );
        assert_eq!(events.take().unwrap()["results"][0]["status"], 404);
    }

    #[test]
    fn a_nameless_touch_keeps_the_name() {
        let events = StreamEvents::default();
        let (_, channel) = stream(ItemType::Live);
        let tokens = StreamTokens::default();
        let nameless = Arc::new(Meta::default());
        let token = tokens.mint("x", "v", None, &nameless, Own::default(), 0);
        let Found::Entry(segment) = tokens.resolve(&token, "", 0) else {
            panic!("just minted");
        };
        for entry in [&segment, &channel, &segment] {
            events.touch("live", "10.0.0.2", "channel", entry);
        }
        let message = events.take().unwrap();
        assert_eq!(message["touches"].as_array().unwrap().len(), 1);
        assert_eq!(message["touches"][0]["meta"]["label"], "A film");
        assert_eq!(message["touches"][0]["meta"]["kind"], "movie");
    }

    #[test]
    fn a_failure_names_the_host_only() {
        let events = StreamEvents::default();
        let (token, entry) = stream(ItemType::Live);
        events.succeeded(&token, &entry, 0);
        events.failed(
            &token,
            &entry,
            None,
            "connect https://cdn.invalid:8080/user/pass/1.ts failed",
            Some("https://cdn.invalid:8080/user/pass/1.ts"),
            1,
        );
        let message = events.take().unwrap();
        // Live: a failure after a success counts.
        assert_eq!(message["results"].as_array().unwrap().len(), 2);
        let failure = &message["results"][1];
        assert_eq!(failure["error"], "connect <url> failed");
        assert_eq!(failure["host"], "cdn.invalid:8080");
        assert!(!message.to_string().contains("pass"));
    }

    #[test]
    fn a_message_stays_under_what_node_reads() {
        let events = StreamEvents::default();
        let (token, entry) = stream(ItemType::Movie);
        let long = "x".repeat(60_000);
        for n in 0..40 {
            events.touch("proxy", "10.0.0.2", &format!("{n}{long}"), &entry);
        }
        events.touch("proxy", "10.0.0.2", &"y".repeat(MESSAGE_BYTES), &entry);
        events.succeeded(&token, &entry, 0);
        let (mut touches, mut results, mut messages) = (0, 0, 0);
        while let Some(message) = events.take() {
            assert!(message.to_string().len() < MESSAGE_BYTES + 100);
            touches += message["touches"].as_array().unwrap().len();
            results += message["results"].as_array().unwrap().len();
            messages += 1;
            assert!(messages < 20);
        }
        // All but the one no message has room for.
        assert_eq!((touches, results), (40, 1));
    }

    #[tokio::test]
    async fn a_refused_message_is_dropped() {
        assert!(is_refused("400 Bad Request") && is_refused("413 Payload Too Large"));
        assert!(!is_refused("503 Service Unavailable") && !is_refused("no answer in time"));
        let events = Arc::new(StreamEvents::default());
        let (sender, mut told) = tokio::sync::mpsc::unbounded_channel();
        let teller = tokio::spawn(tell_node(events.clone(), move |message: Value| {
            let first = message["seq"] == 1;
            let _ = sender.send(message);
            async move {
                if first {
                    Err("413 Payload Too Large".into())
                } else {
                    Ok(())
                }
            }
        }));
        let limit = Duration::from_secs(10);
        let (token, entry) = stream(ItemType::Movie);
        events.succeeded(&token, &entry, 0);
        let first = tokio::time::timeout(limit, told.recv()).await.unwrap();
        assert_eq!(first.unwrap()["seq"], 1);
        events.touch("proxy", "10.0.0.2", "x", &entry);
        let next = tokio::time::timeout(limit, told.recv()).await.unwrap();
        assert_eq!(next.unwrap()["seq"], 2, "not the refused one again");
        teller.abort();
    }

    #[tokio::test]
    async fn a_lost_answer_repeats_the_same_message() {
        let events = Arc::new(StreamEvents::default());
        let calls: Arc<Mutex<Vec<Value>>> = Arc::default();
        let told = |n: usize| {
            let calls = calls.clone();
            async move {
                for _ in 0..200 {
                    if calls.lock().unwrap().len() >= n {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                panic!("not told {n} times in 10 s");
            }
        };
        let seen = calls.clone();
        let teller = tokio::spawn(tell_node(events.clone(), move |message| {
            let mut calls = seen.lock().unwrap();
            calls.push(message);
            let first = calls.len() == 1;
            async move { if first { Err("down".into()) } else { Ok(()) } }
        }));
        let (token, entry) = stream(ItemType::Movie);
        events.succeeded(&token, &entry, 0);
        told(2).await;
        events.touch("proxy", "10.0.0.2", "x", &entry);
        told(3).await;
        teller.abort();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0], calls[1]);
        assert_eq!(calls[1]["seq"], 1);
        assert_eq!(calls[2]["seq"], 2);
    }
}
