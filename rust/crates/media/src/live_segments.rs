//! Live segments, fetched once for everybody who watches the channel (services/segmentCache.ts). One is
//! kept a minute from when it was first asked for.
//!
//! - **Who waits, fetches.** The first viewer's request does the fetch; when that viewer leaves, the next
//!   one waiting starts it again, and when nobody waits it ends at once, with its connection.
//! - **At most `MAX_BYTES` are kept** (Node counts only segments, 500 of them); the oldest go first. What
//!   is being sent stays until it is sent, whether kept or not.
//! - **At most `FETCHING` are on their way** at once: each takes room before it is asked for. One that
//!   gets none in time is None here, and is passed on as it arrives, which holds next to nothing.
//! - **One that does not tell its length** and outgrows its room is not kept: its first viewer gets what is
//!   here and the rest as it comes (`Rest`), all from one request; the room is taken until what is here has
//!   gone out. A read-ahead stops there.
//! - **A provider that wants fewer requests (429)** is not asked again by each who waits: all hear so (`Missing`).
//! - A failure is not kept, nor a segment whose number now stands for another address (a provider that
//!   starts again from 1). Only the path counts: a query can carry a new token each time.

use crate::stream_playlist::{Read, Taken, read, take};
use crate::stream_relay::is_packed;
use crate::upstream::Got;
use bytes::Bytes;
use hyper::header::HeaderValue;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};

const KEEP: Duration = Duration::from_secs(60);
const SWEEP: Duration = Duration::from_secs(10);
const MAX_SEGMENTS: usize = 500;
/// Two minutes of a good channel, or a few seconds of twenty.
const MAX_BYTES: usize = 128 * 1024 * 1024;

/// The bytes on their way at once, and what one counts for before its length is known.
const FETCHING: usize = 128 * 1024 * 1024;
const FIRST_ROOM: usize = 8 * 1024 * 1024;
const ROOM_WAIT: Duration = Duration::from_secs(3);
/// What one permit stands for.
const UNIT: usize = 64 * 1024;

fn units(bytes: usize) -> usize {
    bytes.div_ceil(UNIT).max(1)
}

/// Room for a segment on its way, given back when it is dropped.
pub struct Room {
    all: Arc<Semaphore>,
    held: OwnedSemaphorePermit,
    wait: Duration,
}

impl Room {
    async fn take(all: &Arc<Semaphore>, count: usize, wait: Duration) -> Option<Room> {
        let held = all.clone().acquire_many_owned(u32::try_from(count).ok()?);
        let held = tokio::time::timeout(wait, held).await.ok()?.ok()?;
        let all = all.clone();
        Some(Room { all, held, wait })
    }

    /// Makes it the room for a segment of this length, or, when that is not known, twice the first
    /// room. Gives the most the segment may have; None: there is not enough in time.
    pub async fn fit(&mut self, length: Option<usize>) -> Option<usize> {
        let most = length.unwrap_or(2 * FIRST_ROOM);
        let (held, wanted) = (self.held.num_permits(), units(most));
        if wanted > held {
            let more = Room::take(&self.all, wanted - held, self.wait).await?;
            self.held.merge(more.held);
        } else {
            drop(self.held.split(held - wanted));
        }
        Some(most)
    }
}

#[derive(Clone)]
pub struct Segment {
    pub bytes: Bytes,
    pub content_type: HeaderValue,
}

impl Segment {
    pub fn new(mut bytes: Vec<u8>, content_type: Option<HeaderValue>) -> Segment {
        // What is kept counts by its length.
        bytes.shrink_to_fit();
        let kind = content_type.filter(|k| !k.is_empty());
        Segment {
            bytes: bytes.into(),
            content_type: kind.unwrap_or_else(|| HeaderValue::from_static("video/mp2t")),
        }
    }
}

/// The answer whose segment outgrew its room, with that room, for the viewer it was asked for.
pub type Rest = Mutex<Option<Box<Got>>>;

/// A segment's body, of this length, with room for `most` bytes. `Large`: it does not tell its length.
pub async fn read_segment(got: Got, length: Option<usize>, most: usize) -> Taken {
    if length.is_none() && !is_packed(&got.headers) {
        return take(got, most).await;
    }
    match read(got, most).await {
        Read::Whole(bytes) => Taken::Whole(bytes),
        _ => Taken::Cut,
    }
}

/// Why there is no segment to share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// The provider wants fewer requests: nobody asks again at once.
    TooMany,
    /// Whoever wants it asks for it alone.
    Unshared,
}

type Made = Result<Segment, Missing>;

struct Slot {
    since: Instant,
    /// The path of its address.
    path: String,
    made: Arc<OnceCell<Made>>,
}

impl Slot {
    fn size(&self) -> usize {
        self.made
            .get()
            .and_then(|made| made.as_ref().ok())
            .map_or(0, |s| s.bytes.len())
    }
}

pub struct Segments {
    slots: Mutex<HashMap<String, Slot>>,
    sweeping: AtomicBool,
    max_bytes: usize,
    fetching: Arc<Semaphore>,
    room_wait: Duration,
}

