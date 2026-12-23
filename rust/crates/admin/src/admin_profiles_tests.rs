//! admin_profiles.rs against what Node's routes answered and stored (rust/tests/cases/admin-profiles.json), and what
//! has to hold beyond that: the order of a switch, a second click, a provider that cannot be taken.

use super::*;
use std::sync::atomic::AtomicBool;

const KEY: [u8; 32] = [7; 32];
const HIDDEN: &str = crate::profile_secrets::HIDDEN;
const MAC: &str = "00:1A:79:0A:0B:4F";

fn cases() -> Value {
    serde_json::from_str(include_str!("../../../tests/cases/admin-profiles.json")).unwrap()
}

/// The provider: it writes down what it is told, and looks at the database at that moment.
struct Fake {
    db: Arc<Mutex<Connection>>,
    told: Mutex<Vec<String>>,
    defaults: Value,
    is_ready: AtomicBool,
    /// Why it cannot be taken.
    fails: Mutex<Option<String>>,
    /// Something of the old provider is written just before it stops.
    writes_late: AtomicBool,
}

impl Outside for Fake {
    fn is_ready(&self) -> bool {
        self.is_ready.load(Ordering::Relaxed)
    }

    fn defaults(&self) -> Value {
        self.defaults.clone()
    }

    fn take(&self) -> Later<'_, Result<(), String>> {
        Box::pin(async {
            let c = self.db.lock().unwrap();
            // A server that ends here has its active profile.
            let sql = "SELECT COUNT(*), MAX(id) FROM config_profiles WHERE isActive = 1";
            let (count, id): (i64, i64) = c
                .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(count, 1);
            if self.writes_late.load(Ordering::Relaxed) {
                let sql = "INSERT INTO channels (id, profileId, createdAt, updatedAt) VALUES ('late', ?1, '', '')";
                c.execute(sql, [id]).unwrap();
            }
            self.told.lock().unwrap().push(format!("take {id}"));
            self.fails.lock().unwrap().clone().map_or(Ok(()), Err)
        })
    }

    fn forget(&self) -> Later<'_, ()> {
        Box::pin(async { self.told.lock().unwrap().push("forget".into()) })
    }
}

struct World {
    db: Arc<Mutex<Connection>>,
    fake: Fake,
    turn: Turn,
    now: Arc<AtomicU64>,
}

fn object(value: &Value) -> JsObject {
    object_in(&value.to_string()).unwrap()
}

