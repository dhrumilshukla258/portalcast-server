//! What the work on the provider's lists asks through: the provider, and the clock with its waits. Both
//! are passed in, so a test runs a day of it in milliseconds.
//!
//! **Three answers, never two:** an answer (`Reply::Ok`, which may say "there is none"), or none (all the
//! others). Only an answer may change a stored row. There are no tries here: how often a question is sent,
//! its pace and its waits are the provider's own (provider_pace.rs). The provider asked from here
//! (`ProviderLists`) is in the program's list_source.rs: it needs the provider's side.

use crate::provider_door::Given;
use serde_json::Value;
use std::future::Future;
use std::time::Duration;

/// Holds the provider's own data: no Debug, and never in a log.
pub enum Reply {
    Ok(Given),
    /// The provider cannot be reached.
    Down,
    /// It failed another way; the HTTP status when there was one.
    Failed(Option<u16>),
    /// Signing in was refused a while ago and is not tried now.
    Paused,
}

pub trait ListSource: Send + Sync {
    /// One question of provider_side.rs `Side::answer`: `movies`, `series`, `channel_groups`, `channels`,
    /// `movie_groups`, `series_groups` or `epg`, with its args.
    fn ask(&self, op: &'static str, args: Value) -> impl Future<Output = Reply> + Send;
    /// The id range of the profile that is asked now. `NO_SLOT`: there is none.
    fn slot(&self) -> u64;
}

/// No profile has it (profileIds.ts MAX_SLOT is 31).
pub const NO_SLOT: u64 = u64::MAX;

pub trait Pace: Send + Sync {
    /// Milliseconds since 1970.
    fn now_ms(&self) -> u64;
    fn wait(&self, ms: u64) -> impl Future<Output = ()> + Send;
    /// A pause that Node does not make. The tests that replay Node's steps leave it out of their clock.
    fn rest(&self, ms: u64) -> impl Future<Output = ()> + Send {
        self.wait(ms)
    }
}

/// The clock on the wall, and real waits.
#[derive(Clone, Copy, Default)]
pub struct RealPace;

impl Pace for RealPace {
    fn now_ms(&self) -> u64 {
        crate::time::now_ms()
    }

    async fn wait(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}
