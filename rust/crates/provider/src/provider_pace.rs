//! How often a provider is asked: the background's queue with its pause and the wait after a 429
//! (src/services/portalPace.ts), five requests at once (stalker.ts), and the circuit breaker
//! (src/streaming/circuitBreaker.ts). Nothing here knows an address or an account but as the key of a
//! portal's queue, which is never logged.

#![allow(dead_code)] // wired by the lead

use crate::provider_wire::Trouble;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::{Semaphore, SemaphorePermit};

pub type Later<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The time, and chance: other ones in tests.
pub trait Clock: Send + Sync {
    /// Milliseconds, for how long something takes or has to wait: it never goes back nor jumps, whatever
    /// happens to the clock on the wall. Nothing to store.
    fn now(&self) -> u64;
    /// Milliseconds since 1970.
    fn wall(&self) -> u64;
    fn sleep(&self, ms: u64) -> Later<()>;
    /// `Math.random()`: from 0 up to, not including, 1.
    fn random(&self) -> f64;
}

pub struct SystemClock {
    started: tokio::time::Instant,
}

/// The first moments of the process are no "long ago" yet: its time begins at an hour.
const BEGINS_AT_MS: u64 = 3600 * 1000;

impl Default for SystemClock {
    fn default() -> Self {
        SystemClock {
            started: tokio::time::Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        let since = u64::try_from(self.started.elapsed().as_millis());
        since.unwrap_or(u64::MAX / 2) + BEGINS_AT_MS
    }

    fn wall(&self) -> u64 {
        crate::time::now_ms()
    }

    fn sleep(&self, ms: u64) -> Later<()> {
        Box::pin(tokio::time::sleep(Duration::from_millis(ms)))
    }

    fn random(&self) -> f64 {
        let mut bytes = [0; 4];
        // Without a random source every wait is the shortest.
        let _ = getrandom::fill(&mut bytes);
        f64::from(u32::from_le_bytes(bytes)) / 4_294_967_296.0
    }
}

/// The settings (src/config/settings.ts), read at every use: Admin's changes hold at once.
#[derive(Clone, Debug, PartialEq)]
pub struct Knobs {
    pub provider_timeout_ms: u64,
    pub api_retries: u32,
    pub background_gap_ms: u64,
    pub breaker_failures: u32,
    pub breaker_window_ms: u64,
    pub breaker_cooldown_ms: u64,
    pub home_network_streams: bool,
}

impl Default for Knobs {
    /// Their defaults in Node.
    fn default() -> Self {
        Knobs {
            provider_timeout_ms: 120_000,
            api_retries: 3,
            background_gap_ms: 1000,
            breaker_failures: 5,
            breaker_window_ms: 60_000,
            breaker_cooldown_ms: 30_000,
            home_network_streams: true,
        }
    }
}

pub type KnobsNow = Arc<dyn Fn() -> Knobs + Send + Sync>;

pub(crate) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Who waits for the answer: a person never queues; the background (guide download, catalog warm,
/// catch-up, enrichment) goes one request at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Person,
    Background,
}

const MAX_GAP_MS: u64 = 60_000;
const FIRST_PAUSE_MS: u64 = 60_000;
const MAX_PAUSE_MS: u64 = 30 * 60_000;
/// The longest wait a portal may ask for. Node takes no more than half an hour.
const MAX_ASKED_MS: u64 = 24 * 3600 * 1000;
const NARROW_EVERY: u32 = 50;
/// A background request refused with 429 is sent this many times in all.
const BACKGROUND_TRIES: u32 = 6;
/// What a person waits for is sent once more, when that is this soon.
const PERSON_TRIES: u32 = 2;
const PERSON_WAIT_MS: u64 = 30_000;
/// Without a time from the portal, that is after 10 to 30 seconds.
const PERSON_AGAIN_MS: u64 = 10_000;
const PERSON_SPREAD: f64 = 20_001.0;
/// The wait is looked at again this often: a lowered setting or a new pause holds on the way.
const LOOK_AGAIN_MS: u64 = 60_000;

/// A portal's pause as it is kept over a restart; times are the wall clock's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pause {
    pub until: u64,
    /// Until when the portal itself asked to be left alone.
    pub asked_until: u64,
    pub strikes: u32,
    pub widened: u64,
}

