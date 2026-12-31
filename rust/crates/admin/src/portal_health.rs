//! Is the IPTV portal reachable? (src/services/portalHealth.ts.) Real traffic answers that first: any
//! answer in the last 5 minutes means online, with no request. Only after 5 quiet minutes is the portal
//! asked once; a failure seen in real traffic is confirmed by a probe at once, and while offline it is
//! probed every minute. Any HTTP answer, even an error page, is online; a timeout or network error is
//! not. Two failed probes in a row make it offline: one slow answer is not an outage.
//!
//! The probe itself is the provider's `alive` (`Knock`); this module only decides when to ask and
//! what the answer means. `look` is called every minute (`keep`).

use crate::log::{self, Level};
use crate::portal_figures::{Contact, Figures};
use crate::time::{is_within, iso, now_ms};
use serde_json::json;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const EVERY: Duration = Duration::from_secs(60);
/// Without real traffic for this long, one probe confirms the portal is still there.
const QUIET_PROBE_MS: u64 = 5 * 60_000;
/// Two failures in a row before calling it offline.
const FAILS_TO_OFFLINE: u32 = 2;

/// The question to the portal: did it answer at all?
pub trait Knock: Send + Sync {
    fn probe(&self) -> impl Future<Output = bool> + Send;
}

/// What a look changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    Online,
    Offline,
}

struct State {
    online: bool,
    since: u64,
    checked: u64,
    fails: u32,
    last_probe: u64,
    /// The provider's client is missing: offline until it is there.
    is_missing: bool,
    /// Another one each time that changes: what a probe begun before says is of the provider before.
    turn: u64,
    /// A portal is set up; without one there is nothing to report.
    is_configured: bool,
}

pub struct Health(Mutex<State>);

/// What the Admin overview and the apps' header show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub online: bool,
    pub since: u64,
    pub checked: Option<u64>,
}

impl Shown {
    /// `GET /api/v2/health/iptv`: `{iptv, since, checkedAt}`.
    pub fn json(&self) -> serde_json::Value {
        json!({
            "iptv": if self.online { "online" } else { "offline" },
            "since": iso(self.since),
            "checkedAt": self.checked.map(iso),
        })
    }
}

