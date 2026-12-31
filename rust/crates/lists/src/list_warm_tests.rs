//! list_warm.rs against rust/tests/cases/list-warm.json (gen-list-warm.ts), and against a made-up provider that
//! fails in every way. The stand-ins here are list_catchup_tests.rs's too.

use super::*;
use crate::list_catchup::{Gone, catch_up, clean_genres, sweep};
use crate::list_store::write;
use crate::provider_door::Given;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub(crate) const START: u64 = 1_800_000_000_000;
pub(crate) const HOUR: u64 = 3_600_000;

/// What a question is answered with.
#[derive(Clone, Debug)]
pub(crate) enum Say {
    Ok(String),
    Down,
    Failed(Option<u16>),
    Paused,
}

/// (when, op, args)
pub(crate) type Asked = (u64, String, Value);
type Answers = Box<dyn FnMut(usize, &str, &Value) -> Say + Send>;

/// A provider and a clock that moves only by the waits.
pub(crate) struct World {
    pub(crate) db: PathBuf,
    pub(crate) now: AtomicU64,
    pub(crate) slot: AtomicU64,
    answers: Mutex<Answers>,
    pub(crate) asked: Mutex<Vec<Asked>>,
    locks: CategoryLocks,
    pub(crate) turns: Turns,
    zone: Zone,
}

impl ListSource for World {
    async fn ask(&self, op: &'static str, args: Value) -> Reply {
        let slot = self.slot.load(Ordering::SeqCst);
        let nth = {
            let mut asked = locked(&self.asked);
            asked.push((
                self.now.load(Ordering::SeqCst),
                op.to_string(),
                args.clone(),
            ));
            asked.len() - 1
        };
        // Whoever else is running gets a turn, as with a real provider.
        tokio::task::yield_now().await;
        let said = {
            let mut answers = locked(&self.answers);
            (*answers)(nth, op, &args)
        };
        match said {
            Say::Ok(json) => Reply::Ok(Given {
                json,
                slot: i64::try_from(slot).ok(),
            }),
            Say::Down => Reply::Down,
            Say::Failed(status) => Reply::Failed(status),
            Say::Paused => Reply::Paused,
        }
    }

    fn slot(&self) -> u64 {
        self.slot.load(Ordering::SeqCst)
    }
}

impl Pace for World {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    async fn wait(&self, ms: u64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
        tokio::task::yield_now().await;
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(folder) = self.db.parent() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

impl World {
    pub(crate) fn new() -> World {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::SeqCst);
        let folder = format!("pc-lists-{}-{n}", std::process::id());
        let folder = crate::db::test_folder().join(folder);
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let db = folder.join("test.db");
        let conn = crate::db::for_tests(&db);
        // As schema.rs: who reads keeps nobody from writing.
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        World {
            db,
            now: AtomicU64::new(START),
            slot: AtomicU64::new(0),
            answers: Mutex::new(Box::new(|_, _, _| Say::Down)),
            asked: Mutex::default(),
            locks: CategoryLocks::default(),
            turns: Turns::default(),
            zone: Zone::from_changes(19_800, &[]),
        }
    }

    pub(crate) fn ctx(&self) -> Ctx<'_, World, World> {
        Ctx {
            source: self,
            pace: self,
            db: &self.db,
            locks: &self.locks,
            turns: &self.turns,
            series_flag: "is_series",
            icon_base: "http://portal.invalid:8080",
            zone: Some(&self.zone),
        }
    }

    pub(crate) fn conn(&self) -> Connection {
        crate::db::for_tests(&self.db)
    }

    /// From here on; the questions are counted from 0 again.
    pub(crate) fn answer(&self, answers: impl FnMut(usize, &str, &Value) -> Say + Send + 'static) {
        *locked(&self.answers) = Box::new(answers);
        locked(&self.asked).clear();
    }

    pub(crate) fn genre(&self, kind: Kind, id: &str) {
        let genre = Genre {
            id: id.into(),
            title: format!("Group {id}").into(),
            number: 1.into(),
            alias: Value::Null,
            censored: 0.into(),
            kind: kind.genre().into(),
            profile_id: Some(1),
            created_at: None,
            updated_at: None,
        };
        upsert_genre(&self.conn(), kind.genre(), &genre, START).unwrap();
    }

    pub(crate) fn is_shown(&self, kind: Kind, id: &str) -> bool {
        let all = genres(&self.conn(), kind.genre(), None).unwrap();
        all.iter().any(|genre| genre.id == id)
    }

    pub(crate) fn store(&self, key: &str, value: &Value) {
        write(&self.conn(), key, &value.to_string(), START).unwrap();
    }

