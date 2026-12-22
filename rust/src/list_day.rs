//! The order of the provider's lists in a day (src/server.ts: the start-up run and the 24-hour timer):
//! films and series are warmed, categories that hold nothing are taken off, series' seasons and episodes are
//! read, then Node enriches what is new; a few categories are compared with the provider once a day, and Node
//! hides what is gone.
//!
//! `next` is pure: it says what runs next from the day's record and the time. The runner (the lead's) runs it
//! with `run`, tells the record (`Day::done`), and waits where `next` says to. All of it asks in the
//! background's line (`ProviderLists::in_background`): whoever watches or browses goes first.
//!
//! Differences from Node, on purpose:
//! - One step after the other, one cycle at a time. Node starts the cycle by a timer every 24 hours from the
//!   start, whether the one before has ended or not, and films and series together. A cycle that is still
//!   under way at the next tick makes that tick pass: the next cycle begins at the next tick after its end.
//! - A cycle in which neither films nor series could be warmed (no provider is there to ask, or the warm-up
//!   was under way already) goes no further, and begins again in 10 minutes; Node runs the clean-up and the
//!   rest on whatever is there and waits a day.
//! - The sweep runs in each cycle but the first after the start, as Node's timer does (its start-up run does
//!   not sweep).
//! - Node is told which lists changed (`Node::changed`) after every stage (list_side.rs also does it after every
//!   category). What it could not be told stays noted, and it is not asked to enrich before it knows.

#![allow(dead_code)] // wired by the lead

use crate::list_catchup::{Gone, Swept, clean_genres, sweep};
use crate::list_source::{ListSource, NO_SLOT, Pace};
use crate::list_warm::{Ctx, Ran, log_missed, on_db, warm_films, warm_info, warm_series};
use serde_json::json;
use std::future::Future;

/// server.ts: the timer's period.
pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// When no cycle could begin: how long until the next try.
pub const RETRY_MS: u64 = 10 * 60 * 1000;
/// Before the enrichment: how long until Node is told again, and how often. Then the day goes on without it.
const TELL_AGAIN_MS: u64 = 10_000;
const TELLS: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Films,
    Series,
    Clean,
    Info,
    /// Tells Node what changed, then asks it to enrich.
    Enrich,
    Sweep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Run(Stage),
    /// Nothing to do for so many milliseconds.
    Wait(u64),
}

/// The day's record. Kept in memory: after a restart the first cycle is the start-up one again.
#[derive(Clone, Debug)]
pub struct Day {
    /// The timer's period.
    length: u64,
    /// The timer's origin.
    boot: u64,
    /// When the next cycle may begin.
    due: u64,
    /// The stage under way or next; None between two cycles.
    at: Option<Stage>,
    /// How many cycles ended.
    cycles: u64,
    /// Whether films or series were warmed in this cycle.
    warmed: bool,
}

impl Day {
    /// The start-up cycle is due at once.
    pub fn new(now: u64) -> Day {
        Day::of(DAY_MS, now)
    }

    /// A day of another length.
    pub fn of(length: u64, now: u64) -> Day {
        Day {
            length,
            boot: now,
            due: now,
            at: None,
            cycles: 0,
            warmed: false,
        }
    }

    /// `stage` ended. `ran`: it did its work (a warm-up that found no provider, or was under way already, did not).
    pub fn done(&mut self, stage: Stage, ran: bool, now: u64) {
        if stage != self.at.unwrap_or(Stage::Films) {
            return;
        }
        match stage {
            Stage::Films | Stage::Series => {
                self.warmed |= ran;
                self.at = Some(if stage == Stage::Films {
                    Stage::Series
                } else {
                    Stage::Clean
                });
            }
            Stage::Clean if !self.warmed => {
                // Nothing was asked: nothing to clean, read or enrich. Again soon.
                self.at = None;
                self.due = now + RETRY_MS;
            }
            Stage::Clean => self.at = Some(Stage::Info),
            Stage::Info => self.at = Some(Stage::Enrich),
            Stage::Enrich if self.cycles > 0 => self.at = Some(Stage::Sweep),
            Stage::Enrich | Stage::Sweep => self.end(now),
        }
    }

    /// The next tick of the timer after `now`.
    fn end(&mut self, now: u64) {
        self.cycles += 1;
        self.at = None;
        self.warmed = false;
        let ticks = now.saturating_sub(self.boot) / self.length + 1;
        self.due = self.boot + ticks * self.length;
    }
}

/// What runs next.
pub fn next(day: &Day, now: u64) -> Step {
    match day.at {
        Some(stage) => Step::Run(stage),
        None if now >= day.due => Step::Run(Stage::Films),
        None => Step::Wait(day.due - now),
    }
}

