//! What Rust asks of the provider goes through Node (src/infra/providerDoor.ts): the portal's
//! session, its pace, the circuit breaker, kept answers and the sharing of equal requests at the same
//! moment stay there, so the portal sees one client that asks as often as before.
//!
//! - **Every call may be a request to the portal**, and portals allow few. Ask once per need, and
//!   settle first whether the request is one for Node: after an answer, a failed one too, leaving it to
//!   Node asks the portal again.
//! - What an answer holds is the provider's own: addresses with a session or the account in them. It
//!   never goes to an app unsealed (sealed_cmd.rs), nor in a log or an error text. `Answer` has no
//!   Debug for that reason.
//! - Nothing is kept here.
//!
//! The arguments, as JSON; one left out is `undefined` in Node:
//!
//! | Op | args |
//! |---|---|
//! | `Movies`, `Series` | those of getMovies and getSeries (src/providers/Provider.ts), with this server's ids: `{category, page, movieId?, seasonId?, episodeId?, search?, sort?}` |
//! | `MovieLink`, `SeriesLink` | `{series, id, download?, cmd?}`. `id` may be the text of a query: Node makes the number of it as its own route does. `cmd` is the opened command (sealed_cmd.rs) |
//! | `Expiry` | `{}` |
//! | `TmdbSeason` | `{tmdbId, season}`: whoever keeps the titles (title_side.rs, else Node) asks TMDB and keeps the answer (`tmdb_tv_season_*` in xtream_cache). Look there first |
//! | `TmdbSeasonCount` | `{tmdbId}`: how many seasons TMDB lists, `null` for unknown; remembered for a day by the same one |

use serde_json::{Value, json};
use std::future::Future;
use std::time::Duration;

pub const PATH: &str = "/__front/provider";
/// Node is the side that gives up: the setting providerTimeoutMs (120 s, up to 600 s) for each try, and
/// there can be several. This only ends a call Node has forgotten.
const LIMIT: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Movies,
    Series,
    MovieLink,
    SeriesLink,
    Expiry,
    TmdbSeason,
    TmdbSeasonCount,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Movies => "movies",
            Op::Series => "series",
            Op::MovieLink => "movie_link",
            Op::SeriesLink => "series_link",
            Op::Expiry => "expiry",
            Op::TmdbSeason => "tmdb_season",
            Op::TmdbSeasonCount => "tmdb_season_count",
        }
    }
}

/// What the provider's client in Node gave, as JSON.stringify writes it: the fields in their order, the
/// numbers in their form (js_json.rs `JsObject` reads it). `null` for nothing. Reads as its text.
pub struct Given {
    pub json: String,
    /// The id range of the profile that provider is for (profileIds.ts): the profile may have been
    /// switched since the question was thought of. None: Node did not say.
    pub slot: Option<i64>,
}

impl std::ops::Deref for Given {
    type Target = str;
    fn deref(&self) -> &str {
        &self.json
    }
}

pub enum Answer {
    Ok(Given),
    /// The provider cannot be reached (streaming/providerDown.ts isProviderDown).
    Down,
    /// It failed another way; the HTTP status when there was one. Also when Node did not answer.
    #[allow(dead_code)] // the status; nothing asks for it yet, Node logs it
    Failed(Option<u16>),
}

pub trait ProviderDoor {
    fn ask_provider(&self, op: Op, args: Value) -> impl Future<Output = Answer> + Send;
}

/// A call to Node whose answer is given as it came: a parsed `Value` would lose the order of the
/// fields.
pub trait AskText: Send + Sync {
    /// Posts `message` to `path` and gives the text of Node's 200; an error after `limit`, or for
    /// any other status. Never sent twice.
    fn ask_text(
        &self,
        path: &'static str,
        message: Value,
        limit: Duration,
    ) -> impl Future<Output = Result<String, String>> + Send;
}

/// The door over the front door's calls to Node.
#[derive(Clone)]
pub struct Door<C>(pub C);

