//! How often each route answered here is answered, how long it takes, and how often and why it is
//! left to Node (docs/rust-node-light-plan.md section 5): what decides when Node may let go of
//! the catalog. One log line an hour and at stop:
//! `{"event":"routes","minutes":60,"routes":{"movies all":{"answered":812,"avg_ms":4,"max_ms":31,
//! "left":3,"why":{"non_ascii":3}}}}`. Only fixed names: never an id, a query or a search.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

thread_local! {
    /// Why the answer being made on this thread is left to Node.
    static WHY: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Leaves the request to Node, for this reason (the first one given counts).
pub fn why<T>(reason: &'static str) -> Option<T> {
    WHY.with(|w| {
        if w.get().is_none() {
            w.set(Some(reason));
        }
    });
    None
}

/// Runs `make` and gives what it made with the reason it left, if it left.
pub fn watched<T>(make: impl FnOnce() -> Option<T>) -> (Option<T>, &'static str) {
    WHY.with(|w| w.set(None));
    let made = make();
    let reason = WHY.with(|w| w.take()).unwrap_or("odd_value");
    (made, reason)
}

#[derive(Default)]
struct Count {
    answered: u64,
    total_ms: u64,
    max_ms: u64,
    left: u64,
    why: BTreeMap<&'static str, u64>,
}

pub struct Counts(Mutex<(Instant, BTreeMap<&'static str, Count>)>);

impl Default for Counts {
    fn default() -> Self {
        Counts(Mutex::new((Instant::now(), BTreeMap::new())))
    }
}

impl Counts {
    fn on(&self, route: &'static str, f: impl FnOnce(&mut Count)) {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        f(held.1.entry(route).or_default());
    }

    pub fn answered(&self, route: &'static str, ms: u128) {
        let ms = u64::try_from(ms).unwrap_or(u64::MAX);
        self.on(route, |c| {
            c.answered += 1;
            c.total_ms = c.total_ms.saturating_add(ms);
            c.max_ms = c.max_ms.max(ms);
        });
    }

    pub fn left(&self, route: &'static str, reason: &'static str) {
        self.on(route, |c| {
            c.left += 1;
            *c.why.entry(reason).or_default() += 1;
        });
    }

    /// The counts since the last call, for the log; None when nothing was asked.
    pub fn take(&self) -> Option<serde_json::Value> {
        let (since, counts) = {
            let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *held, (Instant::now(), BTreeMap::new()))
        };
        if counts.is_empty() {
            return None;
        }
        let routes: serde_json::Map<String, serde_json::Value> = counts
            .into_iter()
            .map(|(route, c)| {
                let mut o = serde_json::json!({ "answered": c.answered, "left": c.left });
                if let Some(avg) = c.total_ms.checked_div(c.answered) {
                    o["avg_ms"] = avg.into();
                    o["max_ms"] = c.max_ms.into();
                }
                if !c.why.is_empty() {
                    o["why"] = serde_json::json!(c.why);
                }
                (route.to_string(), o)
            })
            .collect();
        Some(serde_json::json!({
            "event": "routes",
            "minutes": since.elapsed().as_secs() / 60,
            "routes": routes,
        }))
    }
}

/// The catalog and viewer routes, by name; None for any other path. What a movies or series
/// request asks is told apart by its query (a title's seasons and files are Node's).
pub fn route(path: &str, query: Option<&str>) -> Option<&'static str> {
    let list = |all, search, category, title| {
        let query = query.unwrap_or("");
        let value = |key: &str| {
            query
                .split('&')
                .find_map(|p| p.strip_prefix(key)?.strip_prefix('='))
                .unwrap_or("")
        };
        if !matches!(value("movieId"), "" | "0") {
            title
        } else if !value("search").is_empty() {
            search
        } else if matches!(value("category"), "*" | "%2A" | "%2a") {
            all
        } else {
            category
        }
    };
    Some(match path {
        "/api/v2/movies" => list(
            "movies all",
            "movies search",
            "movies category",
            "movies title",
        ),
        "/api/v2/series" => list(
            "series all",
            "series search",
            "series category",
            "series title",
        ),
        "/api/v2/movie-groups" | "/api/v2/series-groups" | "/api/v2/groups" => "groups",
        "/api/v2/home" => "home",
        "/api/v2/discover/facets" => "facets",
        "/api/v2/discover/browse" => "browse",
        "/api/v2/discover/rows" => "rows",
        "/api/v2/discover/similar" => "similar",
        "/api/v2/discover/variants" => "variants",
        "/api/v2/discover/recommendations" => "recommendations",
        "/api/v2/discover/details" => "details",
        "/api/v2/people" => "people",
        "/api/v2/search/people" => "people search",
        "/api/user/progress" => "progress",
        "/api/user/watched" => "watched",
        "/api/user/hidden/cards" => "not interested",
        _ if path.starts_with("/api/v2/people/") => "person",
        _ if path.starts_with("/api/user/list") => "my list",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_named_without_what_they_ask() {
        let of = |q| route("/api/v2/movies", Some(q));
        assert_eq!(of("category=*&page=2"), Some("movies all"));
        assert_eq!(of("category=*&search=secret"), Some("movies search"));
        assert_eq!(of("category=10&movieId=0"), Some("movies category"));
        assert_eq!(of("category=*&movieId=55"), Some("movies title"));
        assert_eq!(route("/api/v2/people/55", None), Some("person"));
        assert_eq!(route("/api/auth/login", None), None);
    }

    #[test]
    fn counts_are_given_once_with_their_reasons() {
        let counts = Counts::default();
        assert_eq!(counts.take(), None);
        counts.answered("home", 4);
        counts.answered("home", 8);
        let (made, reason) = watched(|| why::<()>("not_ready").or_else(|| why("other")));
        assert_eq!((made, reason), (None, "not_ready"));
        counts.left("home", reason);
        counts.left("home", watched(|| None::<()>).1);
        let got = counts.take().unwrap();
        assert_eq!(
            got["routes"]["home"],
            serde_json::json!({"answered": 2, "left": 2, "avg_ms": 6, "max_ms": 8, "why": {"not_ready": 1, "odd_value": 1}})
        );
        assert_eq!(counts.take(), None);
    }
}
