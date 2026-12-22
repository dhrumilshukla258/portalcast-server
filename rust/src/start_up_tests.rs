//! start_up.rs and storage_steps.rs against what Node's start left of each database
//! (rust/tests/cases/storage-steps.json), and what has to hold beyond that: no copy, a stop half-way, somebody else on
//! the file, a second start.

use super::*;
use crate::profile_secrets::open;
use crate::secret::Secret;
use portalcast_base::testing::{TempFolder, fill};
use rusqlite::types::ValueRef;
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::LazyLock;

static CASES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../tests/cases/storage-steps.json")).unwrap()
});
const VERSION: &str = "1.7.0";
const STEPS_COPY: &str = "portalcast-before-steps-1.7.0.db";
/// Invented rows of it are in the case of that name.
const OLD_PROGRESS: &str = "progress from before profiles";
/// Most storage steps have something to do here.
const RICH: &str = "cast lists of each copy";

fn case(name: &str) -> &'static Value {
    let all = CASES["cases"].as_array().unwrap();
    all.iter().find(|case| case["name"] == name).unwrap()
}

fn texts(list: &Value) -> Vec<&str> {
    let list = list.as_array().unwrap();
    list.iter().map(|text| text.as_str().unwrap()).collect()
}

fn key() -> [u8; 32] {
    Secret::from_value(CASES["secret"].as_str().unwrap()).encryption_key()
}

/// Each table's rows as JSON, sorted; what differs from run to run as it reads.
type Dump = BTreeMap<String, Vec<String>>;

fn json_of(value: ValueRef<'_>) -> Option<Value> {
    Some(match value {
        ValueRef::Null => return None,
        ValueRef::Integer(n) => json!(n),
        ValueRef::Real(n) if n.fract() == 0.0 => json!(n as i64),
        ValueRef::Real(n) => json!(n),
        ValueRef::Text(text) => json!(std::str::from_utf8(text).unwrap()),
        ValueRef::Blob(bytes) => {
            let mut text = String::new();
            let mut packed = flate2::read::ZlibDecoder::new(bytes);
            packed.read_to_string(&mut text).unwrap();
            json!({ "packed": text })
        }
    })
}

fn row_text(row: &Value) -> Option<String> {
    let mut row = row.clone();
    // Its own notes; what waits must show in `problems`.
    if row["key"] == VERSION_KEY || row["key"] == WAITS_KEY {
        return None;
    }
    if row["key"] == "setupDone" {
        // Node writes it again at each start.
        row.as_object_mut().unwrap().remove("updatedAt");
    }
    Some(row.to_string())
}

fn sorted<'a>(rows: impl Iterator<Item = &'a Value>) -> Vec<String> {
    let mut rows: Vec<String> = rows.filter_map(row_text).collect();
    rows.sort_unstable();
    rows
}

fn tables(c: &Connection) -> Vec<String> {
    let sql = "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'";
    let mut statement = c.prepare(sql).unwrap();
    let names = statement.query_map([], |r| r.get(0)).unwrap();
    names.map(Result::unwrap).collect()
}

fn dump(c: &Connection) -> Dump {
    let mut all = Dump::new();
    for table in tables(c) {
        let mut statement = c.prepare(&format!("SELECT * FROM `{table}`")).unwrap();
        let names: Vec<String> = statement.column_names().map(String::from).collect();
        let mut rows = statement.query([]).unwrap();
        let mut found = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let mut object = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                let Some(mut value) = json_of(row.get_ref(i).unwrap()) else {
                    continue;
                };
                if table == "config_profiles" && name == "config" {
                    let stored = stored_config(value.as_str().unwrap()).unwrap();
                    let opened = open(&stored, &key()).to_json();
                    let opened: Value = serde_json::from_str(&opened).unwrap();
                    value = json!({ "opened": opened, "plain": has_plain(&stored) });
                }
                object.insert(name.clone(), value);
            }
            found.push(Value::Object(object));
        }
        all.insert(table, sorted(found.iter()));
    }
    all
}

