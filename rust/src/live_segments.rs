//! Live segments, fetched once for everybody who watches the channel (services/segmentCache.ts). One is
//! kept a minute from when it was first asked for.
//!
//! - **Who waits, fetches.** The first viewer's request does the fetch; when that viewer leaves, the next
//!   one waiting starts it again, and when nobody waits it ends at once, with its connection.
//! - **At most `MAX_BYTES` are kept** (Node counts only segments, 500 of them); the oldest go first. What
//!   is being sent stays until it is sent, whether kept or not.
//! - A failure is not kept.

use bytes::Bytes;
use hyper::header::HeaderValue;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

const KEEP: Duration = Duration::from_secs(60);
const SWEEP: Duration = Duration::from_secs(10);
const MAX_SEGMENTS: usize = 500;
/// Two minutes of a good channel, or a few seconds of twenty.
const MAX_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone)]
pub struct Segment {
    pub bytes: Bytes,
    pub content_type: HeaderValue,
}

struct Slot {
    since: Instant,
    made: Arc<OnceCell<Option<Segment>>>,
}

impl Slot {
    fn size(&self) -> usize {
        self.made
            .get()
            .and_then(Option::as_ref)
            .map_or(0, |s| s.bytes.len())
    }
}

pub struct Segments {
    slots: Mutex<HashMap<String, Slot>>,
    sweeping: AtomicBool,
    max_bytes: usize,
}

impl Default for Segments {
    fn default() -> Self {
        Segments {
            slots: Mutex::default(),
            sweeping: AtomicBool::new(false),
            max_bytes: MAX_BYTES,
        }
    }
}

impl Segments {
    fn slots(&self) -> MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The segment called `key`, kept or from `fetch`. None: it could not be fetched.
    pub async fn get<F>(self: &Arc<Self>, key: &str, fetch: impl FnOnce() -> F) -> Option<Segment>
    where
        F: Future<Output = Option<Segment>>,
    {
        let made = self.slot(key);
        let segment = made.get_or_init(fetch).await.clone();
        let mut slots = self.slots();
        if segment.is_none() {
            if slots.get(key).is_some_and(|s| Arc::ptr_eq(&s.made, &made)) {
                slots.remove(key);
            }
        } else {
            self.make_room(&mut slots, key);
        }
        segment
    }

    fn slot(self: &Arc<Self>, key: &str) -> Arc<OnceCell<Option<Segment>>> {
        let mut slots = self.slots();
        if let Some(slot) = slots.get(key).filter(|s| s.since.elapsed() < KEEP) {
            return slot.made.clone();
        }
        if slots.len() >= MAX_SEGMENTS
            && let Some(oldest) = oldest(&slots, key)
        {
            slots.remove(&oldest);
        }
        let made: Arc<OnceCell<Option<Segment>>> = Arc::default();
        let since = Instant::now();
        let slot = Slot {
            since,
            made: made.clone(),
        };
        slots.insert(key.to_string(), slot);
        drop(slots);
        self.sweep_later();
        made
    }

    /// Lets the oldest go until the rest fits; not `key`, which was just asked for.
    fn make_room(&self, slots: &mut HashMap<String, Slot>, key: &str) {
        let mut held: usize = slots.values().map(Slot::size).sum();
        while held > self.max_bytes {
            let Some(gone) = oldest(slots, key).and_then(|k| slots.remove(&k)) else {
                return;
            };
            held -= gone.size();
        }
    }

    /// Drops what is over while anything is kept.
    fn sweep_later(self: &Arc<Self>) {
        if self.sweeping.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SWEEP).await;
                let Some(me) = me.upgrade() else { return };
                let mut slots = me.slots();
                slots.retain(|_, s| s.since.elapsed() < KEEP);
                if slots.is_empty() {
                    slots.shrink_to_fit();
                    // Under the lock: one kept from now on starts a new sweep.
                    me.sweeping.store(false, Ordering::Release);
                    return;
                }
            }
        });
    }
}

/// The one asked for first, of those that are fetched.
fn oldest(slots: &HashMap<String, Slot>, but: &str) -> Option<String> {
    slots
        .iter()
        .filter(|(key, slot)| *key != but && slot.made.initialized())
        .min_by_key(|(_, slot)| slot.since)
        .map(|(key, _)| key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn segment(size: usize) -> Option<Segment> {
        Some(Segment {
            bytes: Bytes::from(vec![7; size]),
            content_type: HeaderValue::from_static("video/mp2t"),
        })
    }

    #[tokio::test]
    async fn one_fetch_for_everybody() {
        let segments: Arc<Segments> = Arc::default();
        let fetched = Arc::new(AtomicUsize::new(0));
        let ask = || {
            let (segments, fetched) = (segments.clone(), fetched.clone());
            tokio::spawn(async move {
                let fetch = || async move {
                    fetched.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    segment(10)
                };
                segments.get("a", fetch).await.map(|s| s.bytes.len())
            })
        };
        // The first viewer leaves while the others wait: one of them starts it again.
        let first = ask();
        while fetched.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        let others = [ask(), ask(), ask()];
        first.abort();
        for other in others {
            assert_eq!(other.await.unwrap(), Some(10));
        }
        assert_eq!(fetched.load(Ordering::SeqCst), 2);
        assert_eq!(ask().await.unwrap(), Some(10));
        assert_eq!(fetched.load(Ordering::SeqCst), 2, "kept");
    }

    #[tokio::test]
    async fn a_failure_is_not_kept_and_the_oldest_go() {
        let segments = Arc::new(Segments {
            max_bytes: 25,
            ..Segments::default()
        });
        assert!(segments.get("x", || async { None }).await.is_none());
        assert!(segments.slots().is_empty());
        for key in ["a", "b", "c"] {
            segments.get(key, || async { segment(10) }).await.unwrap();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let mut kept: Vec<String> = segments.slots().keys().cloned().collect();
        kept.sort();
        assert_eq!(kept, ["b", "c"]);
        // One larger than all the room is given, and is the only one left.
        let large = segments.get("d", || async { segment(30) }).await.unwrap();
        assert_eq!(large.bytes.len(), 30);
        assert_eq!(segments.slots().len(), 1);
    }
}
