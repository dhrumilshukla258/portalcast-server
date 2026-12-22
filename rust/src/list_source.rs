//! What the work on the provider's lists asks through: the provider, and the clock with its waits. Both
//! are passed in, so a test runs a day of it in milliseconds.
//!
//! **Three answers, never two:** an answer (`Reply::Ok`, which may say "there is none"), or none (all the
//! others). Only an answer may change a stored row. There are no tries here: how often a question is sent,
//! its pace and its waits are the provider's own (provider_pace.rs).

#![allow(dead_code)] // wired by the lead

use crate::provider_door::{self, Answer, Given};
use crate::provider_side::Side;
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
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
}

/// The provider asked from here.
#[derive(Clone)]
pub struct ProviderLists {
    side: Arc<Side>,
    is_background: bool,
}

impl ProviderLists {
    /// In the background's line: whoever watches or browses goes first.
    pub fn in_background(side: Arc<Side>) -> ProviderLists {
        ProviderLists {
            side,
            is_background: true,
        }
    }

    /// For a list somebody waits for: not behind a warm-up of hours.
    pub fn for_a_person(side: Arc<Side>) -> ProviderLists {
        ProviderLists {
            side,
            is_background: false,
        }
    }
}

impl ListSource for ProviderLists {
    async fn ask(&self, op: &'static str, args: Value) -> Reply {
        let asked = json!({ "op": op, "args": args, "background": self.is_background });
        read(self.side.answer(&asked).await)
    }

    fn slot(&self) -> u64 {
        self.side.slot().unwrap_or(NO_SLOT)
    }
}

/// The text of `Side::answer`.
fn read(text: String) -> Reply {
    if text.starts_with("{\"failed\":") {
        let said: Value = serde_json::from_str(&text).unwrap_or_default();
        if said["paused"] == true {
            return Reply::Paused;
        }
        let status = said["failed"].as_u64();
        return Reply::Failed(status.and_then(|status| u16::try_from(status).ok()));
    }
    match provider_door::read(text) {
        Answer::Ok(given) => Reply::Ok(given),
        Answer::Down => Reply::Down,
        Answer::Failed(status) => Reply::Failed(status),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn told(text: &str) -> String {
        match read(text.into()) {
            Reply::Ok(given) => format!("ok {} of {:?}", &*given, given.slot),
            Reply::Down => "down".into(),
            Reply::Failed(status) => format!("failed {status:?}"),
            Reply::Paused => "paused".into(),
        }
    }

    /// As `Side::answer` writes them; whatever else comes is no answer.
    #[test]
    fn every_answer_of_the_side_is_told_apart() {
        for (text, want) in [
            (r#"{"ok":{"js":[]},"slot":3}"#, r#"ok {"js":[]} of Some(3)"#),
            (r#"{"ok":null,"slot":0}"#, "ok null of Some(0)"),
            (r#"{"down":true}"#, "down"),
            (r#"{"failed":404,"paused":false}"#, "failed Some(404)"),
            (r#"{"failed":null,"paused":false}"#, "failed None"),
            (r#"{"failed":null,"paused":true}"#, "paused"),
            (r#"{"paused":true}"#, "failed None"),
            (r#"{"failed":99999,"paused":false}"#, "failed None"),
            ("", "failed None"),
        ] {
            assert_eq!(told(text), want, "{text}");
        }
    }
}
