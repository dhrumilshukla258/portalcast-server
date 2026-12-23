//! admin_users.rs: every case in rust/tests/cases/admin-users.json (gen-admin-users.ts), and what must never
//! happen, whoever clicks what and when.

use super::*;
use crate::route_gate::is_over;
use portalcast_base::testing::fill;
use serde_json::{Map, json};
use std::sync::Barrier;

/// Few, for speed.
const QUICK: u32 = 1000;
const NOW: u64 = 1_797_933_600_250;
const TABLES: [&str; 6] = [
    "users",
    "refresh_tokens",
    "device_codes",
    "user_progress",
    "user_list",
    "subtitle_choices",
];
const ADMINS: &str = "SELECT COUNT(*) FROM users WHERE role = 'admin' AND isActive";

fn database() -> Mutex<Connection> {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch(include_str!("../../../schema/schema.sql"))
        .unwrap();
    Mutex::new(c)
}

fn who(user: Option<i64>) -> Admin {
    Admin {
        user,
        ip: "127.0.0.1".into(),
        agent: Some("an app".into()),
    }
}

fn secret() -> Secret {
    Secret::from_value("a secret of the tests")
}

/// A method, what follows /api/admin/, and a body.
type Request<'a> = (&'a str, &'a str, &'a Value);

fn send(db: &Mutex<Connection>, who: &Admin, request: Request, x: &Ctx) -> Said {
    let (method, to, body) = request;
    let path = format!("/api/admin/{to}");
    match Asked::read(&method.parse().unwrap(), &path, body) {
        Ok(asked) => answer(db, &asked, who, x),
        Err(refused) => refused.into(),
    }
}

fn ask(db: &Mutex<Connection>, user: Option<i64>, request: Request) -> Said {
    let secret = secret();
    let now = || NOW;
    let x = Ctx {
        secret: &secret,
        now: &now,
        figures: Figures::default(),
        iterations: QUICK,
    };
    send(db, &who(user), request, &x)
}

