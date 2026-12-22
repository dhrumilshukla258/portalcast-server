//! What the provider's client asked, for Node's Admin pages and logs: `[outbound]` (outboundTraffic.ts),
//! the portal numbers (RequestMetrics.ts), the link times (linkTimings.ts), and when the portal last
//! answered or could not be reached (portalHealth.ts relies on it instead of probing).
//!
//! Counts and times only: never an address, a command or a token.

#![allow(dead_code)] // wired by the lead

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// (category, whether it went well, the HTTP status of a failure).
type Outcome = (&'static str, bool, Option<u16>);
/// Link times kept until they are taken (linkTimings.ts keeps 500 per kind).
const LINKS_MAX: usize = 500;

#[derive(Default)]
struct Told {
    asked: BTreeMap<String, u64>,
    outcomes: BTreeMap<Outcome, u64>,
    links: Vec<(&'static str, u64, bool)>,
    answered_at: u64,
    failed_at: u64,
}

#[derive(Default)]
pub struct Counts(Mutex<Told>);

impl Counts {
    fn told(&self) -> MutexGuard<'_, Told> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One request went out: "portal itv/create_link".
    pub(crate) fn asked(&self, kind: &str) {
        let mut told = self.told();
        match told.asked.get_mut(kind) {
            Some(n) => *n += 1,
            None => {
                told.asked.insert(kind.to_string(), 1);
            }
        }
    }

    /// It was answered (any status is an answer), or the portal was not reached.
    pub(crate) fn contact(&self, answered: bool, now: u64) {
        let mut told = self.told();
        if answered {
            told.answered_at = now;
        } else {
            told.failed_at = now;
        }
    }

    pub(crate) fn outcome(&self, category: &'static str, ok: bool, status: Option<u16>) {
        *self
            .told()
            .outcomes
            .entry((category, ok, status))
            .or_default() += 1;
    }

    pub(crate) fn link(&self, kind: &'static str, ms: u64, ok: bool) {
        let mut told = self.told();
        if told.links.len() < LINKS_MAX {
            told.links.push((kind, ms, ok));
        }
    }

    /// Since the last call; None when nothing happened. `counts` and `portalAnsweredAt` are what Node's
    /// `POST /__front/outbound` takes today; `portalFailedAt`, `portal: [{category, ok, status, n}]` and
    /// `links: [{kind, ms, ok}]` are new to it.
    pub fn take(&self) -> Option<Value> {
        let told = std::mem::take(&mut *self.told());
        let is_quiet = told.asked.is_empty()
            && told.outcomes.is_empty()
            && told.links.is_empty()
            && told.answered_at + told.failed_at == 0;
        if is_quiet {
            return None;
        }
        let portal = told.outcomes.iter().map(|((category, ok, status), n)| {
            json!({ "category": category, "ok": ok, "status": status, "n": n })
        });
        let links = told
            .links
            .iter()
            .map(|(kind, ms, ok)| json!({ "kind": kind, "ms": ms, "ok": ok }));
        Some(json!({
            "counts": told.asked,
            "portal": portal.collect::<Vec<_>>(),
            "links": links.collect::<Vec<_>>(),
            "portalAnsweredAt": (told.answered_at > 0).then_some(told.answered_at),
            "portalFailedAt": (told.failed_at > 0).then_some(told.failed_at),
        }))
    }
}

/// stalker.ts classifyStalkerRequest. This portal lists films and series by type "vod" both.
pub(crate) fn category_of(kind: &str, action: &str) -> &'static str {
    match (kind, action) {
        ("itv", _) => "live",
        ("series", "get_categories") => "series",
        ("vod" | "series", _) => "movie",
        (_, action) if action.contains("epg") => "epg",
        ("stb", _) | (_, "handshake" | "get_profile" | "get_token") => "auth",
        _ => "other",
    }
}