impl Health {
    pub fn new(now: u64) -> Health {
        Health(Mutex::new(State {
            online: true,
            since: now,
            checked: 0,
            fails: 0,
            last_probe: 0,
            is_missing: false,
            turn: 0,
            is_configured: true,
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// portalHealth.ts `iptvHealth`.
    pub fn shown(&self) -> Shown {
        let s = self.state();
        Shown {
            online: s.online,
            since: s.since,
            checked: (s.checked > 0).then_some(s.checked),
        }
    }

    /// Whether a portal address is set (portalBase() is not null).
    pub fn set_configured(&self, is_configured: bool) {
        self.state().is_configured = is_configured;
    }

    /// portalHealth.ts `providerIsMissing`. True when the portal should be looked at now.
    pub fn set_missing(&self, is_missing: bool, now: u64) -> bool {
        let mut s = self.state();
        if s.is_missing == is_missing {
            return false;
        }
        s.is_missing = is_missing;
        s.turn += 1;
        s.online = !is_missing;
        s.since = now;
        s.fails = 0;
        // A probe of the provider before says nothing of this one.
        s.last_probe = 0;
        !is_missing
    }
}

/// portalHealth.ts `check`. `now` is the time of the look; None when nothing changed.
pub async fn look(h: &Health, last: Contact, now: u64, knock: &impl Knock) -> Option<Changed> {
    let turn = {
        let mut s = h.state();
        if s.is_missing || !s.is_configured {
            return None;
        }
        // Real traffic answered recently, with no failure since: online, no request needed.
        if s.online
            && last.answered > 0
            && is_within(now, last.answered, QUIET_PROBE_MS)
            && last.answered >= last.failed
        {
            s.checked = last.answered;
            s.fails = 0;
            return None;
        }
        // Probed recently and nothing has failed since: wait for the quiet period to pass.
        if s.online && is_within(now, s.last_probe, QUIET_PROBE_MS) && last.failed <= s.last_probe {
            return None;
        }
        s.last_probe = now;
        s.checked = now;
        s.turn
    };
    let ok = knock.probe().await;
    let mut s = h.state();
    if s.turn != turn || !s.is_configured {
        return None;
    }
    if ok {
        s.fails = 0;
        if !s.online {
            s.online = true;
            s.since = now;
            drop(s);
            log::say(
                Level::Info,
                json!({ "event": "health", "text": "[health] IPTV portal reachable again" }),
            );
            return Some(Changed::Online);
        }
    } else {
        s.fails = s.fails.saturating_add(1);
        if s.fails >= FAILS_TO_OFFLINE && s.online {
            s.online = false;
            s.since = now;
            drop(s);
            log::say(
                Level::Warn,
                json!({
                    "event": "health",
                    "text": "[health] IPTV portal unreachable: apps show IPTV as offline; the local library keeps playing",
                }),
            );
            return Some(Changed::Offline);
        }
    }
    None
}

/// Looks once a minute, the first at once. Run once, for the life of the program.
pub async fn keep<K: Knock + 'static>(h: Arc<Health>, figures: Arc<Figures>, knock: Arc<K>) {
    loop {
        let last = figures.last_contact();
        look(&h, last, now_ms(), knock.as_ref()).await;
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    const T0: u64 = 1_800_000_000_000;

    struct Portal {
        up: AtomicBool,
        probes: AtomicU32,
    }

    impl Knock for Portal {
        async fn probe(&self) -> bool {
            self.probes.fetch_add(1, Ordering::Relaxed);
            self.up.load(Ordering::Relaxed)
        }
    }

    /// One event of the script: the portal goes up or down, real traffic is answered or fails.
    fn happen(e: &Value, portal: &Portal, contact: &mut Contact) {
        if let Some(up) = e["up"].as_bool() {
            portal.up.store(up, Ordering::Relaxed);
        }
        if let Some(v) = e["answered"].as_u64() {
            contact.answered = contact.answered.max(T0 + v);
        }
        if let Some(v) = e["failed"].as_u64() {
            contact.failed = contact.failed.max(T0 + v);
        }
    }

    /// portalHealth.ts's own states, minute by minute, with real traffic and probes scripted.
    #[tokio::test]
    async fn looks_equal_node() {
        let cases: Value =
            serde_json::from_str(include_str!("../../../tests/cases/admin-figures.json")).unwrap();
        let script = &cases["health"];
        let h = Health::new(T0);
        let portal = Portal {
            up: AtomicBool::new(true),
            probes: AtomicU32::new(0),
        };
        let mut contact = Contact::default();
        let mut events = script["events"].as_array().unwrap().iter().peekable();
        let mut looked = 0;
        for tick in script["ticks"].as_array().unwrap() {
            let at = tick["at"].as_u64().unwrap();
            while let Some(e) = events.next_if(|e| e["at"].as_u64().unwrap() < at) {
                happen(e, &portal, &mut contact);
            }
            look(&h, contact, T0 + at, &portal).await;
            let shown = h.shown();
            assert_eq!(
                shown.online,
                tick["online"].as_bool().unwrap(),
                "online at {at}"
            );
            assert_eq!(
                shown.since,
                T0 + tick["since"].as_u64().unwrap(),
                "since at {at}"
            );
            assert_eq!(
                shown.checked.map(|c| c - T0),
                tick["checked"].as_u64(),
                "checked at {at}"
            );
            assert_eq!(
                u64::from(portal.probes.load(Ordering::Relaxed)),
                tick["probes"].as_u64().unwrap(),
                "probes at {at}"
            );
            // Node's timer of a minute fires before an event of the same instant (the script runs the clock up to
            // the event, then lets it happen), so such an event is first seen by the next look.
            while let Some(e) = events.next_if(|e| e["at"].as_u64().unwrap() == at) {
                happen(e, &portal, &mut contact);
            }
            looked += 1;
        }
        assert!(looked >= 40, "{looked} looks replayed");
    }

    #[tokio::test]
    async fn a_missing_client_means_offline_until_it_is_there() {
        let h = Health::new(T0);
        let portal = Portal {
            up: AtomicBool::new(true),
            probes: AtomicU32::new(0),
        };
        assert!(!h.set_missing(true, T0 + 5));
        assert!(!h.shown().online);
        assert_eq!(look(&h, Contact::default(), T0 + 10, &portal).await, None);
        assert_eq!(portal.probes.load(Ordering::Relaxed), 0);
        assert!(h.set_missing(false, T0 + 20));
        assert!(h.shown().online);
    }

    #[tokio::test]
    async fn a_provider_that_is_back_is_probed_at_once() {
        let h = Health::new(T0);
        let portal = Portal {
            up: AtomicBool::new(true),
            probes: AtomicU32::new(0),
        };
        look(&h, Contact::default(), T0 + 1000, &portal).await;
        h.set_missing(true, T0 + 2000);
        assert!(h.set_missing(false, T0 + 3000));
        look(&h, Contact::default(), T0 + 3000, &portal).await;
        assert_eq!(portal.probes.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_clock_set_back_does_not_put_off_the_probe() {
        let h = Health::new(T0);
        let portal = Portal {
            up: AtomicBool::new(false),
            probes: AtomicU32::new(0),
        };
        // Answered and probed while the clock was an hour ahead.
        look(&h, Contact::default(), T0 + 3_600_000, &portal).await;
        let contact = Contact {
            answered: T0 + 3_600_000,
            failed: T0,
        };
        look(&h, contact, T0 + 60_000, &portal).await;
        assert_eq!(portal.probes.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_probe_that_ends_after_the_client_went_changes_nothing() {
        struct Goes<'a>(&'a Health, bool);
        impl Knock for Goes<'_> {
            async fn probe(&self) -> bool {
                self.0.set_missing(true, T0 + 1);
                if self.1 {
                    self.0.set_missing(false, T0 + 2);
                }
                true
            }
        }
        let h = Health::new(T0);
        assert_eq!(
            look(&h, Contact::default(), T0 + 400_000, &Goes(&h, false)).await,
            None
        );
        assert!(!h.shown().online, "missing, whatever the old one answered");
        let h = Health::new(T0);
        look(&h, Contact::default(), T0 + 400_000, &Goes(&h, true)).await;
        assert_eq!(h.shown().since, T0 + 2);
    }

    #[tokio::test]
    async fn no_portal_set_up_reports_nothing() {
        let h = Health::new(T0);
        h.set_configured(false);
        let portal = Portal {
            up: AtomicBool::new(false),
            probes: AtomicU32::new(0),
        };
        assert_eq!(look(&h, Contact::default(), T0 + 10, &portal).await, None);
        assert_eq!(portal.probes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn what_is_shown_has_no_address() {
        let h = Health::new(T0);
        let json = h.shown().json().to_string();
        assert!(json.contains("\"iptv\":\"online\""));
        assert!(json.contains("\"checkedAt\":null"));
    }
}