/// Every row as the recording holds it: without the columns that hold nothing.
fn rows(db: &Mutex<Connection>) -> Value {
    use rusqlite::types::Value as Sql;
    let c = db.lock().unwrap();
    let mut out = Map::new();
    for table in TABLES {
        let mut statement = c
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let names: Vec<String> = statement.column_names().map(String::from).collect();
        let all: Vec<Value> = statement
            .query_map([], |r| {
                let mut row = Map::new();
                for (at, name) in names.iter().enumerate() {
                    let value: Value = match r.get(at)? {
                        Sql::Null => continue,
                        Sql::Integer(n) => n.into(),
                        // A whole number in a FLOAT column, as JavaScript writes it.
                        Sql::Real(f) if f.fract() == 0.0 => (f as i64).into(),
                        Sql::Real(f) => f.into(),
                        Sql::Text(text) => text.into(),
                        Sql::Blob(_) => "bytes".into(),
                    };
                    row.insert(name.clone(), value);
                }
                Ok(Value::Object(row))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        out.insert(table.into(), all.into());
    }
    Value::Object(out)
}

/// The recording leaves out the columns that hold nothing, and the schema would put its default there (role "user",
/// active): where an account has no role or no isActive, Node stored null, so it is filled in as null.
fn with_nulls(before: &Value) -> Value {
    let mut tables = before.clone();
    for user in tables["users"].as_array_mut().unwrap() {
        let user = user.as_object_mut().unwrap();
        for column in ["role", "isActive"] {
            user.entry(column).or_insert(Value::Null);
        }
    }
    tables
}

/// What is new and never the same is written as the recording writes it.
fn normalise(rows: &mut Value, before: &Value, password: &str) {
    let known: Vec<&str> = before["users"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|user| user["passwordHash"].as_str())
        .collect();
    for user in rows["users"].as_array_mut().unwrap() {
        let Some(hash) = user["passwordHash"].as_str() else {
            continue;
        };
        if known.contains(&hash) {
            continue;
        }
        let salt = user["salt"].as_str().unwrap();
        assert_eq!(crate::password::verify(password, hash, salt), Some(true));
        user["passwordHash"] = "<new>".into();
        user["salt"] = "<new>".into();
    }
    for token in rows["refresh_tokens"].as_array_mut().unwrap() {
        if token["tokenHash"].as_str().unwrap().len() == 64 {
            token["tokenHash"] = "<new>".into();
            token["family"] = "<new>".into();
        }
    }
}

#[test]
fn answers_and_rows_are_the_recorded_ones() {
    let data: Value =
        serde_json::from_str(include_str!("../../../tests/cases/admin-users.json")).unwrap();
    let secret = Secret::from_value(data["secret"].as_str().unwrap());
    let recorded_at = data["now"].as_u64().unwrap();
    let now = || recorded_at;
    let count = |key: &str| usize::try_from(data[key].as_u64().unwrap()).unwrap();
    let x = Ctx {
        secret: &secret,
        now: &now,
        figures: Figures {
            devices: count("devices"),
            streams: count("streams"),
        },
        iterations: QUICK,
    };
    let mut answered = 0;
    for case in data["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let db = database();
        fill(&db.lock().unwrap(), &with_nulls(&case["before"]));
        let to = case["path"].as_str().unwrap();
        let to = to.strip_prefix("/api/admin/").unwrap();
        let request = (case["method"].as_str().unwrap(), to, &case["body"]);
        let said = send(&db, &who(case["who"].as_i64()), request, &x);

        let want = &case["answer"];
        let mut json = said.json.clone();
        if let Some(tokens) = want.get("tokens") {
            let given: Value = serde_json::from_str(&json).unwrap();
            for (key, kind) in [("accessToken", "access"), ("refreshToken", "refresh")] {
                let token = given[key].as_str().unwrap();
                let mut payload = secret.verify(token, recorded_at / 1000).unwrap();
                let fields = payload.as_object_mut().unwrap();
                fields.remove("jti");
                fields.remove("fam");
                assert_eq!(payload, tokens[kind], "{name}");
                json = json.replace(token, &format!("<{kind}>"));
            }
        }
        assert_eq!(want["status"], said.status, "{name}: {json}");
        if name == "list, odd rows" {
            // Preferences with escapes JavaScript would write otherwise: the same, but their keys are sorted
            // (admin_users.rs `preferences`).
            let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
            assert_eq!(read(want["json"].as_str().unwrap()), read(&json), "{name}");
        } else {
            assert_eq!(want["json"], json, "{name}");
        }

        let mut after = rows(&db);
        let password = case["body"]["password"].as_str().unwrap_or("");
        normalise(&mut after, &case["before"], password);
        let want = case.get("after").unwrap_or(&case["before"]);
        for table in TABLES {
            assert_eq!(after[table], want[table], "{name}: {table}");
        }
        let letters = said.after.iter().filter(|a| matches!(a, After::Letter(_)));
        let recorded = case["letters"].as_array().unwrap().len();
        assert_eq!(letters.count(), recorded, "{name}: letters");
        let is_changed = case.get("after").is_some();
        assert_eq!(!said.after.is_empty(), is_changed, "{name}: what follows");
        answered += 1;
    }
    assert_eq!(answered, 63);
}

fn add(db: &Mutex<Connection>, id: i64, role: &str, is_active: bool) {
    db.lock()
        .unwrap()
        .execute(
            "INSERT INTO users (id, email, name, role, isActive, passwordHash, salt, createdAt, updatedAt) \
             VALUES (?1, 'person' || ?1 || '@example.org', 'Person', ?2, ?3, 'inside-hash', 'inside-salt', '', '')",
            params![id, role, is_active],
        )
        .unwrap();
}

fn run(db: &Mutex<Connection>, sql: &str) {
    db.lock().unwrap().execute_batch(sql).unwrap();
}

fn number(db: &Mutex<Connection>, sql: &str) -> i64 {
    let c = db.lock().unwrap();
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// From every state three accounts can be in, whoever asks for whatever: what holds for one step holds for
/// any number of them.
#[test]
fn no_step_takes_the_last_admin() {
    let states = [
        ("admin", true),
        ("admin", false),
        ("user", true),
        ("user", false),
    ];
    let steps = [
        ("PUT", json!({ "isActive": false })),
        ("PUT", json!({ "role": "user" })),
        ("PUT", json!({ "role": "user", "isActive": true })),
        ("PUT", json!({ "role": "admin", "isActive": false })),
        ("DELETE", Value::Null),
    ];
    let db = database();
    let mut taken = 0;
    for start in 0..64_usize {
        let three = [states[start % 4], states[start / 4 % 4], states[start / 16]];
        if !three.contains(&("admin", true)) {
            continue;
        }
        for user in [None, Some(1), Some(2), Some(3)] {
            for id in 1..=3 {
                for (method, body) in &steps {
                    run(&db, "DELETE FROM users");
                    for (id, (role, is_active)) in (1..).zip(three) {
                        add(&db, id, role, is_active);
                    }
                    let said = ask(&db, user, (method, &format!("users/{id}"), body));
                    taken += i32::from(said.status == 200);
                    let left = number(&db, ADMINS);
                    assert!(left > 0, "{three:?} {user:?} {id} {method} {body}");
                }
            }
        }
    }
    assert!(taken > 500, "{taken}");
}

#[test]
fn two_admins_at_once_leave_one() {
    let folder = crate::db::test_folder().join(format!("pc-admin-users-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for round in 0..9 {
        let file = folder.join(format!("{round}.db"));
        let open = || {
            let c = crate::db::for_tests(&file);
            c.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
            Mutex::new(c)
        };
        let (one, two) = (open(), open());
        run(&one, include_str!("../../../schema/schema.sql"));
        add(&one, 1, "admin", true);
        add(&one, 2, "admin", true);
        let (method, body) = match round % 3 {
            0 => ("PUT", json!({ "isActive": false })),
            1 => ("PUT", json!({ "role": "user" })),
            _ => ("DELETE", Value::Null),
        };
        let start = Barrier::new(2);
        let mut statuses = std::thread::scope(|s| {
            let first = s.spawn(|| {
                start.wait();
                ask(&one, Some(1), (method, "users/2", &body)).status
            });
            let second = s.spawn(|| {
                start.wait();
                ask(&two, Some(2), (method, "users/1", &body)).status
            });
            [first.join().unwrap(), second.join().unwrap()]
        });
        statuses.sort_unstable();
        assert_eq!(statuses, [200, 403]);
        assert_eq!(number(&one, ADMINS), 1);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A change and the end of the sign-ins are stored together or not at all.
#[test]
fn half_a_change_is_none() {
    for (method, body) in [
        ("PUT", json!({ "isActive": false })),
        ("PUT", json!({ "role": "admin" })),
        ("PUT", json!({ "password": "a new one" })),
        ("DELETE", Value::Null),
    ] {
        let db = database();
        add(&db, 1, "admin", true);
        add(&db, 2, "user", true);
        run(
            &db,
            "INSERT INTO refresh_tokens (tokenHash, userId, family, expiresAt, createdAt, updatedAt) VALUES ('t', 2, 'f', '', '', '');
             CREATE TRIGGER fails BEFORE UPDATE ON refresh_tokens BEGIN SELECT RAISE(ABORT, 'no'); END;",
        );
        let before = rows(&db);
        let said = ask(&db, Some(1), (method, "users/2", &body));
        assert_eq!(said.status, 500);
        assert_eq!(said.json, r#"{"error":"Internal Server Error"}"#);
        assert!(said.after.is_empty());
        assert_eq!(rows(&db), before);
    }
}

/// A sign-in made while the password was hashed or the database was busy is over too.
#[test]
fn sign_ins_end_when_the_change_is_stored() {
    let db = database();
    add(&db, 1, "admin", true);
    let clock = std::cell::Cell::new(NOW);
    let now = || {
        clock.set(clock.get() + 5000);
        clock.get()
    };
    let secret = secret();
    let x = Ctx {
        secret: &secret,
        now: &now,
        figures: Figures::default(),
        iterations: QUICK,
    };
    let body = json!({ "password": "a new one" });
    let said = send(&db, &who(Some(1)), ("PUT", "users/1", &body), &x);
    let ended = number(
        &db,
        "SELECT CAST(strftime('%s', substr(signInsEndedAt, 1, 19)) AS INTEGER) FROM users",
    );
    let ended = u64::try_from(ended).ok();
    assert_eq!(ended, Some((NOW + 5000) / 1000));
    let meanwhile = json!({ "exp": (NOW + 5000) / 1000 + ACCESS_S });
    assert!(is_over(&meanwhile, ended));
    // Their new one is not, although it was made in that second.
    let given: Value = serde_json::from_str(&said.json).unwrap();
    let token = given["accessToken"].as_str().unwrap();
    let payload = secret.verify(token, NOW / 1000).unwrap();
    assert!(!is_over(&payload, ended));
    let live = "SELECT COUNT(*) FROM refresh_tokens WHERE revokedAt IS NULL";
    assert_eq!(number(&db, live), 1);
}

#[test]
fn nothing_secret_goes_out() {
    let db = database();
    for id in 1..=3 {
        add(&db, id, "admin", id != 3);
    }
    run(
        &db,
        "UPDATE users SET resetToken = 'inside-reset', openSubtitlesUsername = 'inside-name', openSubtitlesPasswordEnc = 'inside-1', \
         openSubtitlesApiKeyEnc = 'inside-2', subdlApiKeyEnc = 'inside-3', jellyfinUserId = 'inside-4', jellyfinTokenEnc = 'inside-5'",
    );
    let mut events = Vec::new();
    for (method, to, body) in [
        ("GET", "stats", Value::Null),
        ("GET", "users", Value::Null),
        (
            "POST",
            "users",
            json!({ "email": "new@example.org", "name": "New", "password": "inside-new" }),
        ),
        (
            "PUT",
            "users/2",
            json!({ "name": "Other", "role": "user", "password": "inside-new" }),
        ),
        ("PUT", "users/3", json!({ "isActive": true })),
        ("PUT", "users/1", json!({ "password": "inside-new" })),
        ("DELETE", "users/2", Value::Null),
    ] {
        let said = ask(&db, Some(1), (method, to, &body));
        assert_eq!(said.status, 200, "{method} {to}");
        for word in ["inside", "\"salt\"", "passwordHash", "resetToken"] {
            assert!(!said.json.contains(word), "{method} {to}: {word}");
        }
        for after in said.after {
            if let After::Event(event) = after {
                assert_eq!((event.kind.as_str(), event.user_id), (CHANGED, Some(1)));
                events.push(event.detail.unwrap());
            }
        }
    }
    let want = [
        "user 4 added",
        "user 2 changed: name, role, password",
        "user 3 changed: isActive",
        "user 1 changed: password",
        "user 2 deleted",
    ];
    assert_eq!(events, want);
}

/// What others see first counts what everybody watched: whoever is deleted takes theirs out of it, and the Homes that
/// apps keep must go.
#[test]
fn a_deleted_accounts_history_is_followed_up() {
    let delete = |rows: &str| {
        let db = database();
        add(&db, 1, "admin", true);
        add(&db, 2, "user", true);
        run(&db, rows);
        let said = ask(&db, Some(1), ("DELETE", "users/2", &Value::Null));
        assert_eq!(said.status, 200);
        said.after.into_iter().find_map(|after| match after {
            After::HistoryGone {
                user,
                profiles,
                watched,
            } => Some((user, profiles, watched)),
            _ => None,
        })
    };
    let row = |user: i64, profile: i64, completed: i64, meta: &str| {
        format!(
            "INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) \
             VALUES ({user}, {profile}, 'm{completed}', 60, {completed}, '{meta}', '2026-12-22 10:00:00.000 +00:00', '2026-12-22 10:00:00.000 +00:00');"
        )
    };
    assert_eq!(delete(""), None);
    assert_eq!(delete(&row(1, 1, 1, "{}")), None, "somebody else's");
    let begun = r#"{"progressPercent":3}"#;
    assert_eq!(delete(&row(2, 1, 0, begun)), Some((2, vec![1], false)));
    let on_two = row(2, 1, 0, begun) + &row(2, 4, 1, "{}");
    assert_eq!(delete(&on_two), Some((2, vec![1, 4], true)));
}

/// Whose streams end, and by which changes.
#[test]
fn streams_end_with_the_account_or_its_password() {
    let all = || vec!["person2@example.org".to_string(), "user:2".to_string()];
    for (method, body, ends) in [
        ("PUT", json!({ "isActive": false }), true),
        ("PUT", json!({ "password": "a new one" }), true),
        ("DELETE", Value::Null, true),
        ("PUT", json!({ "isActive": true }), false),
        ("PUT", json!({ "name": "Other", "role": "admin" }), false),
    ] {
        let db = database();
        add(&db, 1, "admin", true);
        add(&db, 2, "user", true);
        let said = ask(&db, Some(1), (method, "users/2", &body));
        assert_eq!(said.status, 200);
        let ended = said.after.into_iter().find_map(|after| match after {
            After::StreamsEnd(viewers) => Some(viewers),
            _ => None,
        });
        assert_eq!(ended, ends.then(all), "{method} {body}");
    }
}

#[test]
fn preferences_of_any_kind_are_json() {
    for (stored, want) in [
        (None, "null"),
        (Some(""), "null"),
        (Some("{broken"), "null"),
        (Some(r#"{"b":1,"a":2}"#), r#"{"b":1,"a":2}"#),
        (Some(r#""{\"a\":1}""#), r#"{"a":1}"#),
        (Some(r#""words""#), r#""words""#),
        // Nothing js_json.rs can be sure of, but JSON.
        (Some(r#"{"a":1,"a":2}"#), r#"{"a":2}"#),
    ] {
        assert_eq!(preferences(stored), want, "{stored:?}");
    }
}

#[test]
fn only_a_password_needs_a_turn() {
    let hashes = |method: &str, to: &str, body: &Value| {
        let asked = Asked::read(&method.parse().unwrap(), &format!("/api/admin/{to}"), body);
        asked.map(|asked| asked.hashes()).map_err(|r| r.status)
    };
    let password = json!({ "password": "a new one" });
    assert_eq!(hashes("GET", "users", &Value::Null), Ok(false));
    assert_eq!(hashes("PUT", "users/2", &json!({ "name": "B" })), Ok(false));
    assert_eq!(hashes("PUT", "users/2", &password), Ok(true));
    assert_eq!(hashes("PUT", "users/-2", &password), Err(404));
    assert_eq!(
        hashes("PUT", "users/99999999999999999999", &password),
        Err(404)
    );
    assert_eq!(hashes("PUT", "users/2", &json!([])), Err(400));
    assert_eq!(hashes("POST", "users", &Value::Null), Err(400));
}
