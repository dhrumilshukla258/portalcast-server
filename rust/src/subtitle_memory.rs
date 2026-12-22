//! What subtitles.rs and subtitle_search.rs keep in memory, and work that several wait for.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

const ENTRIES_MAX: usize = 500;

struct Entry<T> {
    at: Instant,
    value: T,
    size: usize,
}

struct Held<T> {
    entries: HashMap<String, Entry<T>>,
    /// Bytes of all entries, their keys too.
    size: usize,
}

impl<T> Held<T> {
    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.size -= entry.size;
        }
    }
}

/// Answers for a while, in at most `budget` bytes: the oldest are forgotten first.
pub(crate) struct Kept<T> {
    held: Mutex<Held<T>>,
    for_long: Duration,
    budget: usize,
}

impl<T: Clone> Kept<T> {
    pub fn new(for_long: Duration, budget: usize) -> Kept<T> {
        let held = Held {
            entries: HashMap::new(),
            size: 0,
        };
        Kept {
            held: Mutex::new(held),
            for_long,
            budget,
        }
    }

    pub fn get(&self, key: &str) -> Option<T> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = held.entries.get(key)?;
        if entry.at.elapsed() < self.for_long {
            return Some(entry.value.clone());
        }
        held.remove(key);
        None
    }

    /// `size`: about how many bytes the value takes. One larger than the budget is not kept.
    pub fn put(&self, key: &str, value: T, size: usize) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.remove(key);
        let size = size + key.len();
        if size > self.budget {
            return;
        }
        let at = Instant::now();
        held.entries.insert(key.into(), Entry { at, value, size });
        held.size += size;
        while held.size > self.budget || held.entries.len() > ENTRIES_MAX {
            let oldest = held.entries.iter().min_by_key(|(_, entry)| entry.at);
            let Some(oldest) = oldest.map(|(key, _)| key.clone()) else {
                return;
            };
            held.remove(&oldest);
        }
    }

    pub fn forget(&self, key: &str) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.remove(key);
    }
}

/// Work that is done once for everyone who waits for it, whatever comes of it: a failure is everyone's
/// too. When the one whose request does it leaves, the next one who waits begins it anew.
pub(crate) struct Shared<T>(Mutex<HashMap<String, Weak<OnceCell<T>>>>);

impl<T> Default for Shared<T> {
    fn default() -> Self {
        Shared(Mutex::default())
    }
}

impl<T: Clone> Shared<T> {
    pub async fn run(&self, key: &str, work: impl Future<Output = T>) -> T {
        let cell = {
            let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            held.retain(|_, cell| cell.strong_count() > 0);
            let known = held.get(key).and_then(Weak::upgrade);
            known.unwrap_or_else(|| {
                let cell = Arc::new(OnceCell::new());
                held.insert(key.into(), Arc::downgrade(&cell));
                cell
            })
        };
        cell.get_or_init(|| work).await.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn what_is_kept_fits_its_budget() {
        let kept = Kept::new(Duration::from_secs(60), 100);
        for key in ["a", "b", "c"] {
            kept.put(key, key.to_string(), 39);
        }
        assert_eq!(kept.get("a"), None, "the oldest went");
        assert_eq!(kept.get("c").as_deref(), Some("c"));
        // The same key again takes its own place.
        kept.put("c", "new".into(), 39);
        assert_eq!(kept.get("b").as_deref(), Some("b"));
        assert_eq!(kept.get("c").as_deref(), Some("new"));
        // One that is too large, in place of one that was not.
        kept.put("c", "large".into(), 100);
        assert_eq!(kept.get("c"), None);
        kept.forget("b");
        assert_eq!(kept.held.lock().unwrap().size, 0);

        let many = Kept::new(Duration::from_secs(60), usize::MAX);
        for n in 0..=ENTRIES_MAX {
            many.put(&n.to_string(), n, 1);
        }
        assert_eq!(many.held.lock().unwrap().entries.len(), ENTRIES_MAX);

        let short = Kept::new(Duration::ZERO, 100);
        short.put("a", 1, 1);
        assert_eq!(short.get("a"), None);
        assert_eq!(short.held.lock().unwrap().size, 0);
    }

    async fn fails(count: &AtomicUsize) -> Result<(), &'static str> {
        count.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(50)).await;
        Err("no")
    }

    #[tokio::test]
    async fn a_failure_is_everyones_who_waited() {
        let shared = Shared::default();
        let count = AtomicUsize::new(0);
        let (a, b, c) = tokio::join!(
            shared.run("x", fails(&count)),
            shared.run("x", fails(&count)),
            shared.run("other", fails(&count)),
        );
        assert_eq!((a, b, c), (Err("no"), Err("no"), Err("no")));
        assert_eq!(count.load(Ordering::SeqCst), 2);
        // Who asks later asks anew.
        assert_eq!(shared.run("x", fails(&count)).await, Err("no"));
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn the_next_one_goes_on_when_the_first_leaves() {
        let shared = Shared::default();
        let count = AtomicUsize::new(0);
        let first = async {
            let limit = Duration::from_millis(10);
            tokio::time::timeout(limit, shared.run("x", fails(&count))).await
        };
        let (first, second) = tokio::join!(first, shared.run("x", fails(&count)));
        assert!(first.is_err());
        assert_eq!(second, Err("no"));
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}