impl World {
    /// The tables of a recorded case.
    fn new(before: &Value, now: u64, defaults: &Value) -> World {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        c.execute_batch(
            "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES \
             (1, 'person1@example.org', 'admin', 1, '', ''), (2, 'person2@example.org', 'user', 1, '', '');",
        )
        .unwrap();
        for p in before["config_profiles"].as_array().unwrap() {
            let config = seal(&object(&p["config"]), &KEY).unwrap().to_json();
            let text = |name: &str| p[name].as_str().map(String::from);
            c.execute(
                "INSERT INTO config_profiles (id, name, description, config, isActive, isEnabled, createdAt, updatedAt) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    p["id"].as_i64(),
                    text("name"),
                    text("description"),
                    config,
                    p["isActive"].as_i64(),
                    p["isEnabled"].as_i64(),
                    text("createdAt"),
                    text("updatedAt")
                ],
            )
            .unwrap();
        }
        for s in before["system_config"].as_array().unwrap() {
            let sql = "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, '', '')";
            let (key, value) = (s["key"].as_str().unwrap(), s["value"].to_string());
            c.execute(sql, [key, &value]).unwrap();
        }
        for id in 1..=4 {
            c.execute_batch(&format!(
                "INSERT INTO channels (id, profileId, createdAt, updatedAt) VALUES ('c{id}', {id}, '', '');
                 INSERT INTO genres (id, profileId, createdAt, updatedAt) VALUES ('g{id}', {id}, '', '');
                 INSERT INTO epg_cache (profileId, createdAt, updatedAt) VALUES ({id}, '', '');
                 INSERT INTO content_cache (cacheKey, profileId, createdAt, updatedAt) VALUES ('k{id}', {id}, '', '');
                 INSERT INTO user_progress (userId, profileId, mediaId, createdAt, updatedAt) VALUES (1, {id}, 'm', '', '');"
            ))
            .unwrap();
        }
        let db = Arc::new(Mutex::new(c));
        World {
            db: db.clone(),
            fake: Fake {
                db,
                told: Mutex::default(),
                defaults: defaults.clone(),
                is_ready: AtomicBool::new(true),
                fails: Mutex::default(),
                writes_late: AtomicBool::new(false),
            },
            turn: Turn::default(),
            now: Arc::new(AtomicU64::new(now)),
        }
    }

    /// The four profiles that most cases begin with; the first is active.
    fn usual() -> World {
        let all = cases();
        World::new(&all["base"], all["now"].as_u64().unwrap(), &all["defaults"])
    }

    fn ask_as(&self, user: i64, method: &str, path: &str, body: &str) -> Said {
        fn sendable<T: Send>(future: T) -> T {
            future
        }
        let now = self.now.clone();
        let x = Ctx {
            db: self.db.clone(),
            key: KEY,
            clock: Arc::new(move || now.load(Ordering::Relaxed)),
            outside: &self.fake,
            turn: &self.turn,
        };
        let who = Admin {
            user: Some(user),
            ip: "203.0.113.5".into(),
            agent: None,
        };
        let asked = Asked {
            method: method.parse().unwrap(),
            path: path.into(),
            query: None,
            body: bytes::Bytes::from(body.to_string()),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(sendable(answer(asked, &who, &x)))
    }

    fn ask(&self, method: &str, path: &str, body: Value) -> Said {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        self.ask_as(1, method, path, &body)
    }

    fn run(&self, sql: &str) {
        self.db.lock().unwrap().execute_batch(sql).unwrap();
    }

    fn told(&self) -> Vec<String> {
        std::mem::take(&mut self.fake.told.lock().unwrap())
    }

    fn later(&self, ms: u64) {
        self.now.fetch_add(ms, Ordering::Relaxed);
    }

    fn opened(&self, id: i64) -> Value {
        let c = self.db.lock().unwrap();
        let config = row(&c, id).unwrap().unwrap().opened(&KEY).unwrap();
        serde_json::from_str(&config.to_json()).unwrap()
    }

    /// As the generator writes them down.
    fn tables(&self) -> Value {
        let c = self.db.lock().unwrap();
        let profiles = rows(&c, "id").unwrap();
        let profiles = profiles.iter().map(|p| {
            let config = p.opened(&KEY).unwrap().to_json();
            json!({
                "id": p.id, "name": p.name, "description": p.description,
                "config": serde_json::from_str::<Value>(&config).unwrap(),
                "isActive": i64::from(p.is_active), "isEnabled": i64::from(p.is_enabled),
                "createdAt": p.created_at, "updatedAt": p.updated_at,
            })
        });
        let profiles: Vec<_> = profiles.collect();
        let mut statement = c
            .prepare("SELECT key, value FROM system_config ORDER BY key")
            .unwrap();
        let config = statement
            .query_map([], |r| {
                let value: String = r.get(1)?;
                let value: Value = serde_json::from_str(&value).unwrap();
                Ok(json!({ "key": r.get::<_, String>(0)?, "value": value }))
            })
            .unwrap();
        let config: Vec<_> = config.map(Result::unwrap).collect();
        let mut kept = json!({});
        for table in [
            "channels",
            "genres",
            "epg_cache",
            "content_cache",
            "user_progress",
        ] {
            let sql = format!("SELECT DISTINCT profileId FROM {table} ORDER BY profileId");
            let mut statement = c.prepare(&sql).unwrap();
            let ids = statement.query_map([], |r| r.get::<_, i64>(0)).unwrap();
            kept[table] = json!(ids.map(Result::unwrap).collect::<Vec<_>>());
        }
        json!({ "config_profiles": profiles, "system_config": config, "kept": kept })
    }
}

/// Node's answer as Rust gives it: the MAC covered, no tokens; a stamp is only a stamp.
fn as_here(value: &mut Value) {
    match value {
        Value::Array(all) => all.iter_mut().for_each(as_here),
        Value::Object(fields) => {
            if let Some(Value::String(mac)) = fields.get_mut("mac")
                && !mac.is_empty()
            {
                *mac = format!("{}••:••{}", &mac[..9], &mac[14..]);
            }
            if let Some(Value::String(hash)) = fields.get_mut("hash") {
                assert_eq!(hash.len(), 64);
                hash.clear();
            }
            if fields.get("description") == Some(&Value::Null) {
                fields.remove("description");
            }
            fields.values_mut().for_each(as_here);
        }
        _ => {}
    }
}