/// What Node is asked: its copies of the lists are old after a write here, and it enriches and hides.
pub trait Node: Send + Sync {
    /// Drops what Node holds of these lists (`keys`) and of the categories (`genres`). Before `enrich`.
    fn changed(
        &self,
        keys: Vec<String>,
        genres: bool,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Starts the enrichment of what is new, and does not wait for it.
    fn enrich(&self) -> impl Future<Output = Result<(), String>> + Send;
    /// What the sweep compared (metaEnrichment.ts sweepHiddenProgress ends the progress of titles that are gone).
    fn swept(&self, swept: &Swept) -> impl Future<Output = Result<(), String>> + Send;
}

/// What the stages leave for Node, until it is told.
#[derive(Debug, Default)]
pub struct Carry {
    pub keys: Vec<String>,
    pub genres: bool,
}

impl Carry {
    fn note(&mut self, done: &Ran) {
        self.keys.extend(done.changed.iter().cloned());
        self.genres |= done.genres;
        self.keys.sort();
        self.keys.dedup();
    }

    /// Whether Node knows all of it. What it was not told stays.
    async fn tell<N: Node>(&mut self, node: &N) -> bool {
        if self.keys.is_empty() && !self.genres {
            return true;
        }
        if let Err(why) = node.changed(self.keys.clone(), self.genres).await {
            crate::front::log(json!({ "event": "lists_node_not_told", "why": why }));
            return false;
        }
        *self = Carry::default();
        true
    }
}

/// Runs a stage. Gives whether it did its work, for `Day::done`.
pub async fn run<S: ListSource, P: Pace, G: Gone, N: Node>(
    stage: Stage,
    x: &Ctx<'_, S, P>,
    gone: &G,
    node: &N,
    carry: &mut Carry,
) -> bool {
    let did = work(stage, x, gone, node, carry).await;
    carry.tell(node).await;
    did
}

async fn work<S: ListSource, P: Pace, G: Gone, N: Node>(
    stage: Stage,
    x: &Ctx<'_, S, P>,
    gone: &G,
    node: &N,
    carry: &mut Carry,
) -> bool {
    match stage {
        Stage::Films => ran(warm_films(x).await, carry),
        Stage::Series => ran(warm_series(x).await, carry),
        Stage::Clean => {
            let slot = x.source.slot();
            if slot == NO_SLOT {
                return false;
            }
            match on_db(x.db, move |c| Ok(clean_genres(c, slot)?)).await {
                Ok(count) => carry.genres |= count > 0,
                Err(missed) => log_missed("clean", None, &missed),
            }
            true
        }
        Stage::Info => {
            warm_info(x).await;
            true
        }
        Stage::Enrich => {
            // With old lists it would make rows of titles that are gone.
            let mut tells = 1;
            while !carry.tell(node).await {
                if tells == TELLS {
                    return true;
                }
                tells += 1;
                x.pace.wait(TELL_AGAIN_MS).await;
            }
            if let Err(why) = node.enrich().await {
                crate::front::log(json!({ "event": "lists_enrich_not_asked", "why": why }));
            }
            true
        }
        Stage::Sweep => {
            let Some(swept) = sweep(x, gone).await else {
                return false;
            };
            carry.note(&Ran {
                ran: true,
                changed: swept.changed.clone(),
                genres: false,
            });
            // It looks at the lists: not before it has the new ones.
            if carry.tell(node).await
                && let Err(why) = node.swept(&swept).await
            {
                crate::front::log(json!({ "event": "lists_sweep_not_told", "why": why }));
            }
            true
        }
    }
}

fn ran(done: Ran, carry: &mut Carry) -> bool {
    carry.note(&done);
    done.ran
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u64 = 1_800_000_000_000;
    const HOUR: u64 = 3_600_000;

    /// Plays the runner: every step takes `took` ms, `ran` says what a warm-up does.
    fn play(day: &mut Day, now: &mut u64, took: u64, ran: bool, until: u64) -> Vec<(u64, Stage)> {
        let mut seen = Vec::new();
        while *now < until {
            match next(day, *now) {
                Step::Wait(ms) => *now += ms,
                Step::Run(stage) => {
                    seen.push((*now - START, stage));
                    *now += took;
                    day.done(stage, ran, *now);
                }
            }
        }
        seen
    }

    use Stage::{Clean, Enrich, Films, Info, Series, Sweep};

    /// Node, which does not answer the first `deaf` times it is told.
    struct Deaf {
        deaf: std::sync::atomic::AtomicUsize,
        heard: std::sync::Mutex<Vec<String>>,
    }

    impl Node for Deaf {
        async fn changed(&self, keys: Vec<String>, genres: bool) -> Result<(), String> {
            use std::sync::atomic::Ordering;
            let left = self.deaf.load(Ordering::SeqCst);
            if left > 0 {
                self.deaf.store(left - 1, Ordering::SeqCst);
                return Err("no answer in time".into());
            }
            let said = format!("{} {genres}", keys.join(","));
            self.heard.lock().unwrap().push(said);
            Ok(())
        }

        async fn enrich(&self) -> Result<(), String> {
            self.heard.lock().unwrap().push("enrich".into());
            Ok(())
        }

        async fn swept(&self, _swept: &Swept) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn what_node_was_not_told_is_said_again_before_it_enriches() {
        use crate::list_warm::tests::World;
        let world = World::new();
        for (deaf, heard) in [(2, vec!["a,b true", "enrich"]), (TELLS + 2, vec![])] {
            let node = Deaf {
                deaf: deaf.into(),
                heard: std::sync::Mutex::default(),
            };
            let mut carry = Carry {
                keys: vec!["a".into(), "b".into()],
                genres: true,
            };
            let gone = crate::list_catchup::NobodyIsTold;
            assert!(!carry.tell(&node).await && carry.keys.len() == 2);
            run(Enrich, &world.ctx(), &gone, &node, &mut carry).await;
            assert_eq!(*node.heard.lock().unwrap(), heard, "{deaf}");
            assert!(carry.keys.is_empty() || deaf > TELLS);
        }
    }

    #[test]
    fn a_day_runs_in_order_and_the_sweep_waits_for_the_timer() {
        let (mut day, mut now) = (Day::new(START), START);
        let seen = play(&mut day, &mut now, 10, true, START + 2 * DAY_MS + HOUR);
        let stages: Vec<Stage> = seen.iter().map(|s| s.1).collect();
        let cycle = [Films, Series, Clean, Info, Enrich];
        let timed = [Films, Series, Clean, Info, Enrich, Sweep];
        let want: Vec<Stage> = [&cycle[..], &timed, &timed].concat();
        assert_eq!(stages, want);
        // The cycles begin at the start and at every tick after it.
        let starts: Vec<u64> = seen.iter().filter(|s| s.1 == Films).map(|s| s.0).collect();
        assert_eq!(starts, vec![0, DAY_MS, 2 * DAY_MS]);
    }

    #[test]
    fn a_cycle_that_runs_past_a_tick_makes_it_pass() {
        let (mut day, mut now) = (Day::new(START), START);
        // Each step takes 10 hours: the first cycle (5 steps) lasts 50 hours.
        let seen = play(&mut day, &mut now, 10 * HOUR, true, START + 5 * DAY_MS);
        let starts: Vec<u64> = seen.iter().filter(|s| s.1 == Films).map(|s| s.0).collect();
        // Ended at 50 h: the next tick is 72 h. Then 6 steps (60 h) end at 132 h: the tick after is 144 h.
        assert_eq!(
            starts,
            vec![0, 3 * DAY_MS, 6 * DAY_MS]
                .into_iter()
                .filter(|s| *s < 5 * DAY_MS)
                .collect::<Vec<_>>()
        );
        // Never two at once: each stage follows the one before.
        for pair in seen.windows(2) {
            assert!(pair[1].0 >= pair[0].0 + 10 * HOUR);
        }
    }

    #[test]
    fn a_cycle_that_asked_nothing_goes_no_further_and_tries_again_soon() {
        let (mut day, mut now) = (Day::new(START), START);
        let seen = play(&mut day, &mut now, 0, false, START + 25 * 60 * 1000);
        let stages: Vec<(u64, Stage)> = seen;
        // Films, series, the clean-up (which ends it), then again after ten minutes, and twenty.
        let want = [Films, Series, Clean];
        assert_eq!(
            stages.iter().map(|s| s.1).collect::<Vec<_>>(),
            [want, want, want].concat()
        );
        assert_eq!(
            stages.iter().map(|s| s.0).collect::<Vec<_>>(),
            vec![
                0,
                0,
                0,
                RETRY_MS,
                RETRY_MS,
                RETRY_MS,
                2 * RETRY_MS,
                2 * RETRY_MS,
                2 * RETRY_MS
            ]
        );
        // It is still the start-up cycle: no sweep, and the day's timer begins when one ran.
        assert_eq!(day.cycles, 0);
    }

    #[test]
    fn a_warm_up_that_ran_in_one_of_the_two_is_enough() {
        let (mut day, now) = (Day::new(START), START);
        day.done(Films, false, now);
        day.done(Series, true, now);
        day.done(Clean, true, now);
        assert_eq!(next(&day, now), Step::Run(Info));
    }

    #[test]
    fn a_step_that_is_not_the_next_changes_nothing() {
        let (mut day, now) = (Day::new(START), START);
        day.done(Info, true, now);
        assert_eq!(next(&day, now), Step::Run(Films));
        day.done(Films, true, now);
        day.done(Films, true, now);
        assert_eq!(next(&day, now), Step::Run(Series));
    }

    #[test]
    fn nothing_waits_for_a_day_that_has_not_come() {
        let (mut day, mut now) = (Day::new(START), START);
        play(&mut day, &mut now, 10, true, START + HOUR);
        assert_eq!(next(&day, START + HOUR), Step::Wait(DAY_MS - HOUR));
    }
}