    /// A stored list of these titles.
    pub(crate) fn list(&self, kind: Kind, category: &str, ids: impl IntoIterator<Item = i64>) {
        let rows: Vec<String> = ids
            .into_iter()
            .enumerate()
            .map(|(i, id)| format!(r#"{{"num":{},"{}":{id},"name":"T{id}"}}"#, i + 1, kind.id()))
            .collect();
        let text = format!("[{}]", rows.join(","));
        write(&self.conn(), &kind.key(category), &text, START).unwrap();
    }

    /// None: there is no such list.
    pub(crate) fn ids(&self, kind: Kind, category: &str) -> Option<Vec<i64>> {
        let list = stored(&self.conn(), &kind.key(category)).unwrap()?;
        Some(list.ids(kind).map(|id| id.unwrap_or(-1)).collect())
    }

    pub(crate) fn text(&self, key: &str) -> Option<String> {
        read(&self.conn(), key).unwrap().map(|held| held.json)
    }

    /// `movies 10 p2`
    pub(crate) fn questions(&self) -> Vec<String> {
        let asked = locked(&self.asked);
        let said = asked.iter().map(|(_, op, args)| {
            let category = args["category"].as_str().unwrap_or_default();
            format!("{op} {category} p{}", args["page"])
        });
        said.collect()
    }
}

pub(crate) fn film(id: i64) -> Value {
    json!({ "id": id.to_string(), "name": format!("T{id}"), "is_series": 0 })
}

pub(crate) fn show(id: i64) -> Value {
    json!({ "id": id.to_string(), "name": format!("T{id}"), "is_series": 1 })
}

/// A category's pages under `op category`; the total is the number of entries.
pub(crate) type Shelf = (&'static str, Vec<Vec<Value>>);

pub(crate) fn page_of(shelves: &[Shelf], op: &str, args: &Value) -> Say {
    let mut name = format!("{op} {}", args["category"].as_str().unwrap_or_default());
    for part in ["movieId", "seasonId"] {
        if let Some(id) = args.get(part) {
            name = format!("{name} {id}");
        }
    }
    let pages = shelves.iter().find(|(key, _)| *key == name);
    let pages = pages.map(|(_, pages)| pages.as_slice()).unwrap_or_default();
    let page = args["page"].as_u64().unwrap() as usize;
    let total: usize = pages.iter().map(Vec::len).sum();
    let data = pages.get(page - 1).cloned().unwrap_or_default();
    Say::Ok(json!({ "js": { "total_items": total, "data": data } }).to_string())
}

/// Everything that is no good answer; the last repeats the first page.
pub(crate) fn bad_answers() -> Vec<Say> {
    let texts = [
        "null",
        "\"<html>busy</html>\"",
        "{\"js\":false}",
        "{\"js\":{\"data\":false}}",
        "{\"js\":{\"data\":{\"error\":1}}}",
        "{\"js\":{\"total_items\":0,\"data\":[]}}",
        "{\"js\":{\"data\":[null]}}",
        "again",
    ];
    let texts = texts.into_iter().map(|text| Say::Ok(text.into()));
    let mut all = vec![
        Say::Down,
        Say::Failed(None),
        Say::Failed(Some(404)),
        Say::Paused,
    ];
    all.extend(texts);
    all
}

/// The good answers of `shelves`, but `bad` to the question `nth`.
pub(crate) fn but_for(
    shelves: Vec<Shelf>,
    nth: usize,
    bad: Say,
) -> impl FnMut(usize, &str, &Value) -> Say + Send + 'static {
    move |n, op, args| {
        if n != nth {
            return page_of(&shelves, op, args);
        }
        match &bad {
            Say::Ok(text) if text == "again" => {
                let mut first = args.clone();
                first["page"] = 1.into();
                page_of(&shelves, op, &first)
            }
            bad => bad.clone(),
        }
    }
}

// ---- the recorded cases ----

/// Notes what it is told of.
#[derive(Default)]
pub(crate) struct Told(pub(crate) Mutex<Vec<String>>);

impl Gone for Told {
    async fn gone(&self, id: String, category: String) -> Result<(), String> {
        locked(&self.0).push(format!("{id} of {category}"));
        Ok(())
    }
}

fn recorded() -> Value {
    let dir = portalcast_base::testing::cases();
    let text = std::fs::read_to_string(dir.join("list-warm.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn table(c: &Connection, sql: &str) -> Value {
    let mut statement = c.prepare(sql).unwrap();
    let names: Vec<String> = statement.column_names().map(|n| n.to_string()).collect();
    let mut rows = statement.query([]).unwrap();
    let mut out = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        let mut fields = serde_json::Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get(i).unwrap() {
                rusqlite::types::Value::Null => Value::Null,
                rusqlite::types::Value::Integer(n) => n.into(),
                rusqlite::types::Value::Real(n) => n.into(),
                rusqlite::types::Value::Text(text) => text.into(),
                rusqlite::types::Value::Blob(_) => "bytes".into(),
            };
            fields.insert(name.clone(), value);
        }
        out.push(Value::Object(fields));
    }
    out.into()
}

fn rows(world: &World) -> Value {
    let c = world.conn();
    let keys = table(&c, "SELECT key, expiresAt FROM xtream_cache ORDER BY key");
    let lists = keys.as_array().unwrap().iter().map(|row| {
        let text = world.text(row["key"].as_str().unwrap());
        json!([row["key"], text, row["expiresAt"]])
    });
    let cursor = "SELECT value FROM system_config WHERE key = 'content_sweep_cursor'";
    json!({
        "genres": table(&c, "SELECT * FROM genres ORDER BY id"),
        "episodes": table(&c, "SELECT * FROM episode_index ORDER BY episodeId"),
        "lists": lists.collect::<Vec<Value>>(),
        "cursor": table(&c, cursor)[0]["value"],
    })
}

fn fill_tables(world: &World, before: &Value) {
    let c = world.conn();
    for genre in before["genres"].as_array().unwrap() {
        let text = |name: &str| genre[name].as_str().map(String::from);
        c.execute(
            "INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                text("id"),
                text("title"),
                genre["number"].as_i64(),
                text("alias"),
                genre["censored"].as_i64(),
                text("type"),
                genre["profileId"].as_i64(),
                text("createdAt"),
                text("updatedAt")
            ],
        )
        .unwrap();
    }
    for list in before["lists"].as_array().unwrap() {
        let text = |i: usize| list[i].as_str().unwrap();
        write(&c, text(0), text(1), START).unwrap();
        c.execute(
            "UPDATE xtream_cache SET expiresAt = ?2 WHERE key = ?1",
            [text(0), text(2)],
        )
        .unwrap();
    }
}

fn answers_of(step: &Value) -> impl FnMut(usize, &str, &Value) -> Say + Send + 'static {
    let asks = step["asks"].as_array().unwrap().clone();
    move |n, _, _| {
        let Some(ask) = asks.get(n) else {
            return Say::Down;
        };
        if let Some(text) = ask["ok"].as_str() {
            return Say::Ok(text.into());
        }
        if ask["down"] == true {
            return Say::Down;
        }
        Say::Failed(ask["failed"].as_u64().map(|status| status as u16))
    }
}

