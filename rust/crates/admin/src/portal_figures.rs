//! The figures Admin shows of what the server asks the outside: the portal request numbers
//! (RequestMetrics.ts, `GET /api/admin/portal-metrics`), the play-link times (linkTimings.ts), the hourly
//! count of every request by destination (outboundTraffic.ts) and when the portal last answered.
//!
//! Counts and times only: never an address, a command or a token. Everything is bounded and nothing
//! runs on a timer of its own: `roll` is called once an hour (`keep`), the rest on events.
//!
//! Where Rust differs from Node on purpose: at most `KINDS_MAX` kinds of destination are counted (more
//! go to "other"); a kind's name is cleaned and cut to 80 characters.

use crate::log::{self, Level};
use crate::time::iso;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

const BUCKET_MS: u64 = 60_000;
const HISTORY_MS: u64 = 6 * 60 * 60 * 1000;
const MAX_BUCKETS: usize = (HISTORY_MS / BUCKET_MS) as usize;
const MAX_RECENT: usize = 200;
/// linkTimings.ts MAX.
const MAX_SAMPLES: usize = 500;
const KINDS_MAX: usize = 200;
const KIND_UNITS: usize = 80;
/// What one message of counts may add for one line (outboundTraffic.ts `addFrontOutbound`).
const MAX_REPEAT: u64 = 10_000;
pub const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Live,
    Movie,
    Series,
    Epg,
    Auth,
    Other,
}

impl Category {
    const ALL: [Category; 6] = [
        Category::Live,
        Category::Movie,
        Category::Series,
        Category::Epg,
        Category::Auth,
        Category::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Category::Live => "live",
            Category::Movie => "movie",
            Category::Series => "series",
            Category::Epg => "epg",
            Category::Auth => "auth",
            Category::Other => "other",
        }
    }

    /// A name from the provider's counts (provider_counts.rs); any other is "other".
    pub fn of(name: &str) -> Category {
        Category::ALL
            .into_iter()
            .find(|c| c.name() == name)
            .unwrap_or(Category::Other)
    }

    fn at(self) -> usize {
        self as usize
    }
}

/// The three kinds of play-link time (linkTimings.ts).
pub const LINK_KINDS: [&str; 3] = ["live", "movie", "other"];

/// When the portal last answered and last could not be reached, in ms (0: never).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contact {
    pub answered: u64,
    pub failed: u64,
}

struct Request {
    at: u64,
    category: Category,
    ok: bool,
    status: Option<u16>,
}

struct Bucket {
    start: u64,
    count: u64,
    errors: u64,
}

struct Sample {
    at: u64,
    ms: u64,
    ok: bool,
}

struct Hour {
    at: u64,
    total: u64,
    kinds: Vec<(String, u64)>,
}