/// Each table's columns, whatever their order, and its indexes.
fn shape(c: &Connection) -> BTreeMap<String, Vec<String>> {
    let mut all = BTreeMap::new();
    for table in tables(c) {
        let sql = "SELECT name || ' ' || type || ' ' || \"notnull\" || ' ' || IFNULL(dflt_value, 'null') || ' ' || pk FROM pragma_table_info(?1) ORDER BY 1";
        let indexes = "SELECT sql FROM sqlite_master WHERE type = 'index' AND tbl_name = ?1 AND sql IS NOT NULL ORDER BY 1";
        let mut lines = Vec::new();
        for sql in [sql, indexes] {
            let mut statement = c.prepare(sql).unwrap();
            let found = statement.query_map([&table], |r| r.get::<_, String>(0));
            lines.extend(found.unwrap().map(Result::unwrap));
        }
        all.insert(table, lines);
    }
    all
}

struct World {
    folder: TempFolder,
    before: Dump,
}

impl World {
    /// The database of a recorded case.
    fn new(name: &str, case: &Value) -> World {
        let folder = TempFolder::new(&format!("start-{name}"));
        let mut world = World {
            folder,
            before: Dump::new(),
        };
        let Some(version) = case["version"].as_str() else {
            return world;
        };
        let mut schema = &CASES["schemas"][version];
        if let Some(same) = schema.as_str() {
            schema = &CASES["schemas"][same];
        }
        let c = world.open();
        c.execute_batch("PRAGMA synchronous=OFF; PRAGMA journal_mode=WAL")
            .unwrap();
        let left_out: Vec<String> = texts(&case["without"])
            .iter()
            .map(|table| format!("CREATE TABLE `{table}`"))
            .collect();
        for sql in texts(schema) {
            if !left_out.iter().any(|begin| sql.starts_with(begin)) {
                c.execute_batch(sql).unwrap();
            }
        }
        for sql in texts(&case["sql"]) {
            c.execute_batch(sql).unwrap();
        }
        fill(&c, &case["before"]);
        world.before = dump(&c);
        world
    }

    fn file(&self) -> PathBuf {
        self.folder.0.join("database.db")
    }

    fn open(&self) -> Connection {
        Connection::open(self.file()).unwrap()
    }

    fn run(&self, sql: &str) {
        self.open().execute_batch(sql).unwrap();
    }

    fn start_as(&self, version: &str, env: Env<'_>) -> Result<Started, String> {
        start(&Setup {
            database: &self.file(),
            version,
            env,
            free: &|_| None,
            key: &|_| Ok(key()),
            wait: Duration::ZERO,
            now: CASES["now"].as_u64().unwrap(),
        })
    }

    fn start(&self) -> Started {
        self.start_as(VERSION, &|_| None).unwrap()
    }

    /// What failed may be tried again.
    fn a_day_passes(&self) {
        self.run("DELETE FROM system_config WHERE key = 'start_waits'");
    }

    /// As if the start had stopped after its copy.
    fn interrupted(&self, c: &Connection) {
        let note = json!({ "v": VERSION, "file": STEPS_COPY });
        save_note(c, UNDER_WAY_KEY, &note, 0).unwrap();
    }

    fn backups(&self) -> PathBuf {
        self.folder.0.join("backups")
    }

    fn copies(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.folder.0.join("backups"));
        let entries = entries.into_iter().flatten().flatten();
        let mut names: Vec<String> = entries
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    /// The database is as Node left it.
    fn is_as_node_left_it(&self, case: &Value, when: &str) {
        let c = self.open();
        let now = dump(&c);
        for (table, rows) in &now {
            if case["name"] == OLD_PROGRESS && table == PROGRESS {
                // Node drops them.
                assert_eq!(rows.len(), 2, "{when}: {rows:?}");
                continue;
            }
            let want = match case["after"][table].as_array() {
                Some(rows) => sorted(rows.iter()),
                None => self.before.get(table).cloned().unwrap_or_default(),
            };
            assert_eq!(rows, &want, "{} {when}: {table}", case["name"]);
        }
        let mut want: BTreeMap<String, Vec<String>> =
            serde_json::from_value(CASES["shape"].clone()).unwrap();
        let other: BTreeMap<String, Vec<String>> =
            serde_json::from_value(case["shape"].clone()).unwrap();
        want.extend(other);
        for lines in want.values_mut() {
            lines.sort_unstable();
        }
        let mut got = shape(&c);
        for lines in got.values_mut() {
            lines.sort_unstable();
        }
        assert_eq!(got, want, "{} {when}", case["name"]);
    }
}