#[tokio::test]
async fn asks_and_leaves_what_node_does() {
    let recording = recorded();
    let mut steps = 0;
    let mut questions = 0;
    for case in recording["cases"].as_array().unwrap() {
        if case.get("differs").is_some() {
            continue;
        }
        let world = World::new();
        world
            .slot
            .store(case["slot"].as_u64().unwrap(), Ordering::SeqCst);
        fill_tables(&world, &case["before"]);
        for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let name = format!("{} / step {i}: {}", case["name"], step["run"]);
            let begun = step["begun"].as_u64().unwrap();
            world.now.store(begun, Ordering::SeqCst);
            world.answer(answers_of(step));
            let x = world.ctx();
            match step["run"].as_str().unwrap() {
                "films" => assert!(warm_films(&x).await.ran, "{name}"),
                "series" => assert!(warm_series(&x).await.ran, "{name}"),
                "info" => {
                    warm_info(&x).await;
                }
                "clean" => {
                    clean_genres(&mut world.conn(), world.slot()).unwrap();
                }
                "sweep" => assert!(sweep(&x, &Told::default()).await.is_some(), "{name}"),
                "catch_up" => {
                    let only = step["only"].as_array();
                    let only = only.map(|only| {
                        let ids = only.iter().map(|id| id.as_str().unwrap().to_string());
                        ids.collect::<Vec<String>>()
                    });
                    let told = Told::default();
                    let gap = step["gap"].as_u64().unwrap_or(0);
                    let ran = catch_up(&x, only.as_deref(), gap, &told).await;
                    assert!(ran.ran, "{name}");
                    assert_eq!(json!(*locked(&told.0)), step["gone"], "{name}");
                }
                "open" => {
                    let (series, id) = (step["series"] == true, step["id"].as_str().unwrap());
                    let got = category(&x, series, id).await;
                    let text = got.as_ref().ok().map(|listed| listed.json.to_string());
                    assert_eq!(json!(text), step["answered"], "{name}");
                    if got.is_ok_and(|listed| listed.is_stale) {
                        refresh(&x, series, id).await;
                    }
                }
                other => panic!("{other}"),
            }
            let asked: Vec<Value> = locked(&world.asked)
                .iter()
                .map(|(at, op, args)| json!([at - begun, op, args]))
                .collect();
            let want = step["asks"].as_array().unwrap().iter();
            let want: Vec<Value> = want.map(|a| json!([a["at"], a["op"], a["args"]])).collect();
            assert_eq!(asked, want, "{name}");
            let after = rows(&world);
            for part in ["genres", "episodes", "lists", "cursor"] {
                assert_eq!(after[part], step["after"][part], "{name}: {part}");
            }
            steps += 1;
            questions += asked.len();
        }
    }
    assert!(
        steps >= 30 && questions >= 130,
        "{steps} steps, {questions} questions"
    );
}

/// A recorded case where Rust differs, played to the end; gives Node's steps.
async fn a_case_that_differs(name: &str, mut after: impl FnMut(&World, usize)) -> Vec<Value> {
    let recording = recorded();
    let cases = recording["cases"].as_array().unwrap();
    let case = cases.iter().find(|case| case["name"] == name).unwrap();
    assert!(case["differs"].is_string());
    let world = World::new();
    fill_tables(&world, &case["before"]);
    let shelves: Vec<Value> = case["steps"].as_array().unwrap().clone();
    for (i, step) in shelves.iter().enumerate() {
        world
            .now
            .store(step["begun"].as_u64().unwrap(), Ordering::SeqCst);
        // Node may not have asked what Rust does: by the question, from this step on or before it.
        let known: Vec<Value> = shelves
            .iter()
            .skip(i)
            .chain(&shelves[..i])
            .cloned()
            .collect();
        world.answer(move |_, op, args| {
            let mut asks = known
                .iter()
                .flat_map(|step| step["asks"].as_array().unwrap());
            let same = asks.find(|ask| ask["op"] == op && ask["args"] == *args);
            match same.and_then(|ask| ask["ok"].as_str()) {
                Some(text) => Say::Ok(text.into()),
                None if op == "movies" && args["category"] == "12" && i >= 3 => {
                    let shelves = [("movies 12", vec![vec![film(7), film(5)], vec![film(6)]])];
                    page_of(&shelves, op, args)
                }
                None => Say::Down,
            }
        });
        let x = world.ctx();
        match step["run"].as_str().unwrap() {
            "films" => drop(warm_films(&x).await),
            "series" => drop(warm_series(&x).await),
            "catch_up" => drop(catch_up(&x, None, 0, &Told::default()).await),
            _ => {
                clean_genres(&mut world.conn(), 0).unwrap();
            }
        }
        after(&world, i);
    }
    shelves
}

