//! One limit for every ffmpeg and ffprobe this program starts (the segments, subtitles, scaled pictures and
//! readings of keyframes of local_hls.rs and picture_sizes.rs, the probes and conversions of media_probe.rs).
//! Each kind keeps its own smaller limit besides; this is the one that follows the machine.
//!
//! - The number of places is the number of cores, but at least 2 and at most 6.
//! - **Viewers before background**: whatever someone waits for (a segment, a subtitle, a picture, a stream's
//!   probe) takes a place when there is one. Background work (a reading of a file's keyframes, a picture scaled ahead) may hold half
//!   of the places at most, so a viewer always finds some.

use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

const LEAST: usize = 2;
const MOST: usize = 6;

/// The places for a machine of `cores`.
pub fn places_for(cores: usize) -> usize {
    cores.clamp(LEAST, MOST)
}

/// What a program holds while it runs; dropped, it gives the places back.
#[derive(Default)]
pub struct Held(Vec<OwnedSemaphorePermit>);

impl Held {
    /// Together with a place of its own kind.
    pub fn with(mut self, own: OwnedSemaphorePermit) -> Held {
        self.0.push(own);
        self
    }
}

pub struct Slots {
    all: Arc<Semaphore>,
    background: Arc<Semaphore>,
}

impl Slots {
    pub fn new(places: usize) -> Slots {
        let places = places.max(1);
        Slots {
            all: Arc::new(Semaphore::new(places)),
            background: Arc::new(Semaphore::new((places / 2).max(1))),
        }
    }

    /// A place for what someone waits for. None: none came free within `wait`.
    pub async fn viewer(&self, wait: Duration) -> Option<Held> {
        let place = timeout(wait, self.all.clone().acquire_owned()).await;
        Some(Held(vec![place.ok()?.ok()?]))
    }

    /// A place for work nobody waits for.
    pub async fn background(&self, wait: Duration) -> Option<Held> {
        let both = async {
            let own = self.background.clone().acquire_owned().await.ok()?;
            let place = self.all.clone().acquire_owned().await.ok()?;
            Some(Held(vec![own, place]))
        };
        timeout(wait, both).await.ok().flatten()
    }

    pub fn free(&self) -> usize {
        self.all.available_permits()
    }
}

/// The places of this program.
pub fn shared() -> &'static Slots {
    static SHARED: OnceLock<Slots> = OnceLock::new();
    SHARED.get_or_init(|| {
        // Tests of other modules run at once in one process and must not wait for each other's places.
        if cfg!(test) {
            return Slots::new(64);
        }
        let cores = std::thread::available_parallelism().map_or(LEAST, usize::from);
        Slots::new(places_for(cores))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_follow_the_cores_between_two_and_six() {
        assert_eq!(places_for(1), 2);
        assert_eq!(places_for(4), 4);
        assert_eq!(places_for(64), 6);
    }

    #[tokio::test]
    async fn background_work_leaves_places_to_viewers() {
        let slots = Slots::new(4);
        let wait = Duration::from_millis(30);
        let first = slots.background(wait).await.unwrap();
        let second = slots.background(wait).await.unwrap();
        // Half of the places: a third background run waits, a viewer does not.
        assert!(slots.background(wait).await.is_none());
        assert_eq!(slots.free(), 2);
        let viewer = slots.viewer(wait).await.unwrap();
        assert_eq!(slots.free(), 1);
        drop((first, second, viewer));
        assert_eq!(slots.free(), 4);
        // The places are given back when a waiting run gives up.
        let _all: Vec<Held> = vec![
            slots.viewer(wait).await.unwrap(),
            slots.viewer(wait).await.unwrap(),
            slots.viewer(wait).await.unwrap(),
            slots.viewer(wait).await.unwrap(),
        ];
        assert!(slots.viewer(wait).await.is_none());
        assert!(slots.background(wait).await.is_none());
    }
}