#[test]
fn every_released_database_ends_as_nodes_start_leaves_it() {
    let all = CASES["cases"].as_array().unwrap();
    for (i, case) in all.iter().enumerate() {
        let name = case["name"].as_str().unwrap();
        let world = World::new(&format!("replay-{i}"), case);
        let started = world.start();
        assert_eq!(started.problems, Vec::<String>::new(), "{name}");
        assert_eq!(started.range.is_some(), started.profile.is_some(), "{name}");
        drop(started);
        world.is_as_node_left_it(case, "after the first start");

        // The second start writes nothing at all.
        let copies = world.copies();
        assert_eq!(copies.is_empty(), case["version"].is_null(), "{name}");
        let bytes = std::fs::read(world.file()).unwrap();
        let started = world.start();
        assert!(started.problems.is_empty(), "{name}");
        drop(started);
        assert!(bytes == std::fs::read(world.file()).unwrap(), "{name}");
        assert_eq!(world.copies(), copies, "{name}");
    }
    assert_eq!(all.len(), 17);
}

#[test]
fn the_steps_are_nodes() {
    let c = Connection::open_in_memory().unwrap();
    let due = storage_steps::steps_due(&c).unwrap();
    assert_eq!(due, texts(&CASES["steps"]));
    assert!(storage_steps::is_copy_needed(&c).unwrap());
    // Only what gives pages back: nothing to copy.
    c.execute_batch(include_str!("../schema/schema.sql"))
        .unwrap();
    let all_but_last = json!(due[..due.len() - 1]);
    save_note(&c, storage_steps::STEPS_KEY, &all_but_last, 0).unwrap();
    assert_eq!(storage_steps::steps_due(&c).unwrap(), ["vacuum"]);
    assert!(!storage_steps::is_copy_needed(&c).unwrap());
}

#[test]
fn without_a_copy_nothing_goes() {
    let case = case(RICH);
    let world = World::new("no-copy", case);
    // The backup folder cannot be made.
    std::fs::write(world.backups(), "a file").unwrap();
    let started = world.start();
    assert_eq!(started.problems.len(), 1, "{:?}", started.problems);
    assert_eq!(started.profile, Some(1));
    drop(started);

    let c = world.open();
    let now = dump(&c);
    for (table, rows) in &world.before {
        // Which copies are shown is settled all the same, and what the start notes is there.
        let may_change = [
            "content_meta",
            "content_genres",
            "content_countries",
            "content_themes",
            "system_config",
        ];
        if may_change.contains(&table.as_str()) {
            assert!(now[table].len() >= rows.len(), "{table}");
        } else {
            assert_eq!(&now[table], rows, "{table}");
        }
    }
    assert!(storage_steps::is_copy_needed(&c).unwrap());
    assert!(note(&c, VERSION_KEY).unwrap().is_null());
    drop(c);

    // The next start can.
    std::fs::remove_file(world.backups()).unwrap();
    let started = world.start();
    assert_eq!(started.problems, Vec::<String>::new());
    drop(started);
    world.is_as_node_left_it(case, "with a copy at last");
    assert_eq!(world.copies(), [STEPS_COPY]);
    let copy = Connection::open(world.backups().join(STEPS_COPY)).unwrap();
    assert_eq!(count(&copy, storage_steps::OLD_CAST).unwrap(), 11);
    assert!(note(&world.open(), WAITS_KEY).unwrap().is_null());
}

