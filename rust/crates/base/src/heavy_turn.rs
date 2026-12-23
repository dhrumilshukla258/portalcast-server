//! Background work that needs much memory takes turns, as in Node (src/infra/heavyTurn.ts): writing a
//! category's list anew, enriching a category's titles, re-grouping all titles, the provider's dates, the catalog build.
//!
//! - Never waited for by something a viewer waits for, nor while holding what a viewer may wait for.
//! - First come, first served. A turn ends when `Held` is dropped, or after `LIMIT`: the work then goes on
//!   and the next one starts beside it, so nothing hangs the line and nothing is dropped.
//! - What cannot wait starts at once (`beside`); who comes later waits for it all the same.
//! - A pass of many short turns has a `Patience`: once that is used up it waits no more.

use serde_json::json;
use std::collections::BTreeSet;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// The longest a turn keeps the others waiting: as long as a catalog build may take.
const LIMIT: Duration = Duration::from_secs(600);
/// How long the lists' daily pass waits in all: it must not take hours behind a long enrichment.
const PATIENCE: Duration = Duration::from_secs(180);

static LINE: LazyLock<Line> = LazyLock::new(|| Line::new(LIMIT));

/// Waits for the turn of this server's heavy work. `what` is for the log.
pub async fn take(what: &'static str) -> Held {
    let held = LINE.join(what);
    LINE.turn_of(held.ticket).await;
    held
}

/// As `take`, but waits only as long as there is patience left.
pub async fn take_with(what: &'static str, patience: &Patience) -> Held {
    let held = LINE.join(what);
    patience.wait(LINE.turn_of(held.ticket)).await;
    held
}

/// A turn at once, whoever has it.
pub fn beside(what: &'static str) -> Held {
    LINE.join(what)
}

/// What a pass may still wait for its turns, all together.
pub struct Patience(Mutex<Duration>);

impl Default for Patience {
    fn default() -> Patience {
        Patience(Mutex::new(PATIENCE))
    }
}

impl Patience {
    async fn wait(&self, turn: impl Future<Output = ()>) {
        let left = *locked(&self.0);
        let at = Instant::now();
        let _ = tokio::time::timeout(left, turn).await;
        *locked(&self.0) = left.saturating_sub(at.elapsed());
    }
}

struct Line {
    limit: Duration,
    /// Who is at work or waits, in the order they came; and the next number.
    places: Mutex<(BTreeSet<u64>, u64)>,
    /// Somebody left.
    left: watch::Sender<()>,
}

/// A place in the line, until this is dropped.
#[must_use]
pub struct Held {
    line: &'static Line,
    ticket: u64,
    limit: JoinHandle<()>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Line {
    fn new(limit: Duration) -> Line {
        Line {
            limit,
            places: Mutex::default(),
            left: watch::Sender::new(()),
        }
    }

    fn join(&'static self, what: &'static str) -> Held {
        let ticket = {
            let mut places = locked(&self.places);
            places.1 += 1;
            let ticket = places.1;
            places.0.insert(ticket);
            ticket
        };
        let limit = tokio::spawn(async move {
            self.turn_of(ticket).await;
            tokio::time::sleep(self.limit).await;
            if self.leave(ticket) {
                let after = self.limit.as_secs();
                crate::log(json!({ "event": "heavy_turn_over", "what": what, "after_s": after }));
            }
        });
        Held {
            line: self,
            ticket,
            limit,
        }
    }

    /// Until everybody who came before has left.
    async fn turn_of(&self, ticket: u64) {
        let mut left = self.left.subscribe();
        while locked(&self.places).0.first().is_some_and(|t| *t < ticket) {
            if left.changed().await.is_err() {
                return;
            }
        }
    }

    fn leave(&self, ticket: u64) -> bool {
        let was_there = locked(&self.places).0.remove(&ticket);
        self.left.send_replace(());
        was_there
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.limit.abort();
        self.line.leave(self.ticket);
    }
}

/// For the test of a heavy job: with another one at work `work` must not begin (`has_begun`), while
/// `viewer`, what somebody may be waiting for, gets through; then `work` runs to its end.
#[cfg(any(test, feature = "testing"))]
pub async fn waits_its_turn<T>(
    work: impl Future<Output = T>,
    has_begun: impl Fn() -> bool,
    viewer: impl Future<Output = ()>,
) -> T {
    let other = beside("another");
    let mut work = std::pin::pin!(work);
    let meanwhile = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let got_through = tokio::time::timeout(Duration::from_secs(20), viewer).await;
        assert!(got_through.is_ok(), "the viewer waits too");
    };
    tokio::select! {
        _ = &mut work => panic!("it did not wait"),
        () = meanwhile => {}
    }
    assert!(!has_begun(), "it began while another was at work");
    drop(other);
    let made = work.await;
    assert!(has_begun(), "it never began");
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(limit: Duration) -> &'static Line {
        Box::leak(Box::new(Line::new(limit)))
    }

    async fn take(line: &'static Line) -> Held {
        let held = line.join("a test's");
        line.turn_of(held.ticket).await;
        held
    }

    async fn is_free(line: &'static Line) -> bool {
        let soon = Duration::from_millis(30);
        tokio::time::timeout(soon, take(line)).await.is_ok()
    }

    #[tokio::test]
    async fn one_at_a_time_and_a_failed_one_makes_room() {
        let line = line(LIMIT);
        let first = take(line).await;
        assert!(!is_free(line).await);
        drop(first);
        assert!(is_free(line).await);
        let broken = tokio::spawn(async move {
            let _turn = take(line).await;
            panic!("on purpose");
        });
        assert!(broken.await.is_err());
        assert!(is_free(line).await);
    }

    #[tokio::test]
    async fn a_hanging_one_keeps_the_others_only_so_long() {
        let line = line(Duration::from_millis(300));
        let hangs = take(line).await;
        assert!(!is_free(line).await);
        let next = tokio::time::timeout(Duration::from_secs(10), take(line)).await;
        let next = next.expect("the hanging one let go");
        // Its end, later, takes nothing from the one that has the turn now.
        drop(hangs);
        assert_eq!(locked(&line.places).0.len(), 1);
        drop(next);
        assert!(is_free(line).await);
    }

    #[tokio::test]
    async fn what_cannot_wait_starts_at_once_and_is_waited_for() {
        let line = line(LIMIT);
        let first = take(line).await;
        let urgent = line.join("urgent");
        drop(first);
        assert!(!is_free(line).await);
        drop(urgent);
        assert!(is_free(line).await);
    }

    #[tokio::test]
    async fn patience_is_for_all_turns_together() {
        let line = line(LIMIT);
        let _long = take(line).await;
        let patience = Patience(Mutex::new(Duration::from_millis(60)));
        let at = Instant::now();
        for _ in 0..50 {
            let held = line.join("lists");
            patience.wait(line.turn_of(held.ticket)).await;
        }
        assert!(at.elapsed() >= Duration::from_millis(60));
        assert_eq!(
            *locked(&patience.0),
            Duration::ZERO,
            "waited once, not fifty times"
        );
    }
}
