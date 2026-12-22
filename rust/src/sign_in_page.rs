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

/// `{needsSetup, minPasswordLength}`: no admin account and no ADMIN_PASSWORD
/// (`admin_password_set`: the variable is set and not empty). None: left to Node.
pub fn setup_status(conn: &Connection, admin_password_set: bool) -> Option<Outcome> {
    let needs = !admin_password_set
        && conn
            .query_row("SELECT COUNT(*) FROM users WHERE role = 'admin'", [], |r| {
                r.get::<_, i64>(0)
            })
            .ok()?
            == 0;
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