fn nodes_list(step: &Value, key: &str) -> Option<usize> {
    let lists = step["after"]["lists"].as_array().unwrap();
    let list = lists.iter().find(|list| list[0] == key)?;
    let list: Value = serde_json::from_str(list[1].as_str().unwrap()).unwrap();
    Some(list.as_array().unwrap().len())
}

#[tokio::test]
async fn a_title_on_two_pages_is_stored_once() {
    let node = a_case_that_differs("the same title on two pages", |world, i| {
        assert_eq!(world.ids(Kind::Films, "10"), Some(vec![1, 2, 3, 4]));
        // The total still says five: it is looked for, on every page.
        assert_eq!(world.questions().len(), 3, "{i}");
    });
    assert_eq!(nodes_list(&node.await[1], "vod_streams_10"), Some(5));
}

#[tokio::test]
async fn films_and_series_with_the_same_number_are_apart() {
    let name = "a category of films and one of series with the same number";
    let node = a_case_that_differs(name, |world, i| {
        assert!(world.is_shown(Kind::Films, "12") && world.is_shown(Kind::Shows, "12"));
        let films = (i >= 3).then(|| vec![7, 5, 6]);
        assert_eq!(world.ids(Kind::Films, "12"), films, "{i}");
        let shows = (i >= 1).then(|| vec![5, 6]);
        assert_eq!(world.ids(Kind::Shows, "12"), shows, "{i}");
        if i == 6 {
            assert_eq!(world.questions(), ["movies 12 p1"]);
        }
    });
    assert_eq!(nodes_list(&node.await[6], "vod_streams_12"), None);
}