/// What Node leaves behind and Rust does not: an edited or deleted profile's opened titles, and a deleted one's own keys.
fn without_leftovers(after: &mut Value, method: &str, path: &str) {
    let id = path.strip_prefix("/api/profiles/");
    let Some(id) = id.and_then(|id| id.parse::<i64>().ok()) else {
        return;
    };
    let is_in = |list: &Value| list.as_array().unwrap().contains(&json!(id));
    if is_in(&after["kept"]["channels"]) {
        return;
    }
    let opened = after["kept"]["content_cache"].as_array_mut().unwrap();
    opened.retain(|whose| *whose != id);
    if method == "DELETE" {
        let own = [format!("epg_empty_{id}"), format!("title_words_{id}")];
        let rows = after["system_config"].as_array_mut().unwrap();
        rows.retain(|row| !own.iter().any(|key| row["key"] == key.as_str()));
    }
}

#[test]
fn every_case_is_answered_and_stored_as_node_does_it() {
    let all = cases();
    let now = all["now"].as_u64().unwrap();
    let mut count = 0;
    for case in all["cases"].as_array().unwrap() {
        let text = |field: &str| case[field].as_str().unwrap();
        let (name, method, path) = (text("name"), text("method"), text("path"));
        let before = case.get("before").unwrap_or(&all["base"]);
        let world = World::new(before, now, &all["defaults"]);
        assert_eq!(world.tables(), *before, "{name}");
        let user = if text("who") == "admin" { 1 } else { 2 };
        let body = case.get("body").map(Value::to_string).unwrap_or_default();
        let said = world.ask_as(user, method, path, &body);

        let mut ours: Value = serde_json::from_str(&said.json).unwrap();
        let mut nodes = case["json"].clone();
        if ours.get("defaults").is_some() {
            ours["defaults"] = json!("<defaults>");
        }
        // Ours is covered already, and has no second cover.
        assert!(!said.json.contains(MAC), "{name}");
        as_here(&mut nodes);
        if let Some(hash) = ours.get_mut("hash") {
            assert_eq!(hash.as_str().unwrap().len(), 64);
            *hash = json!("");
        }
        without_empty_description(&mut ours);
        assert_eq!(
            (said.status, ours),
            (case["status"].as_u64().unwrap() as u16, nodes),
            "{name}"
        );

        let mut after = case.get("after").unwrap_or(before).clone();
        without_leftovers(&mut after, method, path);
        let mut stored = world.tables();
        if path.ends_with("/activate") {
            // Node gives every row the time of a switch.
            for table in [&mut after, &mut stored] {
                for row in table["config_profiles"].as_array_mut().unwrap() {
                    row["updatedAt"] = Value::Null;
                }
            }
        }
        assert_eq!(stored, after, "{name}");

        let events = said.after.iter().filter(|a| matches!(a, After::Event(_)));
        let is_change = method != "GET" && said.status < 300;
        assert_eq!(events.count(), usize::from(is_change), "{name}");
        assert!(is_change || said.after.is_empty(), "{name}");
        count += 1;
    }
    assert!(count > 80, "only {count} cases");
}

fn without_empty_description(value: &mut Value) {
    match value {
        Value::Array(all) => all.iter_mut().for_each(without_empty_description),
        Value::Object(fields) => {
            if fields.get("description") == Some(&Value::Null) {
                fields.remove("description");
            }
            fields.values_mut().for_each(without_empty_description);
        }
        _ => {}
    }
}

#[test]
fn an_edit_of_the_active_one_is_followed_in_order() {
    let world = World::usual();
    world.fake.writes_late.store(true, Ordering::Relaxed);
    let said = world.ask("POST", "/api/config", json!({ "playCensored": true }));
    assert_eq!(world.told(), ["take 1"]);
    assert!(matches!(
        said.after[..],
        [After::Event(_), After::Profile(1), After::Config]
    ));
    // Also what the old provider's work wrote until it was stopped is gone.
    assert_eq!(world.tables()["kept"]["channels"], json!([2, 3, 4]));
    assert_eq!(world.tables()["kept"]["user_progress"], json!([1, 2, 3, 4]));
    // Another name is no change of the provider.
    let said = world.ask("PUT", "/api/profiles/1", json!({ "name": "One" }));
    assert!(matches!(said.after[..], [After::Event(_)]));
    let said = world.ask(
        "PUT",
        "/api/profiles/2",
        json!({ "config": { "hostname": "x.invalid" } }),
    );
    assert!(matches!(said.after[..], [After::Event(_)]));
    assert_eq!(world.told(), [""; 0]);
}

