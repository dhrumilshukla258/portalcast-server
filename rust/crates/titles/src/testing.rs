//! What the tests of several areas share, also those of other crates. Only for tests: the feature `testing`.

use crate::enrich_run::Run;
use crate::enrich_sources::{Got, Take, Web};
use crate::list_source::Pace;
use crate::title_clean::Rules;
use crate::tmdb_http::Said;
use portalcast_base::testing::fill;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// The recorded cases of the library's pure parts (rust/tests/cases/library-scan.json), by name.
pub fn recorded(part: &str) -> Vec<Value> {
    let file = portalcast_base::testing::cases().join("library-scan.json");
    let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let cases = all["pure"][part].as_array().unwrap().clone();
    assert!(!cases.is_empty(), "{part}");
    cases
}

// ── what the repair and enrichment tests stand on ──────────────────────────────

pub const NOW: u64 = 1_798_000_000_000;

pub fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

/// TMDB of a test: what was recorded for a question, else `other`; with neither it is a question Node
/// did not ask.
pub struct Stand {
    pub now: AtomicU64,
    pub begun: u64,
    pub answers: Mutex<HashMap<String, VecDeque<Value>>>,
    pub other: Option<Value>,
    pub asked: Mutex<Vec<(u64, String)>>,
    /// The pauses Node does not make.
    pub rested: Mutex<Vec<u64>>,
}

pub fn away() -> Value {
    json!({ "away": true })
}

/// The question for a film by its id (enrich_run.rs `by_id`), and for a title by its name.
pub fn film(id: i64) -> String {
    format!(
        "/movie/{id}?append_to_response=credits,videos,keywords,images,external_ids,release_dates&include_image_language=null,en"
    )
}

impl Stand {
    pub fn new(now: u64, asks: &[Value], other: Option<Value>) -> Stand {
        let mut answers: HashMap<String, VecDeque<Value>> = HashMap::new();
        for a in asks {
            let question = a["ask"].as_str().unwrap().to_string();
            answers.entry(question).or_default().push_back(a.clone());
        }
        Stand {
            now: now.into(),
            begun: now,
            answers: answers.into(),
            other,
            asked: Mutex::default(),
            rested: Mutex::default(),
        }
    }

    pub fn asked(&self) -> Vec<String> {
        let asked = held(&self.asked);
        asked.iter().map(|(_, question)| question.clone()).collect()
    }
}

impl Pace for Stand {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    async fn wait(&self, ms: u64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }

    async fn rest(&self, ms: u64) {
        held(&self.rested).push(ms);
    }
}

impl Web for Stand {
    async fn tmdb(&self, path: &str) -> Said {
        let at = self.now_ms() - self.begun;
        held(&self.asked).push((at, path.to_string()));
        let recorded = held(&self.answers)
            .get_mut(path)
            .and_then(VecDeque::pop_front);
        let answer = recorded.or_else(|| self.other.clone());
        let answer = answer.unwrap_or_else(|| panic!("Node did not ask {path}"));
        match answer.get("json") {
            Some(json) => Said::Json(json.clone()),
            None if answer["status"] == 404 => Said::Missing,
            None => Said::NoAnswer,
        }
    }

    fn omdb_keys(&self) -> usize {
        0
    }

    async fn omdb(&self, _: usize, _: &str) -> Got {
        unreachable!("no repair asks OMDb")
    }

    async fn tvmaze(&self, _: &str) -> Got {
        unreachable!("no repair asks TVmaze")
    }

    async fn ratings_file(&self, _: Take<'_>) -> Result<(), String> {
        unreachable!("no repair reads the ratings file")
    }
}

pub fn database(tables: &Value) -> Mutex<Connection> {
    let conn = Connection::open_in_memory().unwrap();
    assert!(portalcast_base::schema::prepare(&conn).failures.is_empty());
    fill(&conn, tables);
    conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    Mutex::new(conn)
}

pub const BEFORE: &str = "2026-12-01 08:00:00.000 +00:00";

pub fn title(id: &str, more: Value) -> Value {
    let kind = id.split('_').next().unwrap();
    let mut row = json!({
        "id": id, "type": kind, "name": id, "year": "2019", "source": "none", "groupKey": format!("g:{id}"),
        "trimmedName": id, "portalCategoryId": "1", "isRepresentative": 1,
        "enrichedAt": BEFORE, "createdAt": BEFORE, "updatedAt": BEFORE,
    });
    let more = more.as_object().unwrap().clone();
    row.as_object_mut().unwrap().extend(more);
    row
}

pub fn run<'a>(web: &'a Stand, db: &'a Mutex<Connection>, rules: &'a Rules) -> Run<'a, Stand> {
    Run {
        web,
        db,
        rules,
        imdb: None,
        is_tvmaze_on: false,
        omdb_a_key: 0,
    }
}