/// Where pauses are kept (provider_profile.rs). `portal` is its base address: to be kept as a hash.
pub trait Pauses: Send + Sync {
    fn pause(&self, portal: &str) -> Option<Pause>;
    /// Does not wait for the disk.
    fn keep_pause(&self, portal: &str, pause: &Pause);
}

#[derive(Default)]
struct Facts {
    widened: u64,
    paused_until: u64,
    /// Until when the portal itself asked to be left alone (Retry-After): people wait for that too.
    asked_until: u64,
    strikes: u32,
    ok_streak: u32,
    /// None: nothing was asked yet.
    last_done_at: Option<u64>,
}

#[derive(Default)]
struct Pace {
    facts: Mutex<Facts>,
    /// Held by the background request under way; who waits for it stands in line.
    queue: tokio::sync::Mutex<()>,
}

/// One line per portal, by its address.
pub struct Paces {
    clock: Arc<dyn Clock>,
    knobs: KnobsNow,
    pauses: Arc<dyn Pauses>,
    all: Mutex<HashMap<String, Arc<Pace>>>,
}

impl Paces {
    pub fn new(clock: Arc<dyn Clock>, knobs: KnobsNow, pauses: Arc<dyn Pauses>) -> Self {
        Paces {
            clock,
            knobs,
            pauses,
            all: Mutex::default(),
        }
    }

    fn of(&self, portal: &str) -> Arc<Pace> {
        let mut all = locked(&self.all);
        if let Some(pace) = all.get(portal) {
            return pace.clone();
        }
        // A pause from before a restart goes on; what is longer than any is a clock that was set.
        let left = |until: u64| match until.saturating_sub(self.clock.wall()) {
            left if left > MAX_ASKED_MS => 0,
            left => left,
        };
        let kept = self.pauses.pause(portal).unwrap_or_default();
        let (now, until) = (self.clock.now(), left(kept.until));
        let facts = match until {
            0 => Facts::default(),
            _ => Facts {
                widened: kept.widened.min(MAX_GAP_MS),
                paused_until: now + until,
                asked_until: now + left(kept.asked_until),
                strikes: kept.strikes,
                ..Facts::default()
            },
        };
        let pace = Arc::new(Pace {
            facts: Mutex::new(facts),
            ..Pace::default()
        });
        all.insert(portal.to_string(), pace.clone());
        pace
    }

    fn gap(&self, facts: &Facts) -> u64 {
        (self.knobs)().background_gap_ms.max(facts.widened)
    }

    /// Waits as long as the portal asked for; Err when that is longer than a person waits. For signing
    /// in too, which stands in no line.
    pub(crate) async fn leave_alone(&self, portal: &str) -> Result<(), Trouble> {
        let left = self.asked_for(portal);
        if left > PERSON_WAIT_MS {
            return Err(Trouble::Quiet);
        }
        if left > 0 {
            self.clock.sleep(left).await;
        }
        Ok(())
    }

    /// How long the portal still wants to be left alone.
    pub(crate) fn asked_for(&self, portal: &str) -> u64 {
        let pace = self.of(portal);
        let until = locked(&pace.facts).asked_until;
        until.saturating_sub(self.clock.now())
    }

    /// An admin's action: a pause the portal wants goes on, as in Node, but for no longer than Node's
    /// longest. That is the way out when it asked for a day.
    pub(crate) fn lift(&self, portal: &str) {
        let pace = self.of(portal);
        let latest = self.clock.now() + MAX_PAUSE_MS;
        let mut facts = locked(&pace.facts);
        if facts.paused_until <= latest && facts.asked_until <= latest {
            return;
        }
        facts.paused_until = facts.paused_until.min(latest);
        facts.asked_until = facts.asked_until.min(latest);
        self.keep(portal, &facts);
    }