#[test]
fn a_step_that_stops_half_way_is_done_by_the_next_start() {
    let case = case(RICH);
    for (i, (event, when)) in [
        ("DELETE ON xtream_cache", "OLD.key = 'ep_info_902'"),
        ("UPDATE ON content_meta", "NEW.id = 'series_7'"),
        ("DELETE ON xtream_cache", "OLD.key = 'ep_cmd_1'"),
        ("DELETE ON xtream_cache", "OLD.key = 'tmdb_tv_7'"),
        ("DELETE ON content_cache", "OLD.cacheKey = 'today'"),
        ("UPDATE ON xtream_cache", "NEW.key = 'tmdb_tv_long'"),
        (
            "INSERT ON people",
            "NEW.name = 'Mono' AND NEW.tmdbPersonId IS NULL",
        ),
        ("DELETE ON content_countries", "1"),
        ("DELETE ON people", "1"),
        ("UPDATE ON config_profiles", "NEW.id = 2"),
        ("DELETE ON genre_overrides", "OLD.genre_key = 'movie_v1'"),
    ]
    .iter()
    .enumerate()
    {
        let world = World::new(&format!("stopped-{i}"), case);
        // This version has no `people` yet, and a trigger needs its table: made as the start would make it.
        let mut schema = include_str!("../schema/schema.sql").lines();
        let people = schema.find(|line| line.starts_with("CREATE TABLE `people`"));
        world.run(people.unwrap());
        world.run(&format!(
            "CREATE TRIGGER stop BEFORE {event} WHEN {when} BEGIN SELECT RAISE(ABORT, 'stopped here'); END"
        ));
        let started = world.start();
        assert_eq!(started.problems.len(), 1, "{event}: {:?}", started.problems);
        drop(started);
        world.run("DROP TRIGGER stop");
        // Not at every start: what failed waits a day, and that is no second problem.
        let started = world.start();
        assert_eq!(started.problems.len(), 1, "{event}: {:?}", started.problems);
        assert!(started.problems[0].contains("after a day"), "{event}");
        drop(started);
        world.a_day_passes();
        let started = world.start();
        assert_eq!(started.problems, Vec::<String>::new(), "{event}");
        drop(started);
        world.is_as_node_left_it(case, event);
        // The server ran in between: the first copy is not one of this state.
        assert_eq!(
            world.copies(),
            ["portalcast-before-steps-1.7.0-2.db", STEPS_COPY]
        );
    }
}

#[test]
fn steps_that_were_done_and_not_noted_may_run_again() {
    let case = case(RICH);
    let world = World::new("again", case);
    drop(world.start());
    let names = texts(&CASES["steps"]);
    for known in 0..names.len() {
        let c = world.open();
        let now = CASES["now"].as_u64().unwrap();
        save_note(&c, storage_steps::STEPS_KEY, &json!(names[..known]), now).unwrap();
        world.interrupted(&c);
        drop(c);
        assert_eq!(world.start().problems, Vec::<String>::new());
        world.is_as_node_left_it(case, &format!("from step {known} again"));
    }
}

#[test]
fn a_file_that_is_no_database_stops_the_start() {
    let world = World::new("damaged", case("a new install"));
    let text = "this is no database, however long it goes on".repeat(100);
    std::fs::write(world.file(), &text).unwrap();
    let why = world.start_as(VERSION, &|_| None).unwrap_err();
    assert!(why.contains("does not open"), "{why}");
    assert_eq!(std::fs::read_to_string(world.file()).unwrap(), text);
}

