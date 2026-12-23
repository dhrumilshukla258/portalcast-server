//! The provider asked from here: what the work on its lists (net's list_source.rs, with the traits and the three
//! answers) asks through.

#![allow(dead_code)] // wired by the lead

use crate::list_source::{ListSource, NO_SLOT, Reply};
use crate::provider_door::{self, Answer};
use crate::provider_side::Side;
use serde_json::{Value, json};
use std::sync::Arc;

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