    /// Writes a pause down, for after a restart.
    fn keep(&self, portal: &str, facts: &Facts) {
        let (now, wall) = (self.clock.now(), self.clock.wall());
        let pause = Pause {
            until: wall + facts.paused_until.saturating_sub(now),
            asked_until: wall + facts.asked_until.saturating_sub(now),
            strikes: facts.strikes,
            widened: facts.widened,
        };
        self.pauses.keep_pause(portal, &pause);
    }

    /// portalPace.ts pacedRequest. `send` gets true for the background's: the pause here is its retry.
    /// `retry`: what a person waits for is sent once more after a 429.
    pub(crate) async fn run<T, F, W>(
        &self,
        portal: &str,
        (way, retry): (Way, bool),
        send: F,
    ) -> Result<T, Trouble>
    where
        F: Fn(bool) -> W,
        W: Future<Output = Result<T, Trouble>>,
    {
        let pace = self.of(portal);
        let mut tries = 1;
        if way == Way::Person {
            loop {
                self.leave_alone(portal).await?;
                let got = send(false).await;
                let is_limit = match &got {
                    Ok(_) => false,
                    Err(trouble) => self.note_limit(portal, trouble),
                };
                if !is_limit || !retry || tries >= PERSON_TRIES {
                    return got;
                }
                match self.asked_for(portal) {
                    0 => {
                        let more = (self.clock.random() * PERSON_SPREAD) as u64;
                        self.clock.sleep(PERSON_AGAIN_MS + more).await;
                    }
                    left if left > PERSON_WAIT_MS => return got,
                    _ => {}
                }
                tries += 1;
            }
        }
        loop {
            let turn = pace.queue.lock().await;
            self.wait_for_turn(&pace).await;
            let got = send(true).await;
            let again = match &got {
                Ok(_) => {
                    self.note_answer(&pace);
                    false
                }
                Err(trouble) => self.note_limit(portal, trouble) && tries < BACKGROUND_TRIES,
            };
            locked(&pace.facts).last_done_at = Some(self.clock.now());
            drop(turn);
            if !again {
                return got;
            }
            tries += 1;
        }
    }

    async fn wait_for_turn(&self, pace: &Pace) {
        loop {
            let wait = {
                let facts = locked(&pace.facts);
                let next = facts.last_done_at.map_or(0, |at| at + self.gap(&facts));
                let next = facts.paused_until.max(next);
                next.saturating_sub(self.clock.now())
            };
            if wait == 0 {
                return;
            }
            self.clock.sleep(wait.min(LOOK_AGAIN_MS)).await;
        }
    }

    /// Whether it is the portal's 429, which starts that portal's pause.
    pub(crate) fn note_limit(&self, portal: &str, trouble: &Trouble) -> bool {
        let Trouble::RateLimited { retry_after } = trouble else {
            return false;
        };
        let pace = self.of(portal);
        let (now, wall) = (self.clock.now(), self.clock.wall());
        let mut facts = locked(&pace.facts);
        facts.ok_streak = 0;
        let asked = retry_after.as_deref().and_then(|v| retry_after_ms(v, wall));
        let asked = asked.map(|ms| ms.min(MAX_ASKED_MS));
        if let Some(asked) = asked {
            facts.asked_until = facts.asked_until.max(now + asked);
        }
        if now < facts.paused_until {
            // The same burst; unless this one asks for longer.
            if facts.asked_until > facts.paused_until {
                facts.paused_until = facts.asked_until;
                self.keep(portal, &facts);
            }
            return true;
        }
        let pause =
            asked.unwrap_or_else(|| (FIRST_PAUSE_MS << facts.strikes.min(10)).min(MAX_PAUSE_MS));
        facts.strikes += 1;
        facts.widened = (self.gap(&facts) * 2).clamp(1000, MAX_GAP_MS);
        facts.paused_until = now + pause;
        let gap_ms = self.gap(&facts);
        self.keep(portal, &facts);
        drop(facts);
        crate::front::log(serde_json::json!({
            "event": "portal_too_many_requests", "background_pauses_ms": pause, "then_one_every_ms": gap_ms,
        }));
        true
    }

