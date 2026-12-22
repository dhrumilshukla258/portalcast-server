//! "Now watching" (src/services/StreamTracker.ts): who is playing what, from the requests the proxy and
//! live routes answer. HLS has no start or end, so a session is a client and a resource that is
//! "touched" by each request and ends when it has been quiet for the idle time.
//!
//! Differences from Node, on purpose: a session ends exactly when its idle time has passed, looked at
//! when someone asks (Node sweeps every 10 s, so keeps it up to 10 s longer); nothing runs on a timer;
//! at most `MAX_SESSIONS` are kept (a new one past that is not noted) and a text is cut to `MAX_TEXT`
//! characters, so the memory is bounded whatever clients send.
//!
//! What goes out to an admin holds the client's address (the page shows it) but not the session key
//! (which holds the resource too): a session has an opaque `key`, and `resource` is "unknown" (the page
//! shows it only when a title has no name).

#![allow(dead_code)] // wired by the lead

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub const MAX_SESSIONS: usize = 10_000;
const MAX_TEXT: usize = 200;
/// Between two looks for ended sessions made by a touch.
const SWEEP_EVERY_MS: u64 = 10_000;
/// settings.ts `streamIdleTimeoutMs`.
pub const DEFAULT_IDLE_MS: u64 = 60_000;

/// What a request says of what it plays; what is left out stays as it was.
#[derive(Clone, Copy, Debug, Default)]
pub struct Meta<'a> {
    /// "live", "movie" or "series".
    pub kind: Option<&'a str>,
    pub label: Option<&'a str>,
    pub category: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// Which session was first: ties in `started_at` keep this order, as Node's Map does.
    pub seq: u64,
    /// "proxy", "live" or "vod".
    pub transport: String,
    pub ip: String,
    pub resource: String,
    pub user: Option<String>,
    pub kind: Option<String>,
    pub label: Option<String>,
    pub category: Option<String>,
    pub started_at: u64,
    pub last_seen: u64,
}

struct Inner {
    idle_ms: u64,
    next_seq: u64,
    last_sweep: u64,
    sessions: HashMap<String, Session>,
}

pub struct Watching(Mutex<Inner>);