struct State {
    since: u64,
    total: u64,
    errors: u64,
    by_category: [u64; 6],
    buckets: VecDeque<Bucket>,
    recent: VecDeque<Request>,
    /// In the order first seen.
    kinds: Vec<(String, u64)>,
    last_hour: Option<Hour>,
    /// By kind, in the order first seen.
    links: Vec<(&'static str, VecDeque<Sample>)>,
    contact: Contact,
}

pub struct Figures(Mutex<State>);

fn event_of(r: &Request) -> Value {
    let mut event = json!({
        "timestamp": iso(r.at),
        "category": r.category.name(),
        "outcome": if r.ok { "success" } else { "error" },
    });
    if let Some(status) = r.status {
        event["statusCode"] = status.into();
    }
    event
}

/// A destination's name as kept: cleaned and cut.
fn kind_name(kind: &str) -> String {
    let cleaned = log::clean(kind);
    cleaned.chars().take(KIND_UNITS).collect()
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    let at = ((p / 100.0) * sorted.len() as f64).floor() as usize;
    sorted[at.min(sorted.len() - 1)]
}

/// linkTimings.ts `fmt`: "820 ms" or "1.4 s" (toFixed(1) rounds a tie up, Rust's format to even).
fn seconds_or_ms(ms: u64) -> String {
    if ms < 1000 {
        return format!("{ms} ms");
    }
    if ms % 500 == 250 {
        let tenths = ms / 100 + 1;
        return format!("{}.{} s", tenths / 10, tenths % 10);
    }
    format!("{:.1} s", ms as f64 / 1000.0)
}

impl Figures {
    pub fn new(now: u64) -> Figures {
        Figures(Mutex::new(State {
            since: now,
            total: 0,
            errors: 0,
            by_category: [0; 6],
            buckets: VecDeque::new(),
            recent: VecDeque::new(),
            kinds: Vec::new(),
            last_hour: None,
            links: Vec::new(),
            contact: Contact::default(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// requestMetrics.record, `n` times over: one request to the portal and how it went.
    #[allow(dead_code)] // for what is still Node's
    pub fn asked(&self, category: Category, ok: bool, status: Option<u16>, now: u64) {
        self.asked_many(category, ok, status, 1, now);
    }

    /// The same `n` times (what the provider's counts hand over); at most `MAX_REPEAT`.
    pub fn asked_many(&self, category: Category, ok: bool, status: Option<u16>, n: u64, now: u64) {
        let n = n.min(MAX_REPEAT);
        if n == 0 {
            return;
        }
        let request = Request {
            at: now,
            category,
            ok,
            status,
        };
        // Built before the lock, and only when an admin follows: nothing to do for nobody.
        let live = log::is_following_requests().then(|| event_of(&request));
        let mut s = self.state();
        s.total += n;
        s.by_category[category.at()] += n;
        if !ok {
            s.errors += n;
        }
        let start = now / BUCKET_MS * BUCKET_MS;
        if s.buckets.back().is_none_or(|b| b.start != start) {
            s.buckets.push_back(Bucket {
                start,
                count: 0,
                errors: 0,
            });
            if s.buckets.len() > MAX_BUCKETS {
                s.buckets.pop_front();
            }
        }
        if let Some(last) = s.buckets.back_mut() {
            last.count += n;
            if !ok {
                last.errors += n;
            }
        }
        for _ in 0..n.min(MAX_RECENT as u64) {
            if s.recent.len() >= MAX_RECENT {
                s.recent.pop_front();
            }
            s.recent.push_back(Request {
                at: now,
                category,
                ok,
                status,
            });
        }
        drop(s);
        if let Some(event) = live {
            for _ in 0..n.min(MAX_RECENT as u64) {
                log::offer_request(event.clone());
            }
        }
    }

    /// `GET /api/admin/portal-metrics`.
    pub fn snapshot(&self, now: u64) -> String {
        let s = self.state();
        let from = now.saturating_sub(HISTORY_MS);
        let timeline: Vec<Value> = s
            .buckets
            .iter()
            .filter(|b| b.start >= from)
            .map(|b| json!({ "bucket": iso(b.start), "count": b.count, "errorCount": b.errors }))
            .collect();
        let by_category = Category::ALL
            .iter()
            .map(|c| format!("\"{}\":{}", c.name(), s.by_category[c.at()]))
            .collect::<Vec<_>>()
            .join(",");
        let recent: Vec<Value> = s.recent.iter().map(event_of).collect();
        format!(
            "{{\"totalRequests\":{},\"totalErrors\":{},\"since\":\"{}\",\"byCategory\":{{{}}},\"timeline\":{},\"recent\":{}}}",
            s.total,
            s.errors,
            iso(s.since),
            by_category,
            Value::Array(timeline),
            Value::Array(recent),
        )
    }

    /// `portalRequests`, `portalErrors` and `portalSince` of the overview.
    pub fn totals(&self) -> (u64, u64, String) {
        let s = self.state();
        (s.total, s.errors, iso(s.since))
    }

    /// outboundTraffic.ts `countOutbound`: a request went out, by kind ("portal itv/create_link").
    pub fn outbound(&self, kind: &str, n: u64) {
        let name = kind_name(kind);
        let mut s = self.state();
        let at = s.kinds.iter().position(|(k, _)| *k == name);
        match at {
            Some(i) => s.kinds[i].1 += n,
            None if s.kinds.len() < KINDS_MAX => s.kinds.push((name, n)),
            None => match s.kinds.iter().position(|(k, _)| k == "other") {
                Some(i) => s.kinds[i].1 += n,
                None => s.kinds.push(("other".into(), n)),
            },
        }
    }

    /// linkTimings.ts `recordLinkTime`.
    pub fn link(&self, kind: &str, ms: u64, ok: bool, now: u64) {
        let kind = LINK_KINDS
            .into_iter()
            .find(|k| *k == kind)
            .unwrap_or("other");
        let mut s = self.state();
        let at = match s.links.iter().position(|(k, _)| *k == kind) {
            Some(i) => i,
            None => {
                s.links.push((kind, VecDeque::new()));
                s.links.len() - 1
            }
        };
        let list = &mut s.links[at].1;
        list.push_back(Sample { at: now, ms, ok });
        while list.len() > MAX_SAMPLES {
            list.pop_front();
        }
    }

    /// linkTimings.ts `linkTimingSummary`, in the order the kinds were first seen: per kind over the
    /// last `since_ms`, the count, the failures and p50, p90, p99 and max in ms.
    fn summaries(&self, since_ms: u64, now: u64) -> Vec<(&'static str, Value)> {
        let s = self.state();
        let from = now.saturating_sub(since_ms);
        let mut out = Vec::new();
        for (kind, list) in &s.links {
            let recent: Vec<&Sample> = list.iter().filter(|x| x.at >= from).collect();
            if recent.is_empty() {
                continue;
            }
            let mut ok: Vec<u64> = recent.iter().filter(|x| x.ok).map(|x| x.ms).collect();
            ok.sort_unstable();
            let at = |p| if ok.is_empty() { 0 } else { percentile(&ok, p) };
            out.push((
                *kind,
                json!({
                    "n": recent.len(), "failed": recent.len() - ok.len(),
                    "p50": at(50.0), "p90": at(90.0), "p99": at(99.0),
                    "max": ok.last().copied().unwrap_or(0),
                }),
            ));
        }
        out
    }

    /// The same as one object.
    pub fn link_summary(&self, since_ms: u64, now: u64) -> Value {
        Value::Object(
            self.summaries(since_ms, now)
                .into_iter()
                .map(|(kind, v)| (kind.to_string(), v))
                .collect(),
        )
    }

    /// The last full hour's total (the overview's `outboundLastHour`); None before the first hour.
    pub fn outbound_last_hour(&self) -> Option<u64> {
        self.state().last_hour.as_ref().map(|h| h.total)
    }

    /// outboundTraffic.ts `outboundStats`: the last full hour and the hour so far.
    #[allow(dead_code)] // for what is still Node's
    pub fn outbound_stats(&self) -> Value {
        let s = self.state();
        let by_count = |kinds: &[(String, u64)]| {
            let mut sorted = kinds.to_vec();
            sorted.sort_by_key(|kind| std::cmp::Reverse(kind.1));
            Value::Object(sorted.into_iter().map(|(k, n)| (k, n.into())).collect())
        };
        json!({
            "lastHour": s.last_hour.as_ref().map(|h| json!({
                "at": iso(h.at), "total": h.total, "byKind": by_count(&h.kinds),
            })),
            "thisHour": by_count(&s.kinds),
        })
    }

    /// outboundTraffic.ts `noteOutboundResult` and the `portalAnsweredAt` and `portalFailedAt` of
    /// `addFrontOutbound`: the portal answered (any status counts) or could not be reached.
    #[allow(dead_code)] // for what is still Node's
    pub fn contact(&self, answered: bool, now: u64) {
        let mut s = self.state();
        if answered {
            s.contact.answered = now;
        } else {
            s.contact.failed = now;
        }
    }

    pub fn last_contact(&self) -> Contact {
        self.state().contact
    }

    /// What the provider's client tells (provider_counts.rs `Counts::take`, the body of Node's
    /// `POST /__front/outbound`): counts by kind, requests by category, link times, and the last contact.
    pub fn absorb(&self, message: &Value, now: u64) {
        if let Some(counts) = message["counts"].as_object() {
            for (kind, n) in counts {
                if let Some(n) = n.as_u64().filter(|n| *n > 0 && *n < (1 << 53)) {
                    self.outbound(kind, n);
                }
            }
        }
        for row in message["portal"].as_array().into_iter().flatten() {
            let n = row["n"].as_u64().unwrap_or(0);
            let status = row["status"].as_u64().and_then(|s| u16::try_from(s).ok());
            let category = Category::of(row["category"].as_str().unwrap_or(""));
            self.asked_many(category, row["ok"].as_bool() == Some(true), status, n, now);
        }
        for row in message["live"].as_array().into_iter().flatten() {
            let n = row["n"].as_u64().unwrap_or(0);
            let status = row["status"].as_u64().and_then(|s| u16::try_from(s).ok());
            self.asked_many(
                Category::Live,
                row["ok"].as_bool() == Some(true),
                status,
                n,
                now,
            );
        }
        for row in message["links"].as_array().into_iter().flatten() {
            let ms = row["ms"].as_u64().unwrap_or(0);
            self.link(
                row["kind"].as_str().unwrap_or(""),
                ms,
                row["ok"].as_bool() == Some(true),
                now,
            );
        }
        let mut s = self.state();
        let seen =
            |at: &Value, before: u64| at.as_u64().map_or(before, |at| before.max(at.min(now)));
        s.contact.answered = seen(&message["portalAnsweredAt"], s.contact.answered);
        s.contact.failed = seen(&message["portalFailedAt"], s.contact.failed);
    }

    /// The hourly step of outboundTraffic.ts and linkTimings.ts: keeps the hour's counts as "last
    /// hour", starts a new one, and gives the two log events. `keep` calls it once an hour, by a clock
    /// that is never set, so it does not ask the wall clock whether the hour is over.
    pub fn roll(&self, now: u64) -> Vec<Value> {
        let mut s = self.state();
        let mut kinds = std::mem::take(&mut s.kinds);
        kinds.sort_by_key(|kind| std::cmp::Reverse(kind.1));
        let total: u64 = kinds.iter().map(|k| k.1).sum();
        let mut events = Vec::new();
        if total > 0 {
            let list: Vec<String> = kinds.iter().map(|(k, n)| format!("{k} {n}")).collect();
            events.push(json!({
                "event": "outbound",
                "text": format!("[outbound] last hour: {total} requests: {}", list.join(", ")),
            }));
        }
        s.last_hour = Some(Hour {
            at: now,
            total,
            kinds,
        });
        drop(s);
        if let Some(line) = self.links_line(now) {
            events.push(json!({ "event": "links", "text": line }));
        }
        events
    }

    /// `[links] last hour: live n=14 p50 310 ms p90 820 ms max 1.4 s; ...`, or None without samples.
    fn links_line(&self, now: u64) -> Option<String> {
        let parts: Vec<String> = self
            .summaries(HOUR_MS, now)
            .iter()
            .map(|(kind, v)| {
                let n = |key: &str| v[key].as_u64().unwrap_or(0);
                let failed = if n("failed") > 0 {
                    format!(" ({} failed)", n("failed"))
                } else {
                    String::new()
                };
                format!(
                    "{kind} n={}{failed} p50 {} p90 {} max {}",
                    n("n"),
                    seconds_or_ms(n("p50")),
                    seconds_or_ms(n("p90")),
                    seconds_or_ms(n("max"))
                )
            })
            .collect();
        (!parts.is_empty()).then(|| format!("[links] last hour: {}", parts.join("; ")))
    }

    /// The summary over a day, for the overview.
    pub fn link_times(&self, now: u64) -> Value {
        self.link_summary(DAY_MS, now)
    }
}

/// Says the hour's lines once an hour. Run once, for the life of the program.
pub async fn keep(figures: std::sync::Arc<Figures>) {
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(HOUR_MS)).await;
        for event in figures.roll(crate::time::now_ms()) {
            log::say(Level::Info, event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000_000;

    fn cases() -> Value {
        serde_json::from_str(include_str!("../../../tests/cases/admin-figures.json")).unwrap()
    }

    fn at(offset: &Value) -> u64 {
        T0 + offset.as_u64().unwrap()
    }

    /// RequestMetrics.ts, linkTimings.ts and outboundTraffic.ts over a scripted two days.
    #[test]
    fn figures_equal_node() {
        let cases = cases();
        let f = Figures::new(T0);
        let mut looks = 0;
        for step in cases["figures"]["steps"].as_array().unwrap() {
            let now = at(&step["at"]);
            match step["op"].as_str().unwrap() {
                "asked" => f.asked(
                    Category::of(step["category"].as_str().unwrap()),
                    step["ok"].as_bool().unwrap(),
                    step["status"].as_u64().map(|s| s as u16),
                    now,
                ),
                "outbound" => f.outbound(step["kind"].as_str().unwrap(), 1),
                "link" => f.link(
                    step["kind"].as_str().unwrap(),
                    step["ms"].as_u64().unwrap(),
                    step["ok"].as_bool().unwrap(),
                    now,
                ),
                "roll" => {
                    let events = f.roll(now);
                    let want: Vec<&str> = step["lines"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|l| l.as_str().unwrap())
                        .collect();
                    let got: Vec<&str> =
                        events.iter().map(|e| e["text"].as_str().unwrap()).collect();
                    assert_eq!(got, want, "roll at {}", step["at"]);
                    looks += 1;
                }
                "look" => {
                    // Node's own order of keys, and the stamps relative to the start.
                    let got: Value = serde_json::from_str(&f.snapshot(now)).unwrap();
                    assert_eq!(got, step["snapshot"], "snapshot at {}", step["at"]);
                    assert_eq!(
                        f.link_summary(step["since"].as_u64().unwrap(), now),
                        step["links"]
                    );
                    assert_eq!(
                        f.outbound_stats(),
                        step["outbound"],
                        "outbound at {}",
                        step["at"]
                    );
                    looks += 1;
                }
                other => panic!("{other}"),
            }
        }
        assert!(looks >= 12, "{looks} looks replayed");
    }

    #[test]
    fn a_clock_set_back_loses_no_hour() {
        let f = Figures::new(T0);
        f.outbound("epg", 1);
        assert_eq!(f.roll(T0 - 86_400_000).len(), 1);
    }

    #[test]
    fn the_snapshot_is_written_in_nodes_key_order() {
        let f = Figures::new(T0);
        f.asked(Category::Epg, false, Some(429), T0 + 1);
        let text = f.snapshot(T0 + 2);
        let order = [
            "totalRequests",
            "totalErrors",
            "since",
            "byCategory",
            "timeline",
            "recent",
        ];
        let places: Vec<usize> = order.iter().map(|k| text.find(k).unwrap()).collect();
        assert!(places.windows(2).all(|w| w[0] < w[1]), "{text}");
        assert!(text.contains(
            "\"byCategory\":{\"live\":0,\"movie\":0,\"series\":0,\"epg\":1,\"auth\":0,\"other\":0}"
        ));
    }

    #[test]
    fn everything_is_bounded() {
        let f = Figures::new(T0);
        for i in 0..400u64 {
            f.asked(Category::Live, true, None, T0 + i * BUCKET_MS);
        }
        f.asked_many(
            Category::Movie,
            false,
            Some(500),
            1_000_000,
            T0 + 400 * BUCKET_MS,
        );
        for i in 0..600u64 {
            f.link("movie", i, true, T0);
            f.outbound(&format!("kind {i}"), 1);
        }
        let s = f.state();
        assert_eq!(s.buckets.len(), MAX_BUCKETS);
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.links[0].1.len(), MAX_SAMPLES);
        assert_eq!(s.kinds.len(), KINDS_MAX + 1);
        assert_eq!(s.total, 400 + MAX_REPEAT);
    }

    #[test]
    fn no_address_stays_in_a_kind() {
        let f = Figures::new(T0);
        f.outbound("GET http://user:pw@portal.invalid/x?password=abc", 1);
        let text = f.outbound_stats().to_string();
        assert!(!text.contains("abc") && !text.contains("pw@"), "{text}");
    }

    #[test]
    fn the_providers_counts_are_taken_as_node_takes_them() {
        let f = Figures::new(T0);
        f.absorb(
            &json!({
                "counts": {"portal itv/create_link": 3, "bad": 0},
                "portal": [{"category": "epg", "ok": false, "status": 429, "n": 2}],
                "links": [{"kind": "live", "ms": 300, "ok": true}],
                "portalAnsweredAt": T0 + 5,
                "portalFailedAt": T0 + 99_000_000_000u64,
            }),
            T0 + 10,
        );
        assert_eq!(f.totals().0, 2);
        assert_eq!(
            f.last_contact(),
            Contact {
                answered: T0 + 5,
                failed: T0 + 10
            }
        );
        assert_eq!(
            f.outbound_stats()["thisHour"],
            json!({"portal itv/create_link": 3})
        );
    }

    #[test]
    fn a_tie_rounds_up_as_javascript_does() {
        assert_eq!(seconds_or_ms(1250), "1.3 s");
        assert_eq!(seconds_or_ms(1750), "1.8 s");
        assert_eq!(seconds_or_ms(1150), "1.1 s");
        assert_eq!(seconds_or_ms(999), "999 ms");
    }
}
