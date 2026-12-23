//! The Home version (`X-Home-Version`, src/infra/answerVersion.ts) while both halves write what it
//! counts: a viewer's history, what anyone has watched, "Not interested".
//!
//! Each half counts only its own changes, and a count only grows. The version uses the sums, so
//! neither half can undo or miss the other's change, in whatever order they hear of them, and both
//! write the same text. Node's half comes with its answer stamp (`homeParts`), up to a second
//! late, as before. Rust's half is right here, so the answer to a write already carries the new
//! version. Node hears of it by message (`tell_node`, src/infra/viewerSync.ts): totals since this
//! start, sent again until Node has answered, so a lost, late or repeated one does no harm.
//!
//! Both halves start together (front.rs: when one process stops, both do) and Node's catalog version
//! begins with a random id per start, so counts that begin at 0 again never repeat a version. If
//! Node is ever restarted alone, Rust must send it everything again.

use crate::api::Viewers;
use crate::outcome::Outcome;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, watch};

/// What a request did: its answer and what it moves in the Home version,
/// counted as viewers.ts counts it.
#[derive(Debug)]
pub struct Written {
    pub outcome: Outcome,
    pub user: i64,
    pub profile: i64,
    /// Changes to this viewer's rows.
    pub own: i64,
    /// Those that change what others see in "Popular on this server".
    pub watched: i64,
    /// Changes to "Not interested".
    pub hidden: i64,
    /// The preferences were saved: the viewer's other open tabs are told.
    pub preferences: bool,
}

/// How long Node may take to answer one message, and the rest after a failure.
const CALL_LIMIT: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(1);

/// Node's half (answerVersion.ts homeStampParts). A stamp without it is an older Node's, which
/// keeps the rows in memory and cannot be told of a write: every write is then left to it.
#[derive(Clone, Debug, PartialEq)]
pub struct HomeParts {
    pub profile: Option<i64>,
    pub generation: i64,
    pub load: i64,
    /// By user id, for `profile`.
    pub own: HashMap<String, i64>,
    pub watched: i64,
    pub hidden: i64,
    pub catalog_gen: String,
    pub rest: String,
}

impl HomeParts {
    /// The stamp's `homeParts`.
    pub fn from_json(value: &Value) -> Option<HomeParts> {
        let count = |key: &str| value.get(key)?.as_i64();
        let text = |key: &str| value.get(key)?.as_str().map(String::from);
        Some(HomeParts {
            profile: match value.get("profile")? {
                Value::Null => None,
                id => Some(id.as_i64()?),
            },
            generation: count("generation")?,
            load: count("load")?,
            own: value
                .get("own")?
                .as_object()?
                .iter()
                .map(|(user, n)| Some((user.clone(), n.as_i64()?)))
                .collect::<Option<_>>()?,
            watched: count("watched")?,
            hidden: count("hidden")?,
            catalog_gen: text("catalogGen")?,
            rest: text("rest")?,
        })
    }
}

/// Rust's half, and what of it Node has not answered for yet.
#[derive(Default)]
struct Counts {
    generation: i64,
    watched: i64,
    hidden: i64,
    /// By (user, profile).
    own: HashMap<(i64, i64), i64>,
    /// Writes counted so far: the ticket of the last one.
    ticket: u64,
    untold: Untold,
}

/// Viewers whose rows changed, and users whose preferences were saved.
#[derive(Default)]
struct Untold {
    viewers: HashSet<(i64, i64)>,
    preferences: HashSet<i64>,
}

pub struct HomeCounters {
    counts: Mutex<Counts>,
    changed: Notify,
    /// The ticket Node has answered for.
    told: watch::Sender<u64>,
}

impl Default for HomeCounters {
    fn default() -> Self {
        HomeCounters {
            counts: Mutex::new(Counts::default()),
            changed: Notify::new(),
            told: watch::Sender::new(0),
        }
    }
}

impl HomeCounters {
    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a write. Called once it is committed, never before: a reader between the two gives new
    /// rows at the old version, which the next version replaces; the other way round, old rows
    /// would be kept for a year at the new one. Gives a ticket for `node_knows`; 0: nothing to tell.
    pub fn apply(&self, written: &Written) -> u64 {
        if written.own == 0 && written.hidden == 0 && !written.preferences {
            return 0;
        }
        let mut c = self.counts();
        c.generation += written.own;
        c.watched += written.watched;
        c.hidden += written.hidden;
        if written.own > 0 {
            let viewer = (written.user, written.profile);
            *c.own.entry(viewer).or_default() += written.own;
            c.untold.viewers.insert(viewer);
        }
        if written.preferences {
            c.untold.preferences.insert(written.user);
        }
        c.ticket += 1;
        let ticket = c.ticket;
        drop(c);
        self.changed.notify_one();
        ticket
    }