#[test]
fn a_refused_start_has_changed_nothing() {
    let world = World::new("refused", case("a database of 1.0.0"));
    let env = |production: bool| {
        move |name: &str| match name {
            "ADMIN_PASSWORD" => Some("typed".to_string()),
            "NODE_ENV" if production => Some("production".into()),
            _ => None,
        }
    };
    let why = world.start_as(VERSION, &env(true)).unwrap_err();
    assert!(why.contains("ADMIN_EMAIL"), "{why}");
    assert_eq!(dump(&world.open()), world.before);
    assert!(world.copies().is_empty());

    // Elsewhere it starts and says so.
    let started = world.start_as(VERSION, &env(false)).unwrap();
    assert_eq!(started.problems.len(), 1);
    assert!(started.problems[0].contains("ADMIN_EMAIL"));
    drop(started);
    let saved = json!({ "v": "owner@example.invalid" });
    save_note(&world.open(), "setting:adminEmail", &saved, 0).unwrap();
    assert!(world.start_as(VERSION, &env(true)).is_ok());
}

#[test]
fn a_range_that_cannot_be_told_is_not_guessed() {
    let world = World::new("range", case("a done one again"));
    world.run("UPDATE system_config SET value = '[1]' WHERE key = 'profile_id_slots'");
    let started = world.start();
    assert_eq!((started.profile, started.range), (Some(1), None));
    assert!(started.problems[0].contains("no id range"));
}