#[test]
fn a_second_click_does_not_take_the_provider_twice() {
    let world = World::usual();
    let activate = || world.ask("POST", "/api/profiles/2/activate", Value::Null);
    let first = activate();
    assert_eq!(first.after.len(), 3);
    world.later(2000);
    let second = activate();
    assert_eq!((second.status, second.after.len()), (200, 0));
    let hash = |said: &Said| serde_json::from_str::<Value>(&said.json).unwrap()["hash"].take();
    assert_eq!(hash(&first), hash(&second));
    assert_eq!(world.told(), ["take 2"]);
    // Later it is an admin's wish to try again.
    world.later(AGAIN_MS);
    activate();
    assert_eq!(world.told(), ["take 2"]);

    world.later(AGAIN_MS);
    let save = |groups: u16| world.ask("POST", "/api/config", json!({ "groups": [groups] }));
    for (sent, told) in [(1, 1), (1, 0), (2, 1), (1, 1), (1, 0)] {
        assert_eq!(save(sent).status, 200);
        assert_eq!(world.told().len(), told);
    }
    // There and back is two switches.
    for id in [1, 2] {
        world.ask("POST", &format!("/api/profiles/{id}/activate"), Value::Null);
    }
    assert_eq!(world.told(), ["take 1", "take 2"]);

    // What was just taken has nothing to forget; the rows go each time.
    let clear = || world.ask("POST", "/api/clear-cache", Value::Null).status;
    assert_eq!((clear(), world.told().len()), (200, 0));
    world.later(AGAIN_MS);
    assert_eq!((clear(), clear()), (200, 200));
    assert_eq!(world.told(), ["forget"]);
}

#[test]
fn a_provider_that_cannot_be_taken_is_said_and_tried_again() {
    let world = World::usual();
    *world.fake.fails.lock().unwrap() = Some("mac does not open".into());
    let said = world.ask("POST", "/api/profiles/2/activate", Value::Null);
    assert_eq!((said.status, said.after.len()), (200, 3));
    assert!(said.json.contains("cannot be asked yet: mac does not open"));
    world.ask("POST", "/api/profiles/2/activate", Value::Null);
    assert_eq!(world.told(), ["take 2", "take 2"]);
}

#[test]
fn nothing_is_changed_before_a_provider_can_be_taken() {
    let world = World::usual();
    let before = world.tables();
    world.fake.is_ready.store(false, Ordering::Relaxed);
    for (path, body) in [
        ("/api/profiles/2/activate", Value::Null),
        ("/api/config", json!({ "port": 1 })),
    ] {
        assert_eq!(world.ask("POST", path, body).status, 503);
    }
    assert_eq!(world.tables(), before);
}

#[test]
fn no_id_range_is_guessed() {
    let world = World::usual();
    for odd in ["[1]", "not json", r#"{"1":"x"}"#, r#"{"1":0,"3":-1}"#] {
        let sql = "UPDATE system_config SET value = ?1 WHERE key = 'profile_id_slots'";
        world.db.lock().unwrap().execute(sql, [odd]).unwrap();
        let said = world.ask("POST", "/api/profiles/2/activate", Value::Null);
        assert_eq!((said.status, said.after.len()), (500, 0), "{odd}");
    }
    assert_eq!(world.told(), [""; 0]);
    let sql = "SELECT id FROM config_profiles WHERE isActive = 1";
    let id: i64 = world
        .db
        .lock()
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap();
    assert_eq!(id, 1);
}