/// Films only, where series have categories of their own: they are not searched for series.
/// The warm-up and the comparison write a list in their turn, and hide nothing before it; a category that
/// somebody opens does not wait.
#[tokio::test]
async fn lists_are_written_in_their_turn() {
    struct Hides(AtomicUsize);
    impl Gone for Hides {
        async fn gone(&self, _id: String, _category: String) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.genre(Kind::Films, "20");
    world.list(Kind::Films, "10", [1]);
    world.store("portal_series_source", &json!("native"));
    let shelves = |films: Vec<Value>| {
        vec![
            ("movies 10", vec![films]),
            ("movies 20", vec![vec![film(7)]]),
        ]
    };
    let two = shelves(vec![film(2), film(1)]);
    world.answer(move |_, op, args| page_of(&two, op, args));
    let films = || world.ids(Kind::Films, "10").unwrap();
    let ctx = world.ctx();
    let opens = async { drop(category(&ctx, false, "20").await.unwrap()) };
    let written = || films() == [2, 1];
    heavy_turn::waits_its_turn(warm_films(&ctx), written, opens).await;

    let one = shelves(vec![film(1)]);
    world.answer(move |_, op, args| page_of(&one, op, args));
    let hides = Hides(AtomicUsize::new(0));
    let opens = async { drop(category(&ctx, false, "10").await.unwrap()) };
    let has_begun = || hides.0.load(Ordering::SeqCst) > 0 || films() == [1];
    heavy_turn::waits_its_turn(catch_up(&ctx, None, 0, &hides), has_begun, opens).await;
    assert_eq!((hides.0.load(Ordering::SeqCst), films()), (1, vec![1]));
}

#[tokio::test]
async fn no_search_for_series_where_they_are_apart() {
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.list(Kind::Films, "10", [1]);
    world.store("portal_series_source", &json!("native"));
    world.answer(|_, op, args| page_of(&[("movies 10", vec![vec![film(1)]])], op, args));
    warm_films(&world.ctx()).await;
    assert_eq!(world.questions(), ["movies 10 p1"]);
    assert_eq!(world.ids(Kind::Shows, "10"), None);
}

// ---- answers that are none ----

fn a_mixed_portal() -> Vec<Shelf> {
    vec![
        (
            "movies 10",
            vec![
                vec![film(5), show(6)],
                vec![film(1), show(3)],
                vec![film(2)],
            ],
        ),
        ("movies 20", vec![vec![film(21)], vec![film(22)]]),
        ("movies 30", vec![vec![show(31)]]),
    ]
}

fn a_warm_world() -> World {
    let world = World::new();
    for id in ["10", "20", "30"] {
        world.genre(Kind::Films, id);
    }
    world.genre(Kind::Shows, "10");
    world.genre(Kind::Shows, "30");
    world.list(Kind::Films, "10", [1, 2]);
    world.list(Kind::Shows, "10", [3]);
    world.list(Kind::Films, "20", [22]);
    world.list(Kind::Shows, "30", [31]);
    world
}

/// Whatever is wrong with whichever answer: every title stays, its category stays among the films or series,
/// and the next good day brings what was missed.
#[tokio::test]
async fn no_bad_answer_costs_a_title() {
    let mut worlds = 0;
    for bad in bad_answers() {
        for nth in 0..12 {
            let world = a_warm_world();
            let what = format!("{bad:?} to question {nth}");
            world.answer(but_for(a_mixed_portal(), nth, bad.clone()));
            let x = world.ctx();
            warm_films(&x).await;
            warm_series(&x).await;
            let count = locked(&world.asked).len();
            clean_genres(&mut world.conn(), world.slot()).unwrap();
            let has = |kind: Kind, category: &str, id: i64| {
                world
                    .ids(kind, category)
                    .is_some_and(|ids| ids.contains(&id))
            };
            for (kind, category, id) in [
                (Kind::Films, "10", 1),
                (Kind::Films, "10", 2),
                (Kind::Shows, "10", 3),
                (Kind::Films, "20", 22),
                (Kind::Shows, "30", 31),
            ] {
                assert!(has(kind, category, id), "{what}: {id} of {category}");
                assert!(world.is_shown(kind, category), "{what}: {category}");
            }

            let shelves = a_mixed_portal();
            world.answer(move |_, op, args| page_of(&shelves, op, args));
            warm_films(&x).await;
            warm_series(&x).await;
            assert!(has(Kind::Films, "10", 5), "{what}");
            assert!(has(Kind::Shows, "10", 6), "{what}");
            assert!(has(Kind::Films, "20", 21), "{what}");
            worlds += 1;
            if nth >= count {
                break;
            }
        }
    }
    assert!(worlds > 60, "{worlds}");
}

/// No stored list, and a portal whose answers fail: nothing half read is stored after an error.
#[tokio::test]
async fn a_first_reading_that_breaks_off_stores_nothing() {
    for bad in [Say::Down, Say::Failed(Some(500)), Say::Paused] {
        let world = World::new();
        world.genre(Kind::Films, "20");
        world.answer(but_for(a_mixed_portal(), 1, bad));
        let ran = warm_films(&world.ctx()).await;
        assert!(ran.ran && ran.changed.is_empty());
        assert_eq!(world.ids(Kind::Films, "20"), None);
        assert_eq!(world.ids(Kind::Shows, "20"), None);
    }
}

/// Node stores "no series here" after it, and the clean-up takes the category off the series.
#[tokio::test]
async fn an_empty_answer_does_not_say_that_there_are_no_series() {
    for empty in [r#"{"js":{"total_items":0,"data":[]}}"#, "{\"js\":false}"] {
        let world = World::new();
        world.genre(Kind::Films, "10");
        world.genre(Kind::Shows, "10");
        world.list(Kind::Films, "10", [1]);
        world.answer(move |_, _, _| Say::Ok(empty.into()));
        warm_films(&world.ctx()).await;
        assert_eq!(world.questions().len(), 1);
        clean_genres(&mut world.conn(), world.slot()).unwrap();
        assert_eq!(world.ids(Kind::Shows, "10"), None);
        assert_eq!(world.ids(Kind::Films, "10"), Some(vec![1]));
        assert!(world.is_shown(Kind::Films, "10") && world.is_shown(Kind::Shows, "10"));
    }
    // Nothing stored and no list: not even that it was looked at.
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.answer(|_, _, _| Say::Ok("{\"js\":null}".into()));
    warm_films(&world.ctx()).await;
    assert_eq!(world.ids(Kind::Shows, "10"), None);
}

#[tokio::test]
async fn a_portal_that_ignores_the_page_is_asked_twice_not_for_ever() {
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.store("series_list_10", &json!([]));
    let same = |_: usize, _: &str, _: &Value| {
        Say::Ok(json!({ "js": { "total_items": 2, "data": [film(1), film(2)] } }).to_string())
    };
    world.answer(same);
    warm_films(&world.ctx()).await;
    assert_eq!(world.questions(), ["movies 10 p1", "movies 10 p2"]);
    assert_eq!(world.ids(Kind::Films, "10"), Some(vec![1, 2]));
    world.answer(same);
    let listed = category(&world.ctx(), true, "11").await.unwrap();
    assert_eq!((&*listed.json, world.questions().len()), ("[]", 2));
}

// ---- who else writes ----

#[tokio::test]
async fn a_switched_profile_writes_nothing() {
    for nth in 0..3 {
        let world = Arc::new(a_warm_world());
        let before = rows(&world);
        let shelves = a_mixed_portal();
        let other = Arc::downgrade(&world);
        // While this question is under way.
        world.answer(move |n, op, args| {
            if n == nth {
                let world = other.upgrade().unwrap();
                world.slot.store(1, Ordering::SeqCst);
            }
            page_of(&shelves, op, args)
        });
        warm_films(&world.ctx()).await;
        assert_eq!(world.questions().len(), nth + 1, "nothing more is asked");
        let after = rows(&world);
        let list = |rows: &Value| rows["lists"].as_array().unwrap().len();
        assert_eq!(list(&after), list(&before));
        if nth < 2 {
            assert_eq!(after, before, "{nth}");
        }
    }
}

#[tokio::test]
async fn categories_of_other_profiles_are_not_asked_for() {
    let world = World::new();
    world.slot.store(1, Ordering::SeqCst);
    let own = ((1u64 << 48) + 7).to_string();
    for id in ["7", own.as_str(), "*", ""] {
        world.genre(Kind::Films, id);
        world.genre(Kind::Shows, id);
    }
    world.answer(|_, _, _| Say::Ok("{\"js\":{\"data\":[]}}".into()));
    warm_films(&world.ctx()).await;
    warm_series(&world.ctx()).await;
    let asked = world.questions();
    assert!(
        !asked.is_empty() && asked.iter().all(|q| q.contains(&own)),
        "{asked:?}"
    );
}

/// While the pages are read somebody opens a title that is gone, and the profile's lists are forgotten.
#[tokio::test]
async fn what_changed_meanwhile_stays_changed() {
    for is_forgotten in [false, true] {
        let world = a_warm_world();
        let shelves = a_mixed_portal();
        let db = world.db.clone();
        world.answer(move |n, op, args| {
            if n == 0 {
                let c = crate::db::for_tests(&db);
                if is_forgotten {
                    c.execute("DELETE FROM xtream_cache", []).unwrap();
                } else {
                    let text = r#"[{"num":2,"stream_id":2,"name":"T2"}]"#;
                    write(&c, "vod_streams_10", text, START).unwrap();
                }
            }
            page_of(&shelves, op, args)
        });
        let known = known_of(&world.ctx(), "10").await.unwrap();
        assert_eq!(known.films.map(|ids| ids.len()), Some(2));
        let genre = genres(&world.conn(), "movie", None).unwrap().remove(0);
        new_films(&world.ctx(), 0, false, &genre, &Patience::default())
            .await
            .unwrap();
        let want = (!is_forgotten).then(|| vec![5, 2]);
        assert_eq!(world.ids(Kind::Films, "10"), want);
    }
}

/// The profile is edited while its pages are read: its categories are stored anew, and these pages may be the
/// old portal's.
#[tokio::test]
async fn an_edited_profile_gets_no_titles_of_the_old_portal() {
    for (is_opened, nth) in [(false, 0), (false, 1), (true, 0), (true, 1)] {
        let world = World::new();
        world.genre(Kind::Films, "10");
        world.genre(Kind::Films, "20");
        let (shelves, db) = (a_mixed_portal(), world.db.clone());
        world.answer(move |n, op, args| {
            if n == nth {
                let later = "UPDATE genres SET createdAt = '2030-01-01 00:00:00.000 +00:00'";
                crate::db::for_tests(&db).execute(later, []).unwrap();
            }
            page_of(&shelves, op, args)
        });
        let x = world.ctx();
        if is_opened {
            assert_eq!(category(&x, false, "10").await, Err(Missed::Edited));
        } else {
            assert!(warm_films(&x).await.changed.is_empty());
            let asked = world.questions();
            assert!(
                asked.iter().all(|q| q.starts_with("movies 10")),
                "{asked:?}"
            );
        }
        let lists = table(&world.conn(), "SELECT key FROM xtream_cache");
        assert_eq!(lists, json!([]), "{is_opened} {nth}");
    }
}

/// While a list is unpacked, made and packed, others write without waiting; and what they write counts.
#[tokio::test]
async fn nobody_waits_while_a_list_is_made() {
    let world = World::new();
    world.list(Kind::Films, "10", [1, 2]);
    let (db, count) = (world.db.clone(), Arc::new(AtomicUsize::new(0)));
    let calls = count.clone();
    let mut added = Batch::default();
    added.push(Some(9), r#"{"num":0,"stream_id":9}"#);
    let ctx = world.ctx();
    let ran = change(&ctx, 0, "10", Vec::new(), move |c| {
        let change = Change {
            kind: Kind::Films,
            category: "10",
            was_there: true,
            added: &added,
            gone: &HashSet::new(),
            renumber: false,
        };
        let lists = ready(c, &change)?.into_iter().collect();
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            let other = crate::db::for_tests(&db);
            other.busy_timeout(std::time::Duration::ZERO).unwrap();
            let text = r#"[{"num":1,"stream_id":2}]"#;
            write(&other, "vod_streams_10", text, START).unwrap();
        }
        Ok(Plan {
            lists,
            ..Plan::default()
        })
    });
    assert_eq!(ran.await.unwrap().changed, ["vod_streams_10"]);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert_eq!(world.ids(Kind::Films, "10"), Some(vec![9, 2]));
}

/// As `list_store::write` stores it: small ones as text, large ones packed.
#[tokio::test]
async fn a_large_list_is_packed_and_read_once_for_its_age() {
    let world = World::new();
    let page: Vec<Value> = (1..=60).map(film).collect();
    world.answer(move |_, op, args| page_of(&[("movies 10", vec![page.clone()])], op, args));
    let x = world.ctx();
    let first = category(&x, false, "10").await.unwrap();
    let form = "SELECT typeof(value) AS form FROM xtream_cache";
    assert_eq!(table(&world.conn(), form), json!([{ "form": "blob" }]));
    let same = write(&world.conn(), "vod_streams_10", &first.json, START).unwrap();
    assert_eq!(same, crate::list_store::Wrote::Same);
    assert!(!category(&x, false, "10").await.unwrap().is_stale);
    world.now.fetch_add(25 * HOUR, Ordering::SeqCst);
    let later = category(&x, false, "10").await.unwrap();
    assert!(later.is_stale && later.json == first.json);
}

#[tokio::test]
async fn one_warm_up_at_a_time() {
    let world = a_warm_world();
    let shelves = a_mixed_portal();
    world.answer(move |_, op, args| page_of(&shelves, op, args));
    let x = world.ctx();
    let (first, second) = tokio::join!(warm_films(&x), warm_films(&x));
    assert!(first.ran && !second.ran);
    assert!(first.genres && first.changed.contains(&"vod_streams_10".to_string()));
    assert!(warm_films(&x).await.ran, "the turn is given back");
    world.slot.store(NO_SLOT, Ordering::SeqCst);
    assert!(!warm_films(&x).await.ran);
}

#[tokio::test]
async fn a_category_opened_by_three_is_read_once() {
    for is_down in [false, true] {
        let world = World::new();
        let shelves = a_mixed_portal();
        world.answer(move |_, op, args| match is_down {
            true => Say::Down,
            false => page_of(&shelves, op, args),
        });
        let x = world.ctx();
        let (a, b, c) = tokio::join!(
            category(&x, false, "10"),
            category(&x, false, "10"),
            category(&x, false, "10")
        );
        assert_eq!((&a, &a), (&b, &c));
        assert_eq!(a.is_err(), is_down);
        assert_eq!(world.questions().len(), if is_down { 1 } else { 4 });
    }
    // Both kinds of one category at once: neither is lost.
    let world = World::new();
    let shelves = a_mixed_portal();
    world.answer(move |_, op, args| page_of(&shelves, op, args));
    let x = world.ctx();
    let (films, shows) = tokio::join!(category(&x, false, "10"), category(&x, true, "10"));
    assert!(films.is_ok() && shows.is_ok());
    assert_eq!(world.ids(Kind::Films, "10"), Some(vec![5, 1, 2]));
    assert_eq!(world.ids(Kind::Shows, "10"), Some(vec![6, 3]));
}

#[tokio::test]
async fn what_cannot_be_read_is_not_written_over() {
    let world = a_warm_world();
    for odd in ["{\"a\":1}", "[1,2]", "[{\"stream_id\":1},null]"] {
        write(&world.conn(), "vod_streams_10", odd, START).unwrap();
        let shelves = a_mixed_portal();
        world.answer(move |_, op, args| page_of(&shelves, op, args));
        warm_films(&world.ctx()).await;
        assert_eq!(world.text("vod_streams_10").as_deref(), Some(odd));
        assert!(category(&world.ctx(), false, "10").await.is_err());
    }
    // A text that was cut off is no list: it is read anew, as in Node.
    write(&world.conn(), "vod_streams_10", "[{\"stream_id\":1", START).unwrap();
    warm_films(&world.ctx()).await;
    assert!(world.ids(Kind::Films, "10").unwrap().contains(&1));
}

/// A list without news keeps its text: no app fetches it again.
#[tokio::test]
async fn a_day_without_news_changes_no_list() {
    let world = a_warm_world();
    let shelves = a_mixed_portal();
    world.answer(move |_, op, args| page_of(&shelves, op, args));
    let x = world.ctx();
    // Once more: a category without known series is searched for them on the day after.
    for _ in 0..2 {
        warm_films(&x).await;
        warm_series(&x).await;
        world.now.fetch_add(24 * HOUR, Ordering::SeqCst);
    }
    assert_eq!(warm_films(&x).await.changed, [""; 0]);
    assert_eq!(warm_series(&x).await.changed, [""; 0]);
}

// ---- seasons and episodes ----

fn a_series() -> Vec<Shelf> {
    let season =
        |id: i64, n: i64| json!({ "id": id.to_string(), "is_season": 1, "season_number": n });
    let episode =
        |id: i64| json!({ "id": id.to_string(), "is_episode": 1, "name": format!("E{id}") });
    vec![
        ("movies * 7", vec![vec![season(71, 1), season(72, 2)]]),
        (
            "movies * 7 71",
            vec![vec![episode(711)], vec![episode(712)]],
        ),
        ("movies * 7 72", vec![vec![episode(721)]]),
    ]
}

/// Whatever is wrong with whichever answer: no episode that is stored is lost.
#[tokio::test]
async fn no_bad_answer_costs_an_episode() {
    for bad in bad_answers() {
        for nth in 0..6 {
            let world = World::new();
            let shelves = a_series();
            world.answer(move |_, op, args| page_of(&shelves, op, args));
            let whole = series_info(&world.ctx(), 7).await.unwrap();
            assert!(whole.contains("E711") && whole.contains("E721"));
            world.answer(but_for(a_series(), nth, bad.clone()));
            if let Ok(again) = series_info(&world.ctx(), 7).await {
                assert_eq!(again, whole, "{bad:?} to {nth}");
            }
            let kept = world.text("series_info_7").unwrap();
            assert_eq!(kept, whole, "{bad:?} to {nth}");
        }
    }
}

#[tokio::test]
async fn an_answer_with_nothing_is_not_a_series_without_episodes() {
    let world = World::new();
    world.genre(Kind::Shows, "10");
    world.list(Kind::Shows, "10", [7]);
    world.answer(|_, _, _| Say::Ok("{\"js\":{\"data\":[]}}".into()));
    let x = world.ctx();
    assert_eq!(warm_info(&x).await, 1);
    assert_eq!(world.text("series_info_7"), None);
    assert_eq!(clean_genres(&mut world.conn(), world.slot()).unwrap(), 0);
    // Asked again the next day, as in Node; and then not any more.
    let shelves = a_series();
    world.answer(move |_, op, args| page_of(&shelves, op, args));
    assert_eq!(warm_info(&x).await, 1);
    assert_eq!(warm_info(&x).await, 0);
    let episodes = table(&world.conn(), "SELECT * FROM episode_index");
    assert_eq!(episodes.as_array().unwrap().len(), 3);
}

/// A provider that wants a pause costs no series: the one it was asked for is asked for again.
#[tokio::test]
async fn a_pause_passes_over_no_series() {
    let world = World::new();
    world.genre(Kind::Shows, "10");
    world.list(Kind::Shows, "10", [7, 8]);
    let shelves = a_series();
    world.answer(move |nth, op, args| match nth {
        0 => Say::Paused,
        1 => Say::Down,
        _ => page_of(&shelves, op, args),
    });
    warm_info(&world.ctx()).await;
    assert!(world.text("series_info_7").unwrap().contains("E711"));
    let asked = locked(&world.asked);
    let when: Vec<u64> = asked.iter().take(3).map(|(at, ..)| *at).collect();
    assert!(when[1] - when[0] >= 60_000 && when[2] - when[1] >= 120_000);
}

/// A series that never answers costs the others nothing, today or on any other day.
#[tokio::test]
async fn one_series_without_an_answer_does_not_stop_the_rest() {
    let world = World::new();
    world.genre(Kind::Shows, "10");
    world.list(Kind::Shows, "10", [6, 7]);
    let shelves = a_series();
    world.answer(move |_, op, args| match args["movieId"] == 6 {
        true => Say::Down,
        false => page_of(&shelves, op, args),
    });
    assert_eq!(warm_info(&world.ctx()).await, 1);
    assert_eq!(world.text("series_info_6"), None);
    assert!(world.text("series_info_7").unwrap().contains("E711"));
}

/// One that stays away is asked a few times, not once for each series there is.
#[tokio::test]
async fn a_provider_that_stays_away_ends_the_run() {
    let world = World::new();
    world.genre(Kind::Shows, "10");
    world.list(Kind::Shows, "10", 1..=500);
    world.answer(|_, _, _| Say::Down);
    let began = world.now.load(Ordering::SeqCst);
    assert_eq!(warm_info(&world.ctx()).await, 0);
    let asked = locked(&world.asked).len();
    assert!(asked <= 30, "{asked}");
    assert!(world.now.load(Ordering::SeqCst) - began < 2 * HOUR);
}

/// Which series have no episodes is looked up before the first of them is read, which can take hours.
#[tokio::test]
async fn a_series_opened_meanwhile_is_not_read_again() {
    let world = std::sync::Arc::new(World::new());
    world.genre(Kind::Shows, "10");
    world.list(Kind::Shows, "10", [7, 8, 9]);
    let whole =
        json!({ "info": {}, "episodes": { "1": [{ "id": "81" }] }, "seasons": [{ "id": 1 }] });
    world.store("series_info_9", &whole);
    let (other, shelves) = (std::sync::Arc::downgrade(&world), a_series());
    world.answer(move |nth, op, args| {
        if nth == 0 {
            other.upgrade().unwrap().store("series_info_8", &whole);
        }
        page_of(&shelves, op, args)
    });
    assert_eq!(warm_info(&world.ctx()).await, 1);
    let asked = locked(&world.asked);
    assert!(asked.iter().all(|(_, _, args)| args["movieId"] == 7));
}

// ---- values ----

#[test]
fn dates_and_ids() {
    let zone = Zone::from_changes(19_800, &[]);
    for (added, want) in [
        ("\"1700000000\"", "1700000000"),
        ("1700000000", "1700000000"),
        ("\"2026-05-04 03:02:01\"", "1777843921"),
        ("\"2026-05-04T03:02:01\"", "1777843921"),
        ("\"2026-05-04T03:02:01Z\"", "1777863721"),
        ("\"2026-05-04\"", "1777852800"),
        ("\"0000-00-00 00:00:00\"", ""),
        ("\"soon\"", ""),
        ("\"0\"", ""),
        ("0", ""),
        ("null", ""),
        ("12345", "12"),
    ] {
        assert_eq!(unix_added(Some(added), Some(&zone)), want, "{added}");
    }
    assert_eq!(
        unix_added(Some("\"2026-05-04 03:02:01\""), None),
        "1777863721"
    );
    for (id, want) in [
        ("\"12\"", Some(12)),
        ("12", Some(12)),
        ("\"0012\"", Some(12)),
        ("\"12:3\"", Some(12)),
        ("\"x\"", None),
        ("null", None),
        ("\"99999999999999999999\"", None),
    ] {
        assert_eq!(id_of(Some(id)), want, "{id}");
    }
    assert_eq!(id_of(None), None);
}

#[test]
fn entries_are_numbered_where_their_number_was() {
    let mut rows = Rows::default();
    for row in [r#"{"a":1,"num":9,"b":2}"#, r#"{"a":{"num":5}}"#, "{}"] {
        rows.push(row);
    }
    let want = r#"[{"a":1,"num":1,"b":2},{"a":{"num":5},"num":2},{"num":3}]"#;
    assert_eq!(rows.text, want);
}

#[tokio::test]
async fn a_series_among_the_films_is_left_alone_where_series_are_apart() {
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.list(Kind::Films, "10", [1]);
    world.list(Kind::Shows, "10", [8, 9]);
    world.store("portal_series_source", &json!("native"));
    world.answer(|_, op, args| {
        let pages = vec![vec![show(6)], vec![film(2)]];
        page_of(&[("movies 10", pages)], op, args)
    });
    warm_films(&world.ctx()).await;
    assert_eq!(world.questions(), ["movies 10 p1"]);
    assert_eq!(world.ids(Kind::Shows, "10"), Some(vec![8, 9]));
    assert_eq!(world.ids(Kind::Films, "10"), Some(vec![1]));
    // A film with a series' number is new all the same, when the list is looked at again.
    world.answer(|_, op, args| {
        let pages = vec![vec![film(8), film(1)]];
        page_of(&[("movies 10", pages)], op, args)
    });
    refresh(&world.ctx(), false, "10").await;
    assert_eq!(world.ids(Kind::Films, "10"), Some(vec![8, 1]));
}