    /// An account is gone, with what it watched on these profiles; `watched`: some of that counted in "Popular on
    /// this server" (viewers.ts deleteAllProgressOf). As `apply`: once it is committed, and with its ticket.
    pub fn account_gone(&self, user: i64, profiles: &[i64], watched: bool) -> u64 {
        if profiles.is_empty() {
            return 0;
        }
        let mut c = self.counts();
        c.generation += 1;
        c.watched += i64::from(watched);
        for profile in profiles {
            *c.own.entry((user, *profile)).or_default() += 1;
            c.untold.viewers.insert((user, *profile));
        }
        c.ticket += 1;
        let ticket = c.ticket;
        drop(c);
        self.changed.notify_one();
        ticket
    }

    /// What answers carry now, from Node's half and this one: the Home version of a caller without
    /// a token, and every signed-in viewer's in parts (None: no active profile, they get the
    /// first one).
    pub fn versions(&self, catalog: &str, node: &HomeParts) -> (String, Option<Viewers>) {
        let c = self.counts();
        let everyone = format!("{catalog}.{}", node.generation + c.generation);
        let viewers = node.profile.map(|active| {
            let mut own = node.own.clone();
            for ((user, _), n) in c.own.iter().filter(|((_, p), _)| *p == active) {
                *own.entry(user.to_string()).or_default() += n;
            }
            Viewers {
                head: format!("{catalog}.{}.", node.load),
                own,
                tail: format!(
                    ".{}.{}.{}.{}",
                    node.watched + c.watched,
                    node.catalog_gen,
                    node.hidden + c.hidden,
                    node.rest
                ),
            }
        });
        (everyone, viewers)
    }

    /// Whether Node has not answered for a write yet: the Home version on answers it makes is then an
    /// old one.
    pub fn node_is_behind(&self) -> bool {
        // One after the other: `told` is never held while waiting for the counts.
        let told = *self.told.borrow();
        told < self.counts().ticket
    }

    /// Waits until Node has answered for this write; false when it takes longer.
    pub async fn node_knows(&self, ticket: u64, limit: Duration) -> bool {
        let mut told = self.told.subscribe();
        tokio::time::timeout(limit, told.wait_for(|t| *t >= ticket))
            .await
            .is_ok_and(|seen| seen.is_ok())
    }

    /// The message for what Node has not answered for, with its ticket; None when there is nothing.
    fn take(&self) -> Option<(Value, u64, Untold)> {
        let told = *self.told.borrow();
        let mut c = self.counts();
        if told >= c.ticket {
            return None;
        }
        let untold = std::mem::take(&mut c.untold);
        let own: serde_json::Map<String, Value> = untold
            .viewers
            .iter()
            .map(|v| {
                let n = c.own.get(v).copied().unwrap_or(0);
                (format!("{}:{}", v.0, v.1), n.into())
            })
            .collect();
        let preferences: Vec<i64> = untold.preferences.iter().copied().collect();
        let message = serde_json::json!({
            "generation": c.generation,
            "watched": c.watched,
            "hidden": c.hidden,
            "own": own,
            "preferences": preferences,
        });
        Some((message, c.ticket, untold))
    }

    fn put_back(&self, untold: Untold) {
        let mut c = self.counts();
        c.untold.viewers.extend(untold.viewers);
        c.untold.preferences.extend(untold.preferences);
    }
}