#[test]
fn what_the_page_was_shown_saves_as_it_was() {
    let world = World::usual();
    let before = world.tables();
    for id in 1..=4 {
        let shown = world.ask("GET", &format!("/api/profiles/{id}"), Value::Null);
        let shown: Value = serde_json::from_str(&shown.json).unwrap();
        let sent = json!({ "config": shown["config"] });
        let said = world.ask("PUT", &format!("/api/profiles/{id}"), sent);
        assert_eq!(said.status, 200, "{}", said.json);
        assert!(!said.json.contains(MAC));
        assert_eq!(
            world.opened(id),
            before["config_profiles"][id as usize - 1]["config"]
        );
        // A copy has all of it, too.
        let name = format!("Copy {id}");
        let sent = json!({ "name": name, "config": shown["config"] });
        let said = world.ask("POST", "/api/profiles", sent);
        assert_eq!(said.status, 201, "{}", said.json);
        let copy: Value = serde_json::from_str(&said.json).unwrap();
        assert_eq!(world.opened(copy["id"].as_i64().unwrap()), world.opened(id));
    }
    // The form of the active one: all of the configuration.
    let shown = world.ask("GET", "/api/config", Value::Null);
    let sent = serde_json::from_str(&shown.json).unwrap();
    assert_eq!(world.ask("POST", "/api/config", sent).status, 200);
    assert_eq!(world.opened(1)["mac"], MAC);
    // The cover of another one's MAC is no MAC.
    let sent = json!({ "mac": "00:1A:79:••:••:11", "password": HIDDEN });
    assert_eq!(world.ask("POST", "/api/config", sent).status, 400);
    assert_eq!(world.opened(1)["mac"], MAC);
}

#[test]
fn a_copy_of_one_of_two_that_look_the_same_is_refused() {
    let world = World::usual();
    let mut twin = world.opened(1);
    twin["mac"] = json!("00:1A:79:0C:0D:4F");
    let said = world.ask(
        "POST",
        "/api/profiles",
        json!({ "name": "Twin", "config": twin }),
    );
    let shown: Value = serde_json::from_str(&said.json).unwrap();
    let sent = json!({ "name": "Copy", "config": shown["config"] });
    let said = world.ask("POST", "/api/profiles", sent);
    assert_eq!(said.status, 400);
    assert!(said.json.contains("look like this one"));
}

#[test]
fn a_credential_that_does_not_open_outlives_an_edit() {
    let world = World::usual();
    let foreign = json!({ "password": "w9", "mac": MAC, "hostname": "x.invalid" });
    let foreign = seal(&object(&foreign), &[9; 32]).unwrap();
    let sql = "UPDATE config_profiles SET config = ?1 WHERE id = 2";
    let stored = foreign.to_json();
    world.db.lock().unwrap().execute(sql, [&stored]).unwrap();
    let said = world.ask("GET", "/api/profiles/2", Value::Null);
    assert!(!said.json.contains("enc:"));
    // An older page has it as empty.
    let sent =
        json!({ "config": { "password": "", "mac": "", "hostname": "x.invalid", "port": 80 } });
    assert_eq!(world.ask("PUT", "/api/profiles/2", sent).status, 200);
    let c = world.db.lock().unwrap();
    let kept = row(&c, 2).unwrap().unwrap().config.unwrap();
    assert_eq!(kept.get("password"), foreign.get("password"));
    assert_eq!(kept.get("mac"), foreign.get("mac"));
    assert_eq!(kept.get("port"), Some("80"));
}

#[test]
fn odd_requests_are_refused() {
    let world = World::usual();
    let before = world.tables();
    for (method, path, body, status) in [
        ("POST", "/api/profiles", "", 400),
        ("POST", "/api/profiles", "[]", 400),
        ("PUT", "/api/profiles/2", "{\"name\":", 400),
        ("PUT", "/api/profiles/2", "{\"isEnabled\":\"no\"}", 400),
        ("PUT", "/api/profiles/2", "{\"description\":5}", 400),
        ("PUT", "/api/profiles/2", "{\"config\":[]}", 400),
        ("PUT", "/api/profiles/x", "{}", 404),
        ("POST", "/api/profiles/x/activate", "", 400),
        ("POST", "/api/config", "", 400),
        ("PUT", "/api/admin/title-words/2", "", 400),
        ("PUT", "/api/admin/title-words/2", "{", 400),
        ("POST", "/api/profiles/2/other", "", 404),
    ] {
        let said = world.ask_as(1, method, path, body);
        assert_eq!(
            (said.status, said.after.len()),
            (status, 0),
            "{method} {path} {body}"
        );
    }
    let long = json!({ "name": "n".repeat(MOST_NAME + 1) });
    assert_eq!(world.ask("PUT", "/api/profiles/2", long).status, 400);
    assert_eq!(world.tables(), before);
}

