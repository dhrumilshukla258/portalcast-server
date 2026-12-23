//! Who writes the rows of broken streams when Rust does (stream_failures.rs has the rules): every stream that
//! failed or played, Rust's own (stream_events.rs) and those Node still serves (`POST /failures/told`), one after
//! the other, on a thread that may wait for the database. The streams themselves never wait.
//!
//! Rust's from the start on or not at all: `PORTALCAST_FAILURES` tells Node, which then writes none
//! (src/services/StreamFailures.ts). It needs the provider asked from here, both kinds: whether it is away decides what
//! a failure says of a title. `RUST_LEAVE=failures` is the way back.

use crate::admin_settings::Call;
use crate::answer_version::Input;
use crate::catalog_keeper::Keeper;
use crate::provider_side::Side;
use crate::stream_failures::{Failure, Hidden, Success, failed, succeeded};
use crate::time::now_ms;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Waiting for the database; what comes past them is not counted (and said so).
const WAITING_MAX: usize = 1000;

enum Told {
    Failed(Box<Failure>),
    Played(Success),
}

pub struct Rows {
    send: mpsc::Sender<Told>,
    is_away: Box<dyn Fn() -> bool + Send + Sync>,
}

/// What follows a change of the overrides (a title hidden, a category renamed), whoever made it here.
pub struct Overrides {
    pub node: Call,
    /// When it runs: it has to hear of what the change log does not show.
    pub keeper: Option<Keeper>,
}

impl Overrides {
    /// To be waited for before anybody is told: Node's caches of the overrides go, and the versions of the apps'
    /// lists move, Rust's own caches with them (src/infra/viewerSync.ts).
    pub async fn changed(&self) {
        if let Some(keeper) = &self.keeper {
            keeper.note(Input::Override);
        }
        let lost = ["overrides_not_told", "overrides_lost_on_node"];
        let (path, limit) = ("/__front/overrides-changed", Duration::from_secs(10));
        crate::admin_settings::tell(&self.node, path, json!({}), limit, lost).await;
    }
}

fn write(database: &Path, told: &Told) -> rusqlite::Result<Option<Hidden>> {
    let mut c = crate::db::open(database)?;
    match told {
        Told::Failed(failure) => failed(&mut c, failure, now_ms()),
        Told::Played(success) => succeeded(&mut c, success, now_ms()).map(|()| None),
    }
}

impl Rows {
    /// Starts the writer, for the life of the program.
    pub fn start(database: PathBuf, provider: Arc<Side>, overrides: Arc<Overrides>) -> Rows {
        let (send, mut waiting) = mpsc::channel::<Told>(WAITING_MAX);
        tokio::spawn(async move {
            while let Some(told) = waiting.recv().await {
                let database = database.clone();
                let written = tokio::task::spawn_blocking(move || write(&database, &told));
                match written.await {
                    Ok(Ok(None)) => {}
                    Ok(Ok(Some(hidden))) => {
                        crate::log(json!({
                            "event": "stream_hidden", "item": hidden.key, "title": hidden.title,
                            "profile": hidden.profile_id, "attempts": hidden.attempts,
                        }));
                        overrides.changed().await;
                    }
                    Ok(Err(error)) => crate::log(
                        json!({ "event": "stream_failure_not_stored", "error": error.to_string() }),
                    ),
                    Err(_) => crate::log(
                        json!({ "event": "stream_failure_not_stored", "error": "the work broke off" }),
                    ),
                }
            }
        });
        Rows {
            send,
            is_away: Box::new(move || provider.is_away()),
        }
    }

    /// `{ok, attempt, account, meta, status, error, host}`, as stream_events.rs makes it and Node sends it. What names no
    /// item is nothing to count.
    pub fn tell(&self, mut result: Value) {
        let told = if result["ok"] == true {
            Success::from_json(&result).map(Told::Played)
        } else {
            // Asked now: later the provider may be back.
            result["away"] = (self.is_away)().into();
            Failure::from_json(&result).map(|failure| Told::Failed(Box::new(failure)))
        };
        if let Some(told) = told
            && self.send.try_send(told).is_err()
        {
            crate::log(json!({ "event": "stream_failure_dropped" }));
        }
    }

    /// Rows whose results can be looked at.
    #[cfg(test)]
    fn for_tests(is_away: bool) -> (Rows, impl FnMut() -> Option<String>) {
        let (send, mut waiting) = mpsc::channel::<Told>(2);
        let rows = Rows {
            send,
            is_away: Box::new(move || is_away),
        };
        let next = move || {
            Some(match waiting.try_recv().ok()? {
                Told::Played(s) => format!("played {}", s.item_id),
                Told::Failed(f) => format!(
                    "failed {} {:?} {} {:?} away={} {}",
                    f.item_id, f.status, f.error, f.host, f.provider_away, f.attempt
                ),
            })
        };
        (rows, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A Node that is too busy to answer hears of a hidden title half a minute later: its lists would show it till
    /// its next start.
    #[tokio::test]
    async fn node_is_told_again_when_it_did_not_answer() {
        let asked: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let seen = asked.clone();
        let node: Call = Arc::new(move |path, _, _| {
            let mut asked = seen.lock().unwrap();
            asked.push(path);
            let is_first = asked.len() == 1;
            Box::pin(async move {
                match is_first {
                    true => Err("busy".to_string()),
                    false => Ok(json!({})),
                }
            })
        });
        let overrides = Overrides { node, keeper: None };
        overrides.changed().await;
        for _ in 0..500 {
            if asked.lock().unwrap().len() > 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*asked.lock().unwrap(), ["/__front/overrides-changed"; 2]);
        // It answered: nothing more is said.
        overrides.changed().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(asked.lock().unwrap().len(), 3);
    }

    /// What stream_events.rs makes of a stream, and what Node says of its own.
    #[test]
    fn a_result_is_a_failure_or_a_success_of_its_title() {
        let (rows, mut next) = Rows::for_tests(true);
        let meta = json!({ "kind": "movie", "label": "A film", "itemType": "movie", "itemId": "7", "attemptId": "a1" });
        rows.tell(json!({
            "ok": false, "attempt": "a1", "token": "a1", "meta": meta.clone(),
            "status": 404, "error": "gone", "host": "cdn.invalid",
        }));
        let want = "failed 7 Some(404) gone Some(\"cdn.invalid\") away=true a1";
        assert_eq!(next().as_deref(), Some(want));
        rows.tell(json!({ "ok": true, "attempt": "a1", "token": "a1", "meta": meta }));
        assert_eq!(next().as_deref(), Some("played 7"));
        rows.tell(
            json!({ "ok": true, "attempt": "n1", "meta": { "itemType": "movie", "itemId": "9" } }),
        );
        assert_eq!(next().as_deref(), Some("played 9"));
        assert_eq!(next(), None);
    }
}
