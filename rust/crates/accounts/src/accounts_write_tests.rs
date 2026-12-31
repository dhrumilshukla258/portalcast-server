//! accounts_write.rs: every case in rust/tests/cases/accounts.json (Node's own outcomes,
//! gen-accounts.ts), and what it does better than Node.

use super::*;
use crate::mail::tests::{assert_same, token_of, words};
use crate::secret::Secret;
use serde_json::json;

const IP: &str = "127.0.0.1";
/// Few, for speed; the recording says that Node's number is ITERATIONS.
const QUICK: u32 = 1000;
const OLD_HASH: &str = "2000$00ff";
const OLD_SALT: &str = "5a17";
const GOOD: &str = "Right-horse9";

fn database() -> Mutex<Connection> {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../../../schema/schema.sql"))
        .unwrap();
    Mutex::new(conn)
}

fn config() -> Config {
    Config {
        admin_email: String::new(),
        admin_password: None,
        origin: Some("https://play.example.org".into()),
        iterations: QUICK,
    }
}

fn post(path: &str, db: &Mutex<Connection>, config: &Config, now_ms: u64, body: &Value) -> Made {
    let secret = Secret::from_value("a secret of the tests");
    let ctx = Context {
        secret: &secret,
        now_ms,
        ip: IP,
    };
    let size = body.to_string().len();
    answer(path, db, &ctx, config, body, size).expect("answered here")
}

/// An account with a password.
fn add_user(db: &Mutex<Connection>, id: i64, email: &str) {
    lock(db)
        .execute(
            "INSERT INTO users (id, email, name, role, isActive, passwordHash, salt, createdAt, updatedAt) VALUES (?1, ?2, 'Anna', 'user', 1, ?3, ?4, '', '')",
            params![id, email, OLD_HASH, OLD_SALT],
        )
        .unwrap();
}

