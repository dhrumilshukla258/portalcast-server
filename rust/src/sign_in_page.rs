//! What the sign-in page asks before anyone signs in, answered here exactly as Node answers it
//! (rust/tests/cases/sign-in-page.json is recorded from it):
//! GET /api/auth/google/client-id and /api/auth/jellyfin/enabled (src/routes/account/auth.ts),
//! GET /api/auth/setup/status (src/routes/account/setup.ts).

use crate::api::object;
use crate::auth::{JellyfinConfig, Outcome, reply};
use crate::settings::Settings;
use hyper::StatusCode;
use rusqlite::Connection;

/// The shortest password the first-start setup takes (setup.ts MIN_PASSWORD).
pub(crate) const MIN_PASSWORD: u32 = 10;

/// `{clientId}`: the Google client id, or null when Google sign-in is off.
pub fn google_client_id(settings: &Settings) -> Outcome {
    let id = settings.text("googleClientId");
    let id = (!id.is_empty()).then(|| id.into());
    reply(
        StatusCode::OK,
        object(&[("clientId", Some(id.unwrap_or(serde_json::Value::Null)))]),
    )
}

/// `{enabled}`: "Sign in with Jellyfin" is on and Jellyfin is set up.
pub fn jellyfin_enabled(settings: &Settings) -> Outcome {
    let enabled = JellyfinConfig::from(settings).base.is_some();
    reply(StatusCode::OK, object(&[("enabled", Some(enabled.into()))]))
}

/// The `system_config` row that remembers whether the first set-up is over (setup.ts SETUP_DONE).
const DONE_KEY: &str = "setupDone";
const DONE: &str = r#"{"v":true}"#;

/// Whether the first set-up may still make an admin: no ADMIN_PASSWORD, no admin account, and none
/// before either (one that is gone does not open it again).
pub(crate) fn needs_set_up(conn: &Connection, admin_password_set: bool) -> rusqlite::Result<bool> {
    if admin_password_set {
        return Ok(false);
    }
    conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM users WHERE role = 'admin') \
            AND NOT EXISTS (SELECT 1 FROM system_config WHERE key = ?1 AND value = ?2)",
        [DONE_KEY, DONE],
        |r| r.get(0),
    )
}

/// There is an admin: the set-up is over for good.
pub(crate) fn mark_set_up(conn: &Connection, now: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt WHERE value != excluded.value",
        [DONE_KEY, DONE, now],
    )?;
    Ok(())
}

/// At each start (setup.ts noteSetup): a server from before the row existed is done once it has any
/// account; a new one is not until it has an admin.
pub fn note_set_up(conn: &Connection, now: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) \
         SELECT ?1, CASE WHEN EXISTS (SELECT 1 FROM users) THEN ?2 ELSE '{\"v\":false}' END, ?3, ?3 WHERE true \
         ON CONFLICT (key) DO NOTHING",
        [DONE_KEY, DONE, now],
    )?;
    let has_admin: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM users WHERE role = 'admin')",
        [],
        |r| r.get(0),
    )?;
    if has_admin {
        mark_set_up(conn, now)?;
    }
    Ok(())
}

/// `{needsSetup, minPasswordLength}`: no admin account and no ADMIN_PASSWORD
/// (`admin_password_set`: the variable is set and not empty). None: left to Node.
pub fn setup_status(conn: &Connection, admin_password_set: bool) -> Option<Outcome> {
    let needs = needs_set_up(conn, admin_password_set).ok()?;
    Some(reply(
        StatusCode::OK,
        object(&[
            ("needsSetup", Some(needs.into())),
            ("minPasswordLength", Some(MIN_PASSWORD.into())),
        ]),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn a_set_up_that_is_over_stays_over() {
        let server = || {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../schema/schema.sql"))
                .unwrap();
            conn
        };
        let add = |conn: &Connection, id: i64, role: &str| {
            conn.execute(
                "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (?1, ?1, ?2, 1, '', '')",
                rusqlite::params![id, role],
            )
            .unwrap();
        };
        let needs = |conn: &Connection| needs_set_up(conn, false).unwrap();
        let start = |conn: &Connection| note_set_up(conn, "now").unwrap();
        let clear = |conn: &Connection| {
            conn.execute("DELETE FROM users", []).unwrap();
        };

        // A new server: open, also when somebody signs up first, until there is an admin.
        let new = server();
        start(&new);
        assert!(needs(&new));
        add(&new, 1, "user");
        start(&new);
        assert!(needs(&new) && !needs_set_up(&new, true).unwrap());
        add(&new, 2, "admin");
        start(&new);
        clear(&new);
        start(&new);
        assert!(!needs(&new));

        // A server from before: done with any account, open without one.
        let old = server();
        add(&old, 1, "user");
        start(&old);
        clear(&old);
        assert!(!needs(&old));
    }

    /// Every case in sign-in-page.json: the same three answers as Node.
    #[test]
    fn sign_in_page_answers_match_node() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("sign-in-page.json")).unwrap())
                .unwrap();
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../schema/schema.sql"))
                .unwrap();
            for (key, value) in case["rows"].as_object().unwrap() {
                conn.execute(
                    "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, '', '')",
                    [key, value.as_str().unwrap()],
                )
                .unwrap();
            }
            for (i, role) in case["roles"].as_array().unwrap().iter().enumerate() {
                conn.execute(
                    "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (?1, ?2, ?3, 1, '', '')",
                    rusqlite::params![i as i64 + 1, format!("u{i}@example.org"), role.as_str()],
                )
                .unwrap();
            }
            let settings = Settings::load(&conn, None).unwrap();
            let admin_password_set = case["adminPassword"]
                .as_str()
                .is_some_and(|p| !p.is_empty());
            let got = [
                ("/api/auth/google/client-id", google_client_id(&settings)),
                ("/api/auth/jellyfin/enabled", jellyfin_enabled(&settings)),
                (
                    "/api/auth/setup/status",
                    setup_status(&conn, admin_password_set).unwrap(),
                ),
            ];
            for (path, outcome) in got {
                let want = &case["answers"][path];
                assert_eq!(
                    u64::from(outcome.status.as_u16()),
                    want["status"].as_u64().unwrap(),
                    "{name} {path}"
                );
                assert_eq!(
                    outcome.json,
                    want["body"].as_str().unwrap(),
                    "{name} {path}"
                );
            }
        }
    }
}