#[test]
fn a_deleted_profile_takes_its_due_guides_along() {
    let world = World::usual();
    let marks = || {
        let rows = world.tables()["system_config"].take();
        let mut keys: Vec<String> = (rows.as_array().unwrap().iter())
            .filter_map(|row| row["key"].as_str())
            .filter(|key| key.starts_with("epg_due_"))
            .map(str::to_string)
            .collect();
        keys.sort();
        keys
    };
    world.run(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES
           ('epg_due_2_7', 'true', '', ''), ('epg_due_2_8', 'true', '', ''), ('epg_due_22_7', 'true', '', '')",
    );
    assert_eq!(marks().len(), 3);
    let said = world.ask("DELETE", "/api/profiles/2", Value::Null);
    assert_eq!(said.status, 200, "{}", said.json);
    assert_eq!(marks(), ["epg_due_22_7"], "another profile's stay");
}

#[test]
fn a_start_has_a_profile_and_seals_what_is_open() {
    let world = World::usual();
    world.run("DELETE FROM config_profiles; DELETE FROM system_config;");
    let config = object(&json!({ "hostname": "h.invalid", "password": "a word in the open" }));
    let start = || {
        let mut c = world.db.lock().unwrap();
        let tx = c.transaction().unwrap();
        let is_new = first_profile(&tx, &config, &KEY, 0).unwrap();
        let count = seal_all(&tx, &KEY, 0).unwrap();
        tx.commit().unwrap();
        (is_new, count)
    };
    assert_eq!(start(), (true, 0));
    assert_eq!(start(), (false, 0));
    let slots = &world.tables()["system_config"][0]["value"];
    assert_eq!(slots.as_object().unwrap().values().next(), Some(&json!(0)));
    world.run(r#"UPDATE config_profiles SET config = '{"hostname":"h.invalid","password":"a word in the open"}'"#);
    assert_eq!(start(), (false, 1));
    let sql = "SELECT config FROM config_profiles";
    let stored: String = world
        .db
        .lock()
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap();
    assert!(!stored.contains("a word in the open"));
}

#[test]
fn a_secret_does_not_follow_a_new_address() {
    let world = World::usual();
    let before = world.tables();
    let shown = |id: i64| -> Value {
        let said = world.ask("GET", &format!("/api/profiles/{id}"), Value::Null);
        serde_json::from_str::<Value>(&said.json).unwrap()["config"].take()
    };
    let moved = |id: i64| {
        let mut config = shown(id);
        config["hostname"] = json!("elsewhere.invalid");
        config
    };
    for (method, path, body) in [
        ("PUT", "/api/profiles/1", json!({ "config": moved(1) })),
        ("PUT", "/api/profiles/2", json!({ "config": moved(2) })),
        (
            "POST",
            "/api/profiles",
            json!({ "name": "New", "config": moved(1) }),
        ),
        (
            "POST",
            "/api/profiles",
            json!({ "name": "New", "config": moved(2) }),
        ),
        // Only what changes, as another program may send it.
        (
            "POST",
            "/api/config",
            json!({ "hostname": "elsewhere.invalid" }),
        ),
        ("POST", "/api/config", json!({ "port": 81 })),
    ] {
        let said = world.ask(method, path, body);
        assert_eq!(said.status, 400, "{method} {path}");
        assert!(
            said.json.contains("again for the new address"),
            "{}",
            said.json
        );
    }
    assert_eq!(world.tables(), before);
    let mut config = moved(1);
    config["mac"] = json!(MAC);
    let said = world.ask("PUT", "/api/profiles/1", json!({ "config": config }));
    assert_eq!(said.status, 200);
    assert_eq!(world.opened(1)["password"], "");
}

#[test]
fn a_change_says_that_the_provider_cannot_be_asked() {
    let world = World::usual();
    *world.fake.fails.lock().unwrap() = Some("mac does not open".into());
    let config = json!({ "config": world.opened(1) });
    let said = world.ask("PUT", "/api/profiles/1", config);
    assert_eq!(said.status, 200);
    let said: Value = serde_json::from_str(&said.json).unwrap();
    assert_eq!(said["id"], 1);
    let message = said["message"].as_str().unwrap();
    assert!(message.contains("cannot be asked yet: mac does not open"));
}