    fn note_answer(&self, pace: &Pace) {
        let mut facts = locked(&pace.facts);
        facts.ok_streak += 1;
        if facts.ok_streak < NARROW_EVERY || facts.widened == 0 {
            return;
        }
        facts.ok_streak = 0;
        facts.widened = facts.widened * 3 / 4;
        if facts.widened <= (self.knobs)().background_gap_ms {
            facts.widened = 0;
            facts.strikes = 0;
        }
    }

    /// portalPaceState: (pause between requests, still paused for, strikes) per portal, in no order.
    pub fn state(&self) -> Vec<(u64, u64, u32)> {
        let now = self.clock.now();
        let all = locked(&self.all);
        all.values()
            .map(|pace| {
                let facts = locked(&pace.facts);
                let paused = facts.paused_until.saturating_sub(now);
                (self.gap(&facts), paused, facts.strikes)
            })
            .collect()
    }
}

/// `Retry-After`: seconds, or a date.
fn retry_after_ms(value: &str, now: u64) -> Option<u64> {
    let value = crate::settings::js_trim(value);
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = crate::catalog_build_json::number_of(value)
        && seconds.is_finite()
    {
        return Some((seconds * 1000.0).max(0.0) as u64);
    }
    let at = httpdate::parse_http_date(value).ok()?;
    let at = at.duration_since(UNIX_EPOCH).ok()?.as_millis();
    Some(u64::try_from(at).ok()?.saturating_sub(now))
}

/// Requests at once (p-limit): the next in line goes when one ends.
pub(crate) struct Turns {
    places: Semaphore,
    /// Under way or in line.
    busy: AtomicUsize,
}

pub(crate) struct Turn<'a> {
    turns: &'a Turns,
    _place: Option<SemaphorePermit<'a>>,
}

impl Turns {
    pub(crate) fn new(at_once: usize) -> Self {
        Turns {
            places: Semaphore::new(at_once),
            busy: AtomicUsize::new(0),
        }
    }

    pub(crate) async fn take(&self) -> Turn<'_> {
        self.busy.fetch_add(1, Ordering::AcqRel);
        let mut turn = Turn {
            turns: self,
            _place: None,
        };
        // It is never closed.
        turn._place = self.places.acquire().await.ok();
        turn
    }

    pub(crate) fn busy(&self) -> usize {
        self.busy.load(Ordering::Acquire)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.turns.busy.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Fails at once while the provider is down. Times are the clock's.
#[derive(Default)]
pub(crate) struct Breaker {
    failures: u32,
    last_failure_at: u64,
    opened: bool,
}

impl Breaker {
    pub(crate) fn is_open(&mut self, now: u64, knobs: &Knobs) -> bool {
        if self.opened && now.saturating_sub(self.last_failure_at) > knobs.breaker_cooldown_ms {
            // One may try.
            self.opened = false;
            self.failures = 0;
        }
        self.opened
    }

    /// Another provider, or another account at it: what failed before says nothing.
    pub(crate) fn reset(&mut self) {
        *self = Breaker::default();
    }

    pub(crate) fn success(&mut self) {
        self.failures = 0;
        self.opened = false;
    }

    pub(crate) fn failure(&mut self, now: u64, knobs: &Knobs) {
        if now.saturating_sub(self.last_failure_at) > knobs.breaker_window_ms {
            self.failures = 0;
        }
        self.failures += 1;
        self.last_failure_at = now;
        if !self.opened && self.failures >= knobs.breaker_failures {
            self.opened = true;
            crate::front::log(serde_json::json!({
                "event": "provider_breaker_open", "failures": self.failures, "for_ms": knobs.breaker_cooldown_ms,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_as_node_reads_it() {
        let now = 1_800_000_000_000;
        for (value, want) in [
            ("7", Some(7000)),
            (" 0.25 ", Some(250)),
            ("-3", Some(0)),
            ("0", Some(0)),
            ("", None),
            ("soon", None),
            ("Fri, 15 Jan 2027 08:01:35 GMT", Some(95_000)),
            ("Fri, 15 Jan 2016 08:01:35 GMT", Some(0)),
        ] {
            assert_eq!(retry_after_ms(value, now), want, "{value}");
        }
    }
}
