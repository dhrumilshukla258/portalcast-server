//! What Node must hear, because it keeps a copy of what was changed here: said before the answer goes out, and if
//! Node does not answer, again and again until it does (as home_version.rs `tell_node`): else it would go on with the
//! old copy till its next start.
//!
//! What waits is one note for each thing said, however often it changed meanwhile: Node reads the rows, or the message
//! says all. A note is only taken out by an answer to what was said after its last change.

use crate::admin_settings::Call;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Before the second try (short in tests); twice as long before each further one, up to `LONGEST`: a message that Node
/// refuses for good is not said every second till the next start.
const RETRY: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 1000 });
const LONGEST: Duration = RETRY.saturating_mul(60);

/// A path and its message.
type Said = (&'static str, String);

struct Note {
    message: Value,
    limit: Duration,
    /// Which change it is of.
    change: u64,
}

#[derive(Default)]
struct Waiting {
    changes: u64,
    notes: HashMap<Said, Note>,
    /// Somebody says them again already.
    is_retrying: bool,
}

pub struct NodeNews {
    node: Call,
    waiting: Mutex<Waiting>,
}

impl NodeNews {
    pub fn new(node: Call) -> Arc<NodeNews> {
        Arc::new(NodeNews {
            node,
            waiting: Mutex::default(),
        })
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether Node has answered, at most `limit` later. If not, it is told until it has.
    pub async fn tell(
        self: &Arc<Self>,
        path: &'static str,
        message: Value,
        limit: Duration,
    ) -> bool {
        let said: Said = (path, message.to_string());
        let change = {
            let mut waiting = self.waiting();
            waiting.changes += 1;
            let change = waiting.changes;
            // Noted first: whoever waits for this may be gone before Node answers.
            let note = Note {
                message: message.clone(),
                limit,
                change,
            };
            waiting.notes.insert(said.clone(), note);
            change
        };
        match (self.node)(path, message, limit).await {
            Ok(_) => {
                self.answered(&said, change);
                true
            }
            Err(error) => {
                self.keep_telling(path, &error);
                false
            }
        }
    }

    fn answered(&self, said: &Said, change: u64) {
        let mut waiting = self.waiting();
        if waiting.notes.get(said).is_some_and(|n| n.change <= change) {
            waiting.notes.remove(said);
        }
    }

    fn keep_telling(self: &Arc<Self>, path: &str, error: &str) {
        if std::mem::replace(&mut self.waiting().is_retrying, true) {
            return;
        }
        crate::log(json!({ "event": "node_not_told", "path": path, "error": error }));
        let news = self.clone();
        tokio::spawn(async move {
            let mut pause = RETRY;
            let mut last = 0;
            loop {
                tokio::time::sleep(pause).await;
                // Something new to say: soon again.
                let changes = news.waiting().changes;
                pause = if changes == last {
                    (pause * 2).min(LONGEST)
                } else {
                    RETRY
                };
                last = changes;
                let notes: Vec<(Said, Value, Duration, u64)> = {
                    let mut waiting = news.waiting();
                    waiting.is_retrying = !waiting.notes.is_empty();
                    let notes = waiting.notes.iter();
                    notes
                        .map(|(said, n)| (said.clone(), n.message.clone(), n.limit, n.change))
                        .collect()
                };
                if notes.is_empty() {
                    crate::log(json!({ "event": "node_told" }));
                    return;
                }
                for (said, message, limit, change) in notes {
                    if (news.node)(said.0, message, limit).await.is_ok() {
                        news.answered(&said, change);
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const LIMIT: Duration = Duration::from_secs(1);

    /// A Node that fails to answer so many times, and what it was told.
    fn node(fails: usize) -> (Arc<NodeNews>, Arc<Mutex<Vec<String>>>) {
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let (seen, tries) = (heard.clone(), AtomicUsize::new(0));
        let call: Call = Arc::new(move |path, message, _| {
            let is_heard = tries.fetch_add(1, Ordering::SeqCst) >= fails;
            seen.lock().unwrap().push(format!("{path} {message}"));
            Box::pin(async move {
                match is_heard {
                    true => Ok(Value::Null),
                    false => Err("busy".to_string()),
                }
            })
        });
        (NodeNews::new(call), heard)
    }

    async fn all_told(news: &NodeNews) {
        for _ in 0..500 {
            if news.waiting().notes.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("something still waits");
    }

    #[tokio::test]
    async fn node_is_told_until_it_answers() {
        let (news, heard) = node(5);
        assert!(!news.tell("/a", json!({}), LIMIT).await);
        all_told(&news).await;
        assert_eq!(*heard.lock().unwrap(), ["/a {}"; 6]);
        // It answered: nothing more is said.
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(heard.lock().unwrap().len(), 6);
        assert!(news.tell("/a", json!({}), LIMIT).await);
        assert_eq!(heard.lock().unwrap().len(), 7);
    }

    #[tokio::test]
    async fn what_is_never_heard_is_said_less_and_less() {
        let (news, heard) = node(usize::MAX);
        assert!(!news.tell("/a", json!({}), LIMIT).await);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let count = heard.lock().unwrap().len();
        assert!((2..=8).contains(&count), "{count}");
    }

    #[tokio::test]
    async fn one_note_waits_for_each_thing() {
        let (news, _) = node(usize::MAX);
        for key in ["x", "y", "x", "x"] {
            assert!(!news.tell("/a", json!({ "key": key }), LIMIT).await);
        }
        assert_eq!(news.waiting().notes.len(), 2);
        // An answer to what was said before the last change is none to that.
        let said: Said = ("/a", json!({ "key": "x" }).to_string());
        news.answered(&said, 3);
        assert_eq!(news.waiting().notes.len(), 2);
        news.answered(&said, 4);
        assert_eq!(news.waiting().notes.len(), 1);
    }
}