fn count(db: &Mutex<Connection>, sql: &str) -> i64 {
    lock(db).query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Seconds from now, to the nearest ten, as the generator writes them.
fn tens(seconds: f64) -> i64 {
    (seconds / 10.0 + 0.5).floor() as i64 * 10
}

fn keys_in_order(text: &str, map: &serde_json::Map<String, Value>) -> Value {
    let mut keys: Vec<String> = map.keys().cloned().collect();
    keys.sort_by_key(|k| text.find(&format!("\"{k}\":")).unwrap());
    keys.into()
}

fn plain_token(token: &str, secret: &Secret, now_s: u64) -> Value {
    let part = token.split('.').nth(1).unwrap();
    let text = String::from_utf8(crate::secret::b64url_decode(part).unwrap()).unwrap();
    let mut payload: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
    let keys = keys_in_order(&text, &payload);
    payload.remove("jti");
    let ends = payload.remove("exp").unwrap().as_f64().unwrap();
    if payload.contains_key("fam") {
        payload.insert("fam".into(), "new".into());
    }
    json!({
        "signed": secret.verify(token, now_s).is_some(), "keys": keys, "payload": payload,
        "expiresIn": tens(ends - now_s as f64),
    })
}

fn plain_body(text: &str, secret: &Secret, now_s: u64) -> Value {
    let parsed: serde_json::Map<String, Value> = serde_json::from_str(text).unwrap();
    let mut out = serde_json::Map::new();
    out.insert("keys".into(), keys_in_order(text, &parsed));
    for (key, value) in parsed {
        let plain = match value {
            Value::String(t) if key.to_lowercase().ends_with("token") => {
                plain_token(&t, secret, now_s)
            }
            Value::Object(mut user) if key == "user" => {
                let text = &text[text.find("\"user\":").unwrap() + 7..];
                user.insert("keys".into(), keys_in_order(text, &user));
                Value::Object(user)
            }
            other => other,
        };
        out.insert(key, plain);
    }
    Value::Object(out)
}

#[test]
fn accounts_match_node() {
    let data: Value = serde_json::from_str(
        &std::fs::read_to_string(portalcast_base::testing::cases().join("accounts.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(data["iterations"], ITERATIONS);
    let secret = Secret::from_value(data["secret"].as_str().unwrap());
    let mut answered = 0;
    for case in data["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let db = database();
        let now_ms = crate::time::now_ms();
        let now_s = now_ms / 1000;
        let at = sequelize_date(now_ms - 5000);
        let admin_email = case["adminEmail"].as_str().unwrap_or("");
        {
            let conn = lock(&db);
            for u in case["users"].as_array().into_iter().flatten() {
                let has_password = u["hasPassword"] == true;
                let ends = u["reset"]["endsIn"]
                    .as_i64()
                    .map(|s| sequelize_date(now_ms.checked_add_signed(s * 1000).unwrap()));
                conn.execute(
                    "INSERT INTO users (id, email, name, role, isActive, avatarUrl, passwordHash, salt, resetToken, resetTokenExpires, createdAt, updatedAt) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
                    params![
                        u["id"].as_i64(), u["email"].as_str(), u["name"].as_str(), u["role"].as_str(), u["isActive"] == true, u["avatarUrl"].as_str(),
                        has_password.then_some(OLD_HASH), has_password.then_some(OLD_SALT), u["reset"]["token"].as_str().map(token_hash), ends, at
                    ],
                )
                .unwrap();
            }
            for (n, t) in case["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let is_revoked = t["revoked"] == true;
                conn.execute(
                    "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, revokedAt, revokedReason, ip, createdAt, updatedAt) \
                     VALUES (?1, ?2, ?3, 'web', ?4, ?5, ?6, '10.0.0.1', ?7, ?7)",
                    params![
                        format!("t{n}"), t["userId"].as_i64(), format!("fam{n}"), sequelize_date(now_ms + 86_400_000),
                        is_revoked.then_some(&at), is_revoked.then_some("signed out"), at
                    ],
                )
                .unwrap();
            }
            if case["setupDone"] == true {
                mark_set_up(&conn, &at).unwrap();
            }
            if !admin_email.is_empty() || case["blankAdminEmailRow"] == true {
                conn.execute(
                    "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:adminEmail', ?1, ?2, ?2)",
                    [json!({ "v": admin_email }).to_string(), at.clone()],
                )
                .unwrap();
            }
        }
        let config = Config {
            admin_email: admin_email.into(),
            admin_password: case["adminPassword"].as_str().map(String::from),
            origin: data["origin"]
                .as_str()
                .filter(|_| case["noAddress"] != true)
                .map(String::from),
            iterations: QUICK,
        };
        let ctx = Context {
            secret: &secret,
            now_ms,
            ip: data["ip"].as_str().unwrap(),
        };
        let path = format!("/api/auth/{}", case["route"].as_str().unwrap());
        let body = &case["body"];
        let Some(made) = answer(&path, &db, &ctx, &config, body, body.to_string().len()) else {
            panic!("{name}: left to Node");
        };
        answered += 1;
        let got = json!({ "status": made.outcome.status.as_u16(), "body": plain_body(&made.outcome.json, &secret, now_s) });
        assert_eq!(got, case["answer"], "{name}");

        let conn = lock(&db);
        let when = |d: Option<String>| d.map(|d| if d == at { "before" } else { "now" });
        let secs =
            |d: String| tens(parse_sequelize_date(&d).unwrap() as f64 / 1000.0 - now_s as f64);
        let is_new = |hash: &str, salt: &str| {
            let password = body["password"].as_str().unwrap();
            hash.starts_with("1000$")
                && salt.len() == 32
                && crate::password::verify(password, hash, salt) == Some(true)
        };
        let sent = made.letters.first().and_then(token_of);
        let users: Vec<Value> = conn
            .prepare("SELECT id, email, name, role, isActive, preferences, passwordHash, salt, avatarUrl, resetToken, resetTokenExpires, lastLogin, createdAt, updatedAt, signInsEndedAt FROM users ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                let hash: Option<String> = r.get(6)?;
                let salt: Option<String> = r.get(7)?;
                let reset: Option<String> = r.get(9)?;
                let shown = hash.as_deref().map(|hash| match hash {
                    OLD_HASH => "before",
                    _ if is_new(hash, salt.as_deref().unwrap()) => "new",
                    _ => "?",
                });
                Ok(json!({
                    "id": r.get::<_, i64>(0)?, "email": r.get::<_, Option<String>>(1)?, "name": r.get::<_, Option<String>>(2)?,
                    "role": r.get::<_, Option<String>>(3)?, "isActive": r.get::<_, i64>(4)?, "preferences": r.get::<_, Option<String>>(5)?,
                    "passwordHash": shown, "salt": salt.as_deref().map(|s| if s == OLD_SALT { "before" } else { "new" }),
                    "avatarUrl": r.get::<_, Option<String>>(8)?,
                    "resetToken": reset.map(|t| if sent.map(token_hash) == Some(t) { "in the mail" } else { "before" }),
                    "resetTokenExpires": r.get::<_, Option<String>>(10)?.map(secs),
                    "lastLogin": when(r.get(11)?), "createdAt": when(r.get(12)?), "updatedAt": when(r.get(13)?),
                    "signInsEndedAt": when(r.get(14)?),
                }))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(Value::Array(users), case["users_after"], "{name}");
        let tokens: Vec<Value> = conn
            .prepare("SELECT userId, family, clientType, expiresAt, lastUsedAt, revokedAt, revokedReason, ip, createdAt, updatedAt FROM refresh_tokens ORDER BY rowid")
            .unwrap()
            .query_map([], |r| {
                let family: String = r.get(1)?;
                Ok(json!({
                    "userId": r.get::<_, i64>(0)?, "family": if family.starts_with("fam") { &family } else { "new" },
                    "clientType": r.get::<_, Option<String>>(2)?, "expiresAt": secs(r.get(3)?), "lastUsedAt": when(r.get(4)?),
                    "revokedAt": when(r.get(5)?), "revokedReason": r.get::<_, Option<String>>(6)?, "ip": r.get::<_, Option<String>>(7)?,
                    "createdAt": when(r.get(8)?), "updatedAt": when(r.get(9)?),
                }))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(Value::Array(tokens), case["tokens"], "{name}");
        let row = conn
            .query_row(
                "SELECT value, createdAt, updatedAt FROM system_config WHERE key = 'setting:adminEmail'",
                [],
                |r| Ok(json!({ "value": r.get::<_, String>(0)?, "createdAt": when(r.get(1)?), "updatedAt": when(r.get(2)?) })),
            )
            .optional()
            .unwrap();
        assert_eq!(row.unwrap_or(Value::Null), case["adminEmailRow"], "{name}");
        let is_saved = case["adminEmailRow"]["updatedAt"] == "now";
        assert_eq!(made.is_setting_saved, is_saved, "{name}");
        let events: Vec<Value> = made
            .outcome
            .event
            .iter()
            .map(|(kind, detail, user)| json!({ "kind": kind, "userId": user, "path": path, "detail": detail }))
            .collect();
        assert_eq!(Value::Array(events), case["events"], "{name}");
        let mails = case["mails"].as_array().unwrap();
        assert_eq!(made.letters.len(), mails.len(), "{name}");
        if let Some(letter) = made.letters.first() {
            assert_same(letter, &mails[0], sent.unwrap_or(""));
        }
    }
    assert_eq!(answered, 71);
}

/// Both at the same moment, each with its own connection, as with a second program.
#[test]
fn two_first_set_ups_give_one_admin() {
    let folder = crate::db::test_folder().join(format!("pc-setup-{}", crate::auth::random_uuid()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("database.db");
    let open = || {
        let conn = crate::db::for_tests(&file);
        conn.busy_timeout(std::time::Duration::from_secs(20))
            .unwrap();
        Mutex::new(conn)
    };
    lock(&open())
        .execute_batch(include_str!("../../../schema/schema.sql"))
        .unwrap();
    let start = std::sync::Barrier::new(4);
    let run = |i: i32| {
        let db = open();
        let body = json!({ "email": format!("boss{i}@example.org"), "password": "ten letters" });
        start.wait();
        post(SETUP, &db, &config(), crate::time::now_ms(), &body)
            .outcome
            .status
    };
    let mut codes: Vec<u16> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4).map(|i| scope.spawn(move || run(i))).collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap().as_u16())
            .collect()
    });
    codes.sort_unstable();
    assert_eq!(codes, [200, 409, 409, 409]);
    let db = open();
    assert_eq!(count(&db, "SELECT COUNT(*) FROM users"), 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM refresh_tokens"), 1);
    // The admin's address, and that the set-up is over.
    assert_eq!(count(&db, "SELECT COUNT(*) FROM system_config"), 2);
    drop(db);
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_reset_link_works_once_for_an_hour() {
    let db = database();
    add_user(&db, 1, "anna@example.org");
    let now = crate::time::now_ms();
    let ask = |at: u64| {
        let made = post(
            FORGOT,
            &db,
            &config(),
            at,
            &json!({ "email": "anna@example.org" }),
        );
        token_of(&made.letters[0]).unwrap().to_string()
    };
    let try_it = |token: &str, at: u64| {
        let body = json!({ "token": token, "password": GOOD });
        let outcome = post(RESET, &db, &config(), at, &body).outcome;
        (outcome.status.as_u16(), outcome.event.is_some())
    };
    let first = ask(now);
    assert_eq!(first.len(), 64);
    // The database holds its hash alone.
    let stored: String = lock(&db)
        .query_row("SELECT resetToken FROM users", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, token_hash(&first));
    assert_eq!(try_it(&stored, now), (400, true), "the hash is no link");
    let later = now + NEXT_RESET_MS;
    let second = ask(later);
    assert_ne!(first, second);
    assert_eq!(try_it(&first, later), (400, true), "a newer one was sent");
    assert_eq!(try_it(&second, later + RESET_MS + 1), (400, true));
    assert_eq!(try_it(&second, later + RESET_MS), (200, false));
    assert_eq!(try_it(&second, later + RESET_MS), (400, true), "used");
}

/// Two requests with one link: one sets the password.
#[test]
fn a_reset_link_used_twice_at_once() {
    let db = database();
    add_user(&db, 1, "anna@example.org");
    let now = crate::time::now_ms();
    let body = json!({ "email": "anna@example.org" });
    let made = post(FORGOT, &db, &config(), now, &body);
    let token = token_of(&made.letters[0]).unwrap();
    let start = std::sync::Barrier::new(4);
    let run = || {
        start.wait();
        let body = json!({ "token": token, "password": GOOD });
        post(RESET, &db, &config(), now, &body).outcome.status
    };
    let good = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4).map(|_| scope.spawn(run)).collect();
        let codes = threads.into_iter().map(|t| t.join().unwrap());
        codes.filter(|code| *code == StatusCode::OK).count()
    });
    assert_eq!(good, 1);
}

/// What an account could still sign in with ends with its old password; others keep theirs.
#[test]
fn a_new_password_ends_sign_ins_and_pairings() {
    let fill = || {
        let db = database();
        add_user(&db, 1, "anna@example.org");
        add_user(&db, 2, "ben@example.org");
        for user in [1, 2] {
            lock(&db)
                .execute_batch(&format!(
                    "INSERT INTO refresh_tokens (tokenHash, userId, family, expiresAt, createdAt, updatedAt) VALUES ('t{user}', {user}, 'f{user}', '', '', '');
                     INSERT INTO device_codes (deviceCode, userCode, status, userId, expiresAt, createdAt, updatedAt) VALUES ('d{user}', 'c{user}', 'authorized', {user}, '', '', '');"
                ))
                .unwrap();
        }
        db
    };
    let left = |db: &Mutex<Connection>| {
        (
            count(
                db,
                "SELECT SUM(userId) FROM refresh_tokens WHERE revokedAt IS NULL AND tokenHash LIKE 't_'",
            ),
            count(db, "SELECT SUM(userId) FROM device_codes"),
        )
    };
    let now = crate::time::now_ms();
    let db = fill();
    let body = json!({ "email": "anna@example.org" });
    let made = post(FORGOT, &db, &config(), now, &body);
    assert_eq!(left(&db), (3, 3), "asking alone ends nothing");
    let token = token_of(&made.letters[0]).unwrap();
    let body = json!({ "token": token, "password": GOOD });
    let reset = post(RESET, &db, &config(), now, &body);
    assert_eq!(left(&db), (2, 2));
    let names = viewer_labels(1, Some("anna@example.org"));
    assert_eq!(reset.streams_end, names, "its stream links end too");

    // The first set-up with the address of an ordinary account, which has a reset link too.
    let db = fill();
    let body = json!({ "email": "anna@example.org" });
    let made = post(FORGOT, &db, &config(), now, &body);
    let token = token_of(&made.letters[0]).unwrap();
    let body = json!({ "email": "anna@example.org", "password": "ten letters" });
    let set_up = post(SETUP, &db, &config(), now, &body);
    assert_eq!(set_up.outcome.status, StatusCode::OK);
    assert_eq!(set_up.changed, Some(1));
    assert_eq!(set_up.streams_end, names);
    assert_eq!(left(&db), (2, 2));
    let body = json!({ "token": token, "password": GOOD });
    let late = post(RESET, &db, &config(), now, &body);
    assert_eq!(late.outcome.status, StatusCode::BAD_REQUEST);
}

/// Without a configured address the mail names none, whatever the request said.
#[test]
fn a_reset_mail_names_only_the_configured_address() {
    let db = database();
    add_user(&db, 1, "anna@example.org");
    let mail = |config: &Config, now_ms: u64| {
        let body = json!({ "email": "anna@example.org" });
        let made = post(FORGOT, &db, config, now_ms, &body);
        let letter = &made.letters[0];
        (words(letter), token_of(letter).unwrap().to_string())
    };
    let (text, token) = mail(&config(), 1_800_000_000_000);
    let link = format!("https://play.example.org/#/reset-password?token={token}");
    assert_eq!(text.matches("://").count(), text.matches(&link).count());
    // As it is when nothing is set.
    let unset = Config {
        iterations: QUICK,
        ..Config::from(&Settings::defaults())
    };
    assert_eq!(unset.origin, None);
    let (text, token) = mail(&unset, 1_800_000_600_000);
    assert!(!text.contains("://") && !text.contains("href"), "{text}");
    assert!(text.contains(&format!("\n/#/reset-password?token={token}\n")));
}

/// Nobody learns from an answer whether an address has an account, nor from the time it takes.
#[test]
fn known_and_unknown_addresses_look_alike() {
    let db = database();
    add_user(&db, 1, "anna@example.org");
    let now = crate::time::now_ms();
    let slow = Config {
        iterations: 20_000,
        ..config()
    };
    let ask = |path: &str, email: &str| {
        let body = json!({ "email": email, "name": "N", "password": GOOD });
        let began = std::time::Instant::now();
        let outcome = post(path, &db, &slow, now, &body).outcome;
        let took = began.elapsed();
        ((outcome.status, outcome.json, outcome.event), took)
    };
    let known = ask(FORGOT, "anna@example.org").0;
    assert_eq!(known, ask(FORGOT, "nobody@example.org").0);
    let known = ask(SIGNUP, "anna@example.org").0;
    assert_eq!(known, ask(SIGNUP, "new@example.org").0);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM users"), 2);
    // A known address costs a password's hash too: the fastest of a few, against the hash alone. In turns, so that a
    // busy moment meets both, and further while the hash alone was held up. Without the hash the fastest sign-up
    // is a small part of it, however many follow.
    let mut hash_alone = std::time::Duration::MAX;
    let mut sign_up = std::time::Duration::MAX;
    for round in 0..40 {
        let began = std::time::Instant::now();
        hashed(GOOD, slow.iterations);
        hash_alone = hash_alone.min(began.elapsed());
        sign_up = sign_up.min(ask(SIGNUP, "anna@example.org").1);
        if round >= 4 && sign_up * 2 > hash_alone {
            break;
        }
    }
    assert!(sign_up * 2 > hash_alone, "{sign_up:?} {hash_alone:?}");
}

#[test]
fn what_is_left_to_node() {
    let db = database();
    let secret = Secret::from_value("a secret of the tests");
    let ctx = Context {
        secret: &secret,
        now_ms: 1_800_000_000_000,
        ip: IP,
    };
    let is_left = |path: &str, body: Value, size: usize| {
        answer(path, &db, &ctx, &config(), &body, size).is_none()
    };
    let new =
        |email: &str, password: Value| json!({ "email": email, "name": "N", "password": password });
    assert!(is_left(SIGNUP, new("a@example.org", json!([GOOD])), 9));
    assert!(is_left(
        SETUP,
        new("a@example.org", GOOD.into()),
        MAX_SETUP + 1
    ));
    assert!(is_left("/api/auth/login", json!({}), 2));
    assert_eq!(count(&db, "SELECT COUNT(*) FROM users"), 0);
}

/// An address with other letters is somebody's like any other, and compared as Node does.
#[test]
fn an_address_may_have_any_letters() {
    let db = database();
    let new = json!({ "email": "\u{c9}va@Example.org", "name": "N", "password": GOOD });
    let made = post(SIGNUP, &db, &config(), 1_800_000_000_000, &new).outcome;
    assert!(made.status.is_success(), "{}", made.json);
    let email: String = lock(&db)
        .query_row("SELECT email FROM users", [], |r| r.get(0))
        .unwrap();
    assert_eq!(email, "\u{e9}va@example.org");
}

/// One letter an account in ten minutes; whoever asks more often hears the same.
#[test]
fn an_account_gets_a_letter_every_ten_minutes() {
    let db = database();
    add_user(&db, 1, "anna@example.org");
    let ask = |at: u64| {
        let body = json!({ "email": "anna@example.org" });
        let made = post(FORGOT, &db, &config(), at, &body);
        let token: String = lock(&db)
            .query_row("SELECT resetToken FROM users", [], |r| r.get(0))
            .unwrap();
        (made.outcome.json, made.letters.len(), token)
    };
    let now = 1_800_000_000_000;
    let first = ask(now);
    assert_eq!(first.1, 1);
    let soon = ask(now + NEXT_RESET_MS - 1);
    assert_eq!((&soon.0, soon.1, &soon.2), (&first.0, 0, &first.2));
    let later = ask(now + NEXT_RESET_MS);
    assert_eq!((&later.0, later.1), (&first.0, 1));
    assert_ne!(later.2, first.2);
    // Switched off: no letter, the same answer.
    lock(&db)
        .execute(
            "UPDATE users SET isActive = 0, resetTokenExpires = NULL",
            [],
        )
        .unwrap();
    let off = ask(now + 10 * NEXT_RESET_MS);
    assert_eq!((&off.0, off.1), (&first.0, 0));
}

/// An access token from before the new password opens nothing, one from after it does, also in the
/// same second.
#[test]
fn a_new_password_ends_access_tokens() {
    use crate::route_gate::{Accounts, Decision, decide};
    let db = database();
    add_user(&db, 1, "anna@example.org");
    let secret = Secret::from_value("a secret of the tests");
    let now_ms = crate::time::now_ms();
    let now_s = now_ms / 1000;
    let fields = [("userId", json!(1)), ("role", json!("user"))];
    let old = secret.sign(&fields, 3600, now_s);
    let is_let_in = |token: &str| {
        let account = Accounts::default().load(&lock(&db), 1, 0).unwrap();
        let bearer = format!("Bearer {token}");
        let path = "/api/v2/movies";
        let now_s = crate::time::now_ms() / 1000;
        let made = decide("GET", path, Some(&bearer), &secret, now_s, |_| {
            account.clone()
        });
        matches!(made, Decision::Allowed { .. })
    };
    let approves = |token: &str| {
        let ctx = Context {
            secret: &secret,
            now_ms,
            ip: IP,
        };
        lock(&db)
            .execute("INSERT OR REPLACE INTO device_codes (deviceCode, userCode, status, expiresAt, createdAt, updatedAt) VALUES ('d', 'ABCDEF', 'pending', ?1, '', '')", [sequelize_date(now_ms + 60_000)])
            .unwrap();
        let payload = secret.verify(token, now_s).unwrap();
        let body = json!({ "userCode": "ABC-DEF" });
        let made = crate::auth::authorize(&lock(&db), &ctx, 1, &payload, &body).unwrap();
        made.status == StatusCode::OK
    };
    assert!(is_let_in(&old) && approves(&old));

    let asked = post(
        FORGOT,
        &db,
        &config(),
        now_ms,
        &json!({ "email": "anna@example.org" }),
    );
    let token = token_of(&asked.letters[0]).unwrap();
    let body = json!({ "token": token, "password": GOOD });
    let made = post(RESET, &db, &config(), now_ms, &body);
    assert_eq!(made.changed, Some(1), "the gate reads the account again");
    assert!(!is_let_in(&old) && !approves(&old));

    // Signed in at once with the new password.
    let db_ref = &db;
    let login = crate::auth::LoginConfig {
        admin_email: "boss@example.org".into(),
        admin_emails: Vec::new(),
        admin_password: None,
        google_client_id: String::new(),
    };
    let ctx = Context {
        secret: &secret,
        now_ms: crate::time::now_ms(),
        ip: IP,
    };
    let body = json!({ "email": "anna@example.org", "password": GOOD });
    let answer = crate::auth::login(db_ref, &ctx, &login, &body)
        .unwrap()
        .outcome;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.json);
    let answer: Value = serde_json::from_str(&answer.json).unwrap();
    let new = answer["accessToken"].as_str().unwrap();
    assert!(is_let_in(new) && approves(new));
    // A refresh token is no access token.
    assert!(!is_let_in(answer["refreshToken"].as_str().unwrap()));
}

/// One hashes at a time; whoever waits too long is sent away. Sign-ups and strangers take no turn from
/// an address somebody is signed in from.
#[tokio::test]
async fn hashing_has_its_turns() {
    const LOGIN: &str = "/api/auth/login";
    let turns = Turns::new();
    let take = async |path: &str, is_known: bool| {
        let known = async { is_known };
        turns.take(path, Duration::from_millis(20), known).await
    };
    let first = take(LOGIN, false).await.unwrap();
    for path in [LOGIN, RESET, SETUP] {
        assert!(take(path, false).await.is_err(), "{path}");
    }
    let sign_up = take(SIGNUP, false).await.unwrap();
    assert!(take(SIGNUP, true).await.is_err());
    let known = take(LOGIN, true).await.unwrap();
    assert!(take(LOGIN, true).await.is_err(), "it has one, not more");
    drop(first);
    assert!(take(LOGIN, true).await.is_ok(), "or anyone's");
    assert!(take(LOGIN, false).await.is_ok());
    drop((sign_up, known));
    assert!(hashes(LOGIN) && hashes(SIGNUP) && !hashes(FORGOT) && !hashes(ADMIN));
}

#[test]
fn an_address_is_known_while_somebody_is_signed_in_from_it() {
    let db = database();
    let now = 1_800_000_000_000;
    let add = |hash: &str, ip: &str, ends: u64, revoked: Option<&str>| {
        lock(&db)
            .execute(
                "INSERT INTO refresh_tokens (tokenHash, userId, family, ip, expiresAt, revokedAt, createdAt, updatedAt) VALUES (?1, 1, 'f', ?2, ?3, ?4, '', '')",
                params![hash, ip, sequelize_date(ends), revoked],
            )
            .unwrap();
    };
    add("a", "203.0.113.1", now + 1000, None);
    add("b", "203.0.113.2", now - 1000, None);
    add("c", "203.0.113.3", now + 1000, Some("2026"));
    let known = |ip: &str| is_known(&lock(&db), ip, now);
    assert!(known("203.0.113.1"));
    for ip in ["203.0.113.2", "203.0.113.3", "203.0.113.4"] {
        assert!(!known(ip), "{ip}");
    }
}

/// Whoever signs in with the admin password needs no turn, and the first set-up is over with that.
#[test]
fn the_admin_password() {
    let login = crate::auth::LoginConfig {
        admin_email: "boss@example.org".into(),
        admin_emails: Vec::new(),
        admin_password: Some(GOOD.into()),
        google_client_id: String::new(),
    };
    let is_admin = |email: Value, password: Value| {
        let body = json!({ "email": email, "password": password });
        crate::auth::is_admin_sign_in(&login, &body)
    };
    assert!(is_admin(" Boss@example.org".into(), GOOD.into()));
    assert!(!is_admin("boss@example.org".into(), "wrong".into()));
    assert!(!is_admin("anna@example.org".into(), GOOD.into()));
    assert!(!is_admin(json!(5), GOOD.into()) && !is_admin("boss@example.org".into(), json!(5)));

    let db = database();
    let config = Config {
        admin_password: Some(GOOD.into()),
        ..config()
    };
    let try_with = |password: &str| {
        let body = json!({ "password": password });
        post(ADMIN, &db, &config, 1_800_000_000_000, &body)
            .outcome
            .status
    };
    assert_eq!(try_with("wrong"), StatusCode::UNAUTHORIZED);
    assert!(needs_set_up(&lock(&db), false).unwrap());
    assert_eq!(try_with(GOOD), StatusCode::OK);
    assert!(!needs_set_up(&lock(&db), false).unwrap());
}