/// Tells Node of every write, one message at a time, several writes in one when they come faster;
/// runs as long as the server. `call` sends the body to `POST /__front/viewer-changed` and is Ok on a
/// 200.
pub async fn tell_node<F, Fut>(counters: Arc<HomeCounters>, call: F)
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut failing = false;
    loop {
        let Some((message, ticket, untold)) = counters.take() else {
            counters.changed.notified().await;
            continue;
        };
        let answered = match tokio::time::timeout(CALL_LIMIT, call(message)).await {
            Ok(answered) => answered,
            Err(_) => Err("no answer in time".into()),
        };
        match answered {
            Ok(()) => {
                counters.told.send_replace(ticket);
                if failing {
                    crate::log(serde_json::json!({ "event": "viewer_changes_told" }));
                }
                failing = false;
            }
            Err(error) => {
                counters.put_back(untold);
                if !failing {
                    crate::log(
                        serde_json::json!({ "event": "viewer_changes_not_told", "error": error }),
                    );
                }
                failing = true;
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrote(user: i64, own: i64, watched: i64, hidden: i64, preferences: bool) -> Written {
        Written {
            outcome: crate::outcome::reply(hyper::StatusCode::OK, String::new()),
            user,
            profile: 2,
            own,
            watched,
            hidden,
            preferences,
        }
    }

    fn node() -> HomeParts {
        HomeParts::from_json(&serde_json::json!({
            "profile": 2, "generation": 5, "load": 1, "own": {"1": 4}, "watched": 2, "hidden": 3,
            "catalogGen": "9", "rest": "20809.0.0..0",
        }))
        .unwrap()
    }

    #[test]
    fn versions_are_the_sum_of_both_halves() {
        let counters = HomeCounters::default();
        counters.apply(&wrote(1, 3, 1, 0, false));
        counters.apply(&wrote(7, 1, 0, 1, false));
        let (everyone, viewers) = counters.versions("cv", &node());
        assert_eq!(everyone, "cv.9");
        let v = viewers.unwrap();
        assert_eq!((v.head.as_str(), v.own["1"], v.own["7"]), ("cv.1.", 7, 1));
        assert_eq!(v.tail, ".3.9.4.20809.0.0..0");
        // Another profile is active: this half's counts are for the one written to.
        let other = HomeParts {
            profile: Some(3),
            own: HashMap::new(),
            ..node()
        };
        assert!(counters.versions("cv", &other).1.unwrap().own.is_empty());
        let none = HomeParts {
            profile: None,
            ..node()
        };
        assert_eq!(counters.versions("cv", &none).1, None);
    }

    /// What a deleted account watched is in nobody's "Popular on this server" any more: every viewer's version moves.
    #[test]
    fn an_account_that_goes_moves_what_others_see() {
        let counters = HomeCounters::default();
        assert_eq!(counters.account_gone(9, &[], false), 0);
        assert!(!counters.node_is_behind());
        let before = counters.versions("cv", &node()).1.unwrap();
        counters.account_gone(9, &[2, 3], true);
        let after = counters.versions("cv", &node()).1.unwrap();
        assert_eq!(before.own.get("1"), after.own.get("1"));
        assert_ne!(before.tail, after.tail);
        let (message, ..) = counters.take().unwrap();
        assert_eq!(
            message,
            serde_json::json!({"generation": 1, "watched": 1, "hidden": 0, "own": {"9:2": 1, "9:3": 1}, "preferences": []})
        );
        // Nothing of it was watched: only its own version moves.
        counters.account_gone(8, &[2], false);
        assert_eq!(counters.versions("cv", &node()).1.unwrap().tail, after.tail);
    }

    #[test]
    fn an_older_nodes_stamp_has_no_parts() {
        assert_eq!(HomeParts::from_json(&Value::Null), None);
        assert_eq!(
            HomeParts::from_json(&serde_json::json!({"profile": 2, "generation": 1})),
            None
        );
    }

    #[test]
    fn a_message_not_answered_is_said_again_with_the_newer_totals() {
        let counters = HomeCounters::default();
        assert!(counters.take().is_none());
        assert_eq!(counters.apply(&wrote(1, 0, 0, 0, false)), 0);
        assert!(!counters.node_is_behind());
        counters.apply(&wrote(1, 1, 0, 0, false));
        let (first, _, untold) = counters.take().unwrap();
        assert_eq!(first["own"], serde_json::json!({"1:2": 1}));
        // Lost; meanwhile another write.
        counters.put_back(untold);
        assert!(counters.node_is_behind());
        let ticket = counters.apply(&wrote(1, 2, 1, 0, true));
        let (second, last, _) = counters.take().unwrap();
        assert_eq!(last, ticket);
        assert_eq!(
            second,
            serde_json::json!({"generation": 3, "watched": 1, "hidden": 0, "own": {"1:2": 3}, "preferences": [1]})
        );
        counters.told.send_replace(last);
        assert!(!counters.node_is_behind() && counters.take().is_none());
    }

    #[tokio::test]
    async fn node_is_told_and_a_failure_is_tried_again() {
        let counters = Arc::new(HomeCounters::default());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let teller = tokio::spawn(tell_node(counters.clone(), move |message| {
            let mut calls = seen.lock().unwrap();
            calls.push(message);
            let first = calls.len() == 1;
            async move {
                if first {
                    Err("down".to_string())
                } else {
                    Ok(())
                }
            }
        }));
        let ticket = counters.apply(&wrote(1, 1, 0, 0, false));
        assert!(!counters.node_knows(ticket, Duration::from_millis(50)).await);
        assert!(counters.node_knows(ticket, Duration::from_secs(10)).await);
        teller.abort();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1]);
    }
}