#[test]
fn many_rows_go_in_turns() {
    let world = World::new("large", case("a database of 1.0.0"));
    world.run(
        "PRAGMA synchronous=OFF;
         WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 13000)
         INSERT INTO xtream_cache (key, value) SELECT 'ep_info_' || i, json_object('movieId', i % 90, 'seriesNum', i % 10) FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 11000)
         INSERT INTO xtream_cache (key, value) SELECT 'vod_cmd_of_' || i, 'x' FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 12000)
         INSERT INTO content_meta (id, type, groupKey, isRepresentative, enrichedAt, createdAt, updatedAt)
         SELECT 'movie_' || i, 'movie', 'movie_' || i, 1, '2026-12-01', '', '' FROM n;
         INSERT INTO xtream_cache (key, value)
         SELECT 'tmdb_' || id, json_object('trailerKey', 'of-' || id) FROM content_meta WHERE createdAt = '';",
    );
    let started = world.start();
    assert_eq!(started.problems, Vec::<String>::new());
    drop(started);
    let c = world.open();
    assert_eq!(count(&c, "episode_index").unwrap(), 12_001 + 3);
    let left = "SELECT count(*) FROM xtream_cache WHERE key GLOB 'ep_info_*' OR key GLOB 'vod_cmd_*' OR key GLOB 'tmdb_movie_1???*'";
    let left: i64 = c.query_row(left, [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
    let wrong =
        "SELECT count(*) FROM content_meta WHERE createdAt = '' AND trailerKey IS NOT 'of-' || id";
    let wrong: i64 = c.query_row(wrong, [], |r| r.get(0)).unwrap();
    assert_eq!(wrong, 0);
}

#[test]
fn a_profile_begins_with_what_the_environment_says() {
    let env = |name: &str| match name {
        "STALKER_HOST" => Some("portal-one.invalid".to_string()),
        "STALKER_PORT" => Some(" 8080 ".into()),
        "STALKER_HTTPS" => Some("true".into()),
        "STALKER_PATH" => Some(String::new()),
        "STALKER_MAC" => Some("00:1A:79:0A:0B:4F".into()),
        _ => None,
    };
    let preset = preset(&env);
    let shared = provider_defaults(&preset);
    assert_eq!(
        shared,
        json!({
            "hostname": "portal-one.invalid", "port": 8080, "https": true, "contextPath": "stalker_portal",
            "stbType": "MAG254", "groups": [], "playCensored": false, "username": "user", "password": "password",
        })
    );
    let world = World::new("first", case("a new install"));
    let started = world.start_as(VERSION, &env).unwrap();
    assert_eq!((started.profile, started.range), (Some(1), Some(0)));
    assert_eq!(started.defaults, shared);
    let all = dump(&world.open());
    let profiles = &all["config_profiles"];
    assert!(profiles[0].contains("00:1A:79:0A:0B:4F") && profiles[0].contains("\"plain\":false"));
    for (text, want) in [("0", json!(80)), ("x", json!(80)), ("81", json!(81))] {
        assert_eq!(port(Some(text.into())), want);
    }
}

fn quiet(_: &str) -> Option<String> {
    None
}

fn setup<'a>(world: &World, file: &'a Path, free: &'a dyn Fn(&Path) -> Option<u64>) -> Setup<'a> {
    assert_eq!(file, world.file());
    Setup {
        database: file,
        version: VERSION,
        env: &quiet,
        key: &|_| Ok(key()),
        free,
        wait: Duration::ZERO,
        now: CASES["now"].as_u64().unwrap(),
    }
}

#[test]
fn a_file_somebody_has_open_stops_only_a_start_that_takes_something_away() {
    let world = World::new("taken", case("a database of 1.0.0"));
    // An older server: it holds no lock of ours, but has the file open.
    let other = world.open();
    count(&other, "users").unwrap();
    let why = world.start_as(VERSION, &|_| None).unwrap_err();
    assert!(why.contains("another program has"), "{why}");
    assert_eq!(dump(&other), world.before);
    assert!(world.copies().is_empty());
    drop(other);
    drop(world.start());

    // Nothing is left to do: a viewer or a backup tool may be there.
    let other = world.open();
    count(&other, "users").unwrap();
    let started = world.start();
    assert_eq!(started.problems, Vec::<String>::new());
    drop(other);
    // A second server of this kind may not.
    let why = world.start_as(VERSION, &|_| None).unwrap_err();
    assert!(why.contains("another PortalCast server"), "{why}");
}

#[test]
fn nobody_opens_the_file_while_the_start_holds_it() {
    let world = World::new("held", case("a done one again"));
    let held = open_alone(&world.file()).unwrap();
    let other = world.open();
    other.busy_timeout(Duration::ZERO).unwrap();
    assert!(is_busy(&count(&other, "users").unwrap_err()));
    held.execute_batch("BEGIN IMMEDIATE; COMMIT;").unwrap();
    drop(held);
    assert_eq!(count(&other, "users").unwrap(), 2);
}

#[test]
fn a_folder_that_cannot_be_written_does_not_stop_the_start() {
    // No lock can be made.
    let world = World::new("no-lock", case("a done one again"));
    std::fs::create_dir(world.folder.0.join(LOCK)).unwrap();
    let started = world.start();
    assert_eq!((started.profile, started.range), (Some(1), Some(0)));
    drop(started);

    // Nor can the database be opened for writing.
    let world = World::new("no-file", case("a new install"));
    std::fs::create_dir(world.file()).unwrap();
    let started = world.start();
    assert_eq!((started.profile, started.range), (None, None));
    assert!(started.problems[0].contains("cannot be written"));
}

#[test]
fn copies_are_never_written_over_and_the_newest_two_stay() {
    let world = World::new("versions", case("a done one again"));
    let start = |version: &str| {
        let started = world.start_as(version, &|_| None).unwrap();
        assert_eq!(started.problems, Vec::<String>::new(), "{version}");
        drop(started);
        // Two in the same moment would have no order.
        std::thread::sleep(Duration::from_millis(20));
    };
    let of = |version: &str| format!("portalcast-before-{version}.db");
    let last_in = |version: &str| {
        let copy = Connection::open(world.backups().join(of(version))).unwrap();
        note(&copy, VERSION_KEY).unwrap()["v"].take()
    };
    let nodes = of("storage-migration-2026-01-01");
    std::fs::create_dir_all(world.backups()).unwrap();
    std::fs::write(world.backups().join(&nodes), "Node's").unwrap();
    start("1.7.0");
    start("1.8.0-beta.1");
    start("1.8.0");
    // The first start of a version deletes nothing.
    let mut all = vec![of("1.7.0"), of("1.8.0"), of("1.8.0-beta.1"), nodes.clone()];
    all.sort_unstable();
    assert_eq!(world.copies(), all);

    // An older one again, twice: it copies and deletes nothing, and the clean copies stay.
    start("1.7.0");
    start("1.7.0");
    assert_eq!(world.copies(), all);
    assert_eq!(note(&world.open(), VERSION_KEY).unwrap()["v"], "1.8.0");
    start("1.8.0");
    all.retain(|name| *name != of("1.7.0"));
    assert_eq!(world.copies(), all);
    assert_eq!(last_in("1.8.0"), "1.8.0-beta.1");
    assert_eq!(last_in("1.8.0-beta.1"), "1.7.0");

    // A stop before the version is noted: the copy that is there stays as it is.
    let marked = "of the first try";
    std::fs::write(world.backups().join(of("1.9.0")), marked).unwrap();
    start("1.9.0");
    let first = std::fs::read(world.backups().join(of("1.9.0"))).unwrap();
    assert_eq!(first, marked.as_bytes());
    assert_eq!(last_in("1.9.0-2"), "1.8.0");
}

#[test]
fn a_lower_version_takes_nothing_away() {
    let world = World::new("lower", case(RICH));
    let newer = json!({ "v": "1.10.0" });
    save_note(&world.open(), VERSION_KEY, &newer, 0).unwrap();
    let started = world.start();
    assert_eq!(started.problems.len(), 1, "{:?}", started.problems);
    drop(started);
    let c = world.open();
    assert!(world.copies().is_empty());
    assert_eq!(count(&c, storage_steps::OLD_CAST).unwrap(), 11);
    assert_eq!(note(&c, VERSION_KEY).unwrap(), newer);
    let versions = ["1.7.0", "1.8.0-beta.2", "1.8.0-beta.10", "1.8.0", "1.10.0"];
    assert!(versions.is_sorted_by_key(|version| order(version)));
}

#[test]
fn only_the_copy_of_an_interrupted_start_is_used_again() {
    let case = case(RICH);
    let first = |name: &str| {
        let world = World::new(name, case);
        drop(world.start());
        let c = world.open();
        // Half of the steps to do again, and the start not at its end.
        let known = &texts(&CASES["steps"])[..6];
        save_note(&c, storage_steps::STEPS_KEY, &json!(known), 0).unwrap();
        (world, c)
    };
    // Interrupted: the same copy.
    let (world, c) = first("interrupted");
    world.interrupted(&c);
    drop(c);
    assert_eq!(world.start().problems, Vec::<String>::new());
    assert_eq!(world.copies(), [STEPS_COPY]);

    // An older server ran since, and a viewer watched something.
    let two = ["portalcast-before-steps-1.7.0-2.db", STEPS_COPY];
    let (world, c) = first("ran-since");
    world.interrupted(&c);
    c.execute(
        "UPDATE user_progress SET progress = 0.9 WHERE userId = 1",
        [],
    )
    .unwrap();
    drop(c);
    assert_eq!(world.start().problems, Vec::<String>::new());
    assert_eq!(world.copies(), two);
    let copy = Connection::open(world.backups().join(two[0])).unwrap();
    let sql = "SELECT progress FROM user_progress WHERE userId = 1";
    let progress: f64 = copy.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(progress, 0.9);

    // It was at its end: a new one, though nothing was written.
    let (world, c) = first("ended");
    drop(c);
    assert_eq!(world.start().problems, Vec::<String>::new());
    assert_eq!(world.copies(), two);
}

#[test]
fn copies_of_a_step_that_never_ends_do_not_fill_the_disk() {
    let world = World::new("many", case(RICH));
    std::fs::create_dir_all(world.backups()).unwrap();
    for n in 1..=MOST_COPIES {
        let name = format!("portalcast-before-steps-1.6.{n}.db");
        std::fs::write(world.backups().join(name), "of another state").unwrap();
    }
    let started = world.start();
    assert_eq!(started.problems.len(), 1, "{:?}", started.problems);
    assert!(started.problems[0].contains("move them away"));
    drop(started);
    assert_eq!(world.copies().len(), MOST_COPIES);
    assert_eq!(count(&world.open(), storage_steps::OLD_CAST).unwrap(), 11);
}

#[test]
fn a_disk_that_is_nearly_full_gets_no_copy() {
    let world = World::new("full", case(RICH));
    let file = world.file();
    let size = std::fs::metadata(&file).unwrap().len();
    let short = move |_: &Path| Some(2 * size - 1);
    for _ in 0..2 {
        let started = start(&setup(&world, &file, &short)).unwrap();
        assert_eq!(started.problems.len(), 1, "{:?}", started.problems);
        assert!(started.problems[0].contains("are free"));
        drop(started);
        assert!(world.copies().is_empty());
        let c = world.open();
        assert_eq!(count(&c, storage_steps::OLD_CAST).unwrap(), 11);
        // Looked at again at each start, for it costs nothing.
        assert_eq!(note(&c, WAITS_KEY).unwrap()["tried"], false);
    }
    let started = start(&setup(&world, &file, &|_| Some(u64::MAX))).unwrap();
    assert_eq!(started.problems, Vec::<String>::new());
    assert_eq!(world.copies(), [STEPS_COPY]);
}

#[test]
fn a_profile_that_cannot_be_sealed_keeps_no_other_open() {
    let world = World::new("odd-profile", case("a database of 1.0.0"));
    world.run(
        "UPDATE config_profiles SET config = json_set(config, '$.password', '********') WHERE id = 1",
    );
    let plain = |c: &Connection| -> Vec<bool> {
        let mut statement = c
            .prepare("SELECT config FROM config_profiles ORDER BY id")
            .unwrap();
        let rows = statement.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(|text| has_plain(&stored_config(&text.unwrap()).unwrap()))
            .collect()
    };
    for _ in 0..2 {
        let started = world.start();
        assert_eq!(started.problems.len(), 1, "{:?}", started.problems);
        assert!(started.problems[0].contains("profile 1"));
        drop(started);
        assert_eq!(plain(&world.open()), [true, false]);
        // It is no reason for another copy.
        assert_eq!(world.copies(), [STEPS_COPY]);
    }
}

#[test]
fn progress_from_before_profiles_becomes_the_active_ones() {
    let shown = |world: &World| -> Vec<(i64, i64, String, f64)> {
        let c = world.open();
        let sql = "SELECT userId, profileId, mediaId, progress FROM user_progress ORDER BY userId, mediaId";
        let mut statement = c.prepare(sql).unwrap();
        let rows = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)));
        rows.unwrap().map(Result::unwrap).collect()
    };
    let two = [
        (1, 1, "movie_1".to_string(), 0.5),
        (2, 1, "series_7".to_string(), 1.0),
    ];
    // Without a copy too: every row is taken over whole.
    let world = World::new("progress", case(OLD_PROGRESS));
    std::fs::write(world.backups(), "a file").unwrap();
    drop(world.start());
    assert_eq!(shown(&world), two);
    assert!(!has_table(&world.open(), PROGRESS_ASIDE).unwrap());

    // Set aside earlier, and watched since: what is newer stays, and the old table waits for a copy.
    let world = World::new("progress-since", case("a done one again"));
    world.run(
        "CREATE TABLE user_progress_before_profiles (userId INTEGER, mediaId TEXT, progress FLOAT);
         INSERT INTO user_progress_before_profiles VALUES (1, 'movie_1', 0.1), (1, 'movie_2', 0.2);",
    );
    std::fs::write(world.backups(), "a file").unwrap();
    drop(world.start());
    assert_eq!(shown(&world), two);
    assert_eq!(count(&world.open(), PROGRESS_ASIDE).unwrap(), 2);
    std::fs::remove_file(world.backups()).unwrap();
    assert_eq!(world.start().problems, Vec::<String>::new());
    let mut three = two.to_vec();
    three.insert(1, (1, 1, "movie_2".to_string(), 0.2));
    assert_eq!(shown(&world), three);
    assert!(!has_table(&world.open(), PROGRESS_ASIDE).unwrap());
}