impl<C: AskText> ProviderDoor for Door<C> {
    async fn ask_provider(&self, op: Op, args: Value) -> Answer {
        let message = json!({ "op": op.as_str(), "args": args });
        match self.0.ask_text(PATH, message, LIMIT).await {
            Ok(text) => read(text),
            Err(_) => Answer::Failed(None),
        }
    }
}

/// `{"ok":…,"slot":0}`, `{"down":true}` or `{"failed":404}`, exactly as providerDoor.ts writes them.
pub fn read(mut text: String) -> Answer {
    const OK: &str = "{\"ok\":";
    if text.starts_with(OK) && text.len() > OK.len() + 1 && text.ends_with('}') {
        text.pop();
        text.drain(..OK.len());
        // The last field; inside a text its quotes would be escaped.
        const SLOT: &str = ",\"slot\":";
        let slot = text.rfind(SLOT).and_then(|at| {
            let slot = text[at + SLOT.len()..].parse().ok()?;
            text.truncate(at);
            Some(slot)
        });
        return Answer::Ok(Given { json: text, slot });
    }
    if text == "{\"down\":true}" {
        return Answer::Down;
    }
    let status = text.strip_prefix("{\"failed\":");
    let status = status.and_then(|rest| rest.strip_suffix('}')?.parse().ok());
    Answer::Failed(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn told(answer: Answer) -> String {
        match answer {
            Answer::Ok(given) => match given.slot {
                Some(slot) => format!("ok {} of {slot}", &*given),
                None => format!("ok {}", &*given),
            },
            Answer::Down => "down".into(),
            Answer::Failed(status) => format!("failed {status:?}"),
        }
    }

    #[test]
    fn answers_are_read_as_node_writes_them() {
        for (text, want) in [
            (r#"{"ok":{"b":1.50,"a":[1]}}"#, r#"ok {"b":1.50,"a":[1]}"#),
            (r#"{"ok":null}"#, "ok null"),
            (r#"{"ok":null,"slot":0}"#, "ok null of 0"),
            (
                r#"{"ok":{"slot":7,"a":",\"slot\":3"},"slot":31}"#,
                r#"ok {"slot":7,"a":",\"slot\":3"} of 31"#,
            ),
            (r#"{"ok":{"a":1,"slot":7}}"#, r#"ok {"a":1,"slot":7}"#),
            (r#"{"ok":"}"}"#, r#"ok "}""#),
            (r#"{"down":true}"#, "down"),
            (r#"{"failed":404}"#, "failed Some(404)"),
            (r#"{"failed":null}"#, "failed None"),
            (r#"{"ok":}"#, "failed None"),
            ("{\"ok\":", "failed None"),
            ("", "failed None"),
            ("<html>", "failed None"),
        ] {
            assert_eq!(told(read(text.into())), want, "{text}");
        }
    }

    struct Calls(Mutex<Vec<String>>, Result<String, String>);

    impl AskText for Calls {
        async fn ask_text(
            &self,
            path: &'static str,
            message: Value,
            limit: Duration,
        ) -> Result<String, String> {
            let call = format!("{path} {message} {}", limit.as_secs());
            self.0.lock().unwrap().push(call);
            self.1.clone()
        }
    }

    #[tokio::test]
    async fn one_question_is_one_call() {
        let door = Door(Calls(Mutex::default(), Ok(r#"{"ok":{"js":[]}}"#.into())));
        let args = json!({ "id": "7", "series": "" });
        let answer = door.ask_provider(Op::MovieLink, args).await;
        assert_eq!(told(answer), r#"ok {"js":[]}"#);
        let asked = door.0.0.lock().unwrap().clone();
        let want = r#"/__front/provider {"args":{"id":"7","series":""},"op":"movie_link"} 3600"#;
        assert_eq!(asked, [want]);

        let door = Door(Calls(Mutex::default(), Err("no answer in time".into())));
        let answer = door.ask_provider(Op::Expiry, json!({})).await;
        assert_eq!(told(answer), "failed None");
        assert_eq!(door.0.0.lock().unwrap().len(), 1);
    }
}