fn cut(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

impl Watching {
    pub fn new(idle_ms: u64) -> Watching {
        Watching(Mutex::new(Inner {
            idle_ms,
            next_seq: 0,
            last_sweep: 0,
            sessions: HashMap::new(),
        }))
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The setting `streamIdleTimeoutMs`, when it is saved.
    pub fn set_idle(&self, idle_ms: u64) {
        self.inner().idle_ms = idle_ms;
    }

    /// streamTracker.touch. `user` and `meta`, when left out, keep what the session already had.
    pub fn touch(
        &self,
        transport: &str,
        ip: &str,
        resource: &str,
        user: Option<&str>,
        meta: Meta<'_>,
        now: u64,
    ) {
        let resource = cut(resource);
        let key = format!("{transport}:{ip}:{resource}");
        let mut inner = self.inner();
        if now.saturating_sub(inner.last_sweep) >= SWEEP_EVERY_MS
            || inner.sessions.len() >= MAX_SESSIONS
        {
            inner.sweep(now);
        }
        if inner.sessions.len() >= MAX_SESSIONS && !inner.sessions.contains_key(&key) {
            return;
        }
        let seq = inner.next_seq;
        let before = inner.sessions.get(&key);
        let pick = |new: Option<&str>, old: Option<&String>| new.map(cut).or_else(|| old.cloned());
        let session = Session {
            seq: before.map_or(seq, |b| b.seq),
            transport: transport.to_string(),
            ip: ip.to_string(),
            resource,
            user: pick(user, before.and_then(|b| b.user.as_ref())),
            kind: pick(meta.kind, before.and_then(|b| b.kind.as_ref())),
            label: pick(meta.label, before.and_then(|b| b.label.as_ref())),
            category: pick(meta.category, before.and_then(|b| b.category.as_ref())),
            started_at: before.map_or(now, |b| b.started_at),
            last_seen: now,
        };
        if before.is_none() {
            inner.next_seq += 1;
        }
        inner.sessions.insert(key, session);
    }

    /// streamTracker.list: oldest first.
    pub fn list(&self, now: u64) -> Vec<Session> {
        let mut inner = self.inner();
        inner.sweep(now);
        let mut all: Vec<Session> = inner.sessions.values().cloned().collect();
        all.sort_by_key(|s| (s.started_at, s.seq));
        all
    }

    /// streamTracker.count.
    pub fn count(&self, now: u64) -> usize {
        let mut inner = self.inner();
        inner.sweep(now);
        inner.sessions.len()
    }

    /// `GET /api/admin/streams`.
    pub fn streams_json(&self, now: u64) -> String {
        let list = self.list(now);
        let sessions: Vec<Value> = list
            .iter()
            .map(|s| {
                json!({
                    "key": format!("s{}", s.seq),
                    "type": s.transport,
                    "ip": s.ip,
                    "resource": "unknown",
                    "user": s.user,
                    "kind": s.kind,
                    "label": s.label,
                    "category": s.category,
                    "startedAt": s.started_at,
                    "lastSeen": s.last_seen,
                })
            })
            .collect();
        json!({ "count": sessions.len(), "sessions": sessions }).to_string()
    }

    /// The overview's "watching": one row per person and title (a playback can open several sessions).
    pub fn rows(&self, now: u64) -> Vec<Value> {
        struct Row {
            user: Option<String>,
            title: Option<String>,
            kind: Option<String>,
            category: Option<String>,
            started_at: u64,
        }
        let mut at: HashMap<String, usize> = HashMap::new();
        let mut rows: Vec<Row> = Vec::new();
        for s in self.list(now) {
            let who = s.user.as_deref().unwrap_or(&s.ip);
            let what = s.label.as_deref().unwrap_or(&s.resource);
            let key = format!("{who}|{what}");
            let row = Row {
                user: s.user.clone(),
                title: s.label.clone(),
                kind: s
                    .kind
                    .clone()
                    .or_else(|| (s.transport == "live").then(|| "live".to_string())),
                category: s.category.clone(),
                started_at: s.started_at,
            };
            match at.get(&key) {
                Some(&i) => {
                    if row.started_at < rows[i].started_at {
                        rows[i] = row;
                    }
                }
                None => {
                    at.insert(key, rows.len());
                    rows.push(row);
                }
            }
        }
        rows.sort_by_key(|r| r.started_at);
        rows.into_iter()
            .map(|r| {
                json!({
                    "user": r.user, "title": r.title, "kind": r.kind,
                    "category": r.category, "startedAt": r.started_at,
                })
            })
            .collect()
    }
}

impl Inner {
    fn sweep(&mut self, now: u64) {
        self.last_sweep = now;
        let cutoff = now.saturating_sub(self.idle_ms);
        self.sessions.retain(|_, s| s.last_seen >= cutoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000_000;

    fn meta<'a>(kind: &'a str, label: &'a str) -> Meta<'a> {
        Meta {
            kind: Some(kind),
            label: Some(label),
            category: Some("Drama"),
        }
    }

    /// StreamTracker.ts's own lists over a scripted day (rust/tests/cases/gen-admin-figures.ts).
    #[test]
    fn lists_equal_node() {
        let cases: Value =
            serde_json::from_str(include_str!("../tests/cases/admin-figures.json")).unwrap();
        let w = &cases["watching"];
        let seen = Watching::new(w["idle"].as_u64().unwrap());
        let mut looks = 0;
        for step in w["steps"].as_array().unwrap() {
            let now = T0 + step["at"].as_u64().unwrap();
            if let Some(t) = step.get("touch") {
                let m = Meta {
                    kind: t["kind"].as_str(),
                    label: t["label"].as_str(),
                    category: t["category"].as_str(),
                };
                seen.touch(
                    t["type"].as_str().unwrap(),
                    t["ip"].as_str().unwrap(),
                    t["resource"].as_str().unwrap(),
                    t["user"].as_str(),
                    m,
                    now,
                );
            } else {
                looks += 1;
                assert_eq!(seen.count(now), step["count"].as_u64().unwrap() as usize);
                let list = seen.list(now);
                let want = step["sessions"].as_array().unwrap();
                assert_eq!(list.len(), want.len());
                for (got, want) in list.iter().zip(want) {
                    assert_eq!(got.transport, want["type"].as_str().unwrap());
                    assert_eq!(got.resource, want["resource"].as_str().unwrap());
                    assert_eq!(got.user.as_deref(), want["user"].as_str());
                    assert_eq!(got.kind.as_deref(), want["kind"].as_str());
                    assert_eq!(got.label.as_deref(), want["label"].as_str());
                    assert_eq!(got.category.as_deref(), want["category"].as_str());
                    assert_eq!(got.started_at, T0 + want["startedAt"].as_u64().unwrap());
                    assert_eq!(got.last_seen, T0 + want["lastSeen"].as_u64().unwrap());
                }
                let rows: Vec<Value> = seen
                    .rows(now)
                    .into_iter()
                    .map(|mut r| {
                        r["startedAt"] = (r["startedAt"].as_u64().unwrap() - T0).into();
                        r
                    })
                    .collect();
                assert_eq!(Value::Array(rows), step["rows"], "rows at {}", step["at"]);
            }
        }
        assert!(looks >= 8, "{looks} looks replayed");
    }

    #[test]
    fn what_goes_out_has_no_resource_or_key() {
        let seen = Watching::new(DEFAULT_IDLE_MS);
        seen.touch(
            "live",
            "203.0.113.7",
            "chan-9",
            Some("anna"),
            meta("live", "News"),
            T0,
        );
        let out = seen.streams_json(T0 + 1);
        assert!(!out.contains("chan-9"));
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["count"], 1);
        assert_eq!(parsed["sessions"][0]["resource"], "unknown");
        assert_eq!(parsed["sessions"][0]["ip"], "203.0.113.7");
        assert_eq!(parsed["sessions"][0]["label"], "News");
    }

    #[test]
    fn a_session_ends_when_idle_and_memory_is_bounded() {
        let seen = Watching::new(1000);
        seen.touch("proxy", "a", "r", None, Meta::default(), T0);
        assert_eq!(seen.count(T0 + 1000), 1);
        assert_eq!(seen.count(T0 + 1001), 0);
        for i in 0..MAX_SESSIONS + 50 {
            seen.touch(
                "proxy",
                "a",
                &format!("r{i}"),
                None,
                Meta::default(),
                T0 + 5000,
            );
        }
        assert_eq!(seen.count(T0 + 5000), MAX_SESSIONS);
        let long = "x".repeat(5000);
        seen.touch("vod", "b", "long", None, meta("movie", &long), T0 + 5000);
        assert!(
            seen.list(T0 + 5000)
                .iter()
                .all(|s| s.label.as_ref().is_none_or(|l| l.len() <= MAX_TEXT))
        );
    }

    #[test]
    fn later_touches_keep_what_was_known() {
        let seen = Watching::new(DEFAULT_IDLE_MS);
        seen.touch("live", "a", "c", Some("anna"), meta("live", "News"), T0);
        seen.touch("live", "a", "c", None, Meta::default(), T0 + 5000);
        let list = seen.list(T0 + 6000);
        assert_eq!(list[0].user.as_deref(), Some("anna"));
        assert_eq!(list[0].label.as_deref(), Some("News"));
        assert_eq!((list[0].started_at, list[0].last_seen), (T0, T0 + 5000));
    }
}