impl Default for Segments {
    fn default() -> Self {
        Segments {
            slots: Mutex::default(),
            sweeping: AtomicBool::new(false),
            max_bytes: MAX_BYTES,
            fetching: Arc::new(Semaphore::new(units(FETCHING))),
            room_wait: ROOM_WAIT,
        }
    }
}

impl Segments {
    fn slots(&self) -> MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Room for one more segment on its way. None: there is none in time.
    pub async fn room(&self) -> Option<Room> {
        Room::take(&self.fetching, units(FIRST_ROOM), self.room_wait).await
    }

    /// The room taken now.
    #[cfg(test)]
    pub fn room_taken(&self) -> usize {
        units(FETCHING) - self.fetching.available_permits()
    }

    /// Whether this segment is kept, or on its way.
    pub fn has(&self, key: &str, path: &str) -> bool {
        let slots = self.slots();
        let slot = slots.get(key);
        slot.is_some_and(|s| s.since.elapsed() < KEEP && s.path == path)
    }

    /// Whether several wait for this segment.
    pub fn is_shared(&self, key: &str) -> bool {
        // One is the slot's own, and each who asks holds one.
        let slots = self.slots();
        slots
            .get(key)
            .is_some_and(|s| Arc::strong_count(&s.made) > 2)
    }

    /// `ask` for a `fetch` that does not tell why there is none.
    pub async fn get<F>(
        self: &Arc<Self>,
        key: &str,
        path: &str,
        fetch: impl FnOnce() -> F,
    ) -> Option<Segment>
    where
        F: Future<Output = Option<Segment>>,
    {
        let fetch = || {
            let fetched = fetch();
            async move { fetched.await.ok_or(Missing::Unshared) }
        };
        self.ask(key, path, fetch).await.ok()
    }

    /// The segment called `key`, whose address has this path, kept or from `fetch`.
    pub async fn ask<F>(self: &Arc<Self>, key: &str, path: &str, fetch: impl FnOnce() -> F) -> Made
    where
        F: Future<Output = Made>,
    {
        let made = self.slot(key, path);
        let segment = made.get_or_init(fetch).await.clone();
        let mut slots = self.slots();
        if segment.is_err() {
            if slots.get(key).is_some_and(|s| Arc::ptr_eq(&s.made, &made)) {
                slots.remove(key);
            }
        } else {
            self.make_room(&mut slots, key);
        }
        segment
    }

    fn slot(self: &Arc<Self>, key: &str, path: &str) -> Arc<OnceCell<Made>> {
        let mut slots = self.slots();
        if let Some(slot) = slots.get(key)
            && slot.since.elapsed() < KEEP
            && slot.path == path
        {
            return slot.made.clone();
        }
        if slots.len() >= MAX_SEGMENTS
            && let Some(oldest) = oldest(&slots, key)
        {
            slots.remove(&oldest);
        }
        let made: Arc<OnceCell<Made>> = Arc::default();
        let since = Instant::now();
        let slot = Slot {
            since,
            path: path.to_string(),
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
                segments.get("a", "/a", fetch).await.map(|s| s.bytes.len())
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
        assert!(segments.get("x", "/", || async { None }).await.is_none());
        assert!(segments.slots().is_empty());
        for key in ["a", "b", "c"] {
            segments
                .get(key, "/", || async { segment(10) })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let mut kept: Vec<String> = segments.slots().keys().cloned().collect();
        kept.sort();
        assert_eq!(kept, ["b", "c"]);
        // One larger than all the room is given, and is the only one left.
        let large = segments
            .get("d", "/", || async { segment(30) })
            .await
            .unwrap();
        assert_eq!(large.bytes.len(), 30);
        assert_eq!(segments.slots().len(), 1);
    }

    #[tokio::test]
    async fn a_number_used_again_is_another_segment() {
        let segments: Arc<Segments> = Arc::default();
        for (path, size, given) in [
            ("/a/7.ts", 10, 10),
            ("/a/7.ts", 20, 10),
            ("/b/7.ts", 20, 20),
            ("/b/7.ts", 30, 20),
        ] {
            let got = segments.get("7", path, || async { segment(size) }).await;
            assert_eq!(got.unwrap().bytes.len(), given, "{path} {size}");
        }
        assert_eq!(segments.slots().len(), 1);
    }

    #[tokio::test]
    async fn segments_on_their_way_take_room() {
        let segments = Segments {
            fetching: Arc::new(Semaphore::new(3 * units(FIRST_ROOM) + 1)),
            room_wait: Duration::from_millis(20),
            ..Segments::default()
        };
        let free = || segments.fetching.available_permits();
        let mut first = segments.room().await.unwrap();
        assert_eq!(first.fit(Some(1000)).await, Some(1000));
        assert_eq!(free(), 3 * units(FIRST_ROOM));
        let mut second = segments.room().await.unwrap();
        let others = (
            segments.room().await.unwrap(),
            segments.room().await.unwrap(),
        );
        // Twice the first room is not there beside the others.
        assert!(second.fit(None).await.is_none());
        assert!(segments.room().await.is_none());
        drop(others);
        assert_eq!(second.fit(Some(FIRST_ROOM + 1)).await, Some(FIRST_ROOM + 1));
        drop((first, second));
        assert_eq!(free(), 3 * units(FIRST_ROOM) + 1);
    }
}
