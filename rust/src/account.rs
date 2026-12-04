//! The signed-in viewer's own account routes (src/routes/account/user.ts), answered here
//! exactly as Node answers them (rust/tests/cases/user-profile.json is recorded from it).

use crate::api::{error, object};
use crate::auth::{Outcome, reply};
use hyper::StatusCode;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

/// Text or null from a column; anything else is None (left to Node).
fn text(v: &Sql) -> Option<Value> {
    match v {
        Sql::Null => Some(Value::Null),
        Sql::Text(t) => Some(t.clone().into()),
        _ => None,
    }
}

/// GET /api/user/profile for `user_id` (the token's userId): who they are and their
/// preferences, or 401 for an account gone or turned off. None: left to Node.
pub fn profile(conn: &Connection, user_id: i64) -> Option<Outcome> {
    let row = conn
        .query_row(
            "SELECT id, email, name, role, isActive, avatarUrl, preferences FROM users WHERE id = ?1",
            [user_id],
            |r| (0..7).map(|i| r.get::<_, Sql>(i)).collect::<Result<Vec<_>, _>>(),
        )
        .optional()
        .ok()?;
    let active = match row.as_ref().map(|r| &r[4]) {
        None | Some(Sql::Null) => false,
        Some(Sql::Integer(n)) => *n != 0,
        Some(_) => return None,
    };
    let Some(row) = row.filter(|_| active) else {
        return Some(reply(
            StatusCode::UNAUTHORIZED,
            error("User inactive or not found"),
        ));
    };
    let Sql::Integer(id) = row[0] else {
        return None;
    };
    // `user.preferences || {}`, written back as JavaScript writes what it read.
    let preferences = match &row[6] {
        Sql::Null => "{}".to_string(),
        Sql::Text(t) => {
            let p = crate::js_json::restringify(t)?;
            if crate::js_json::falsy(&p) {
                "{}".to_string()
            } else {
                p
            }
        }
        _ => return None,
    };
    let head = object(&[
        ("id", Some(id.into())),
        ("email", Some(text(&row[1])?)),
        ("name", Some(text(&row[2])?)),
        ("role", Some(text(&row[3])?)),
        ("avatarUrl", Some(text(&row[5])?)),
    ]);
    let json = format!(
        "{},\"preferences\":{preferences}}}",
        &head[..head.len() - 1]
    );
    Some(reply(StatusCode::OK, json))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every case in user-profile.json: the same answer as Node, or left to Node where the
    /// stored preferences are not in the form JavaScript writes.
    #[test]
    fn profiles_match_node() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("user-profile.json")).unwrap())
                .unwrap();
        let mut answered = 0;
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../schema/schema.sql"))
                .unwrap();
            for u in case["users"].as_array().unwrap() {
                conn.execute(
                    "INSERT INTO users (id, email, name, role, isActive, avatarUrl, preferences, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '', '')",
                    rusqlite::params![u["id"].as_i64(), u["email"].as_str(), u["name"].as_str(), u["role"].as_str(), u["isActive"].as_i64(), u["avatarUrl"].as_str(), u["preferences"].as_str()],
                )
                .unwrap();
            }
            let want_status = case["answer"]["status"].as_u64().unwrap();
            match profile(&conn, case["asUser"].as_i64().unwrap()) {
                Some(got) => {
                    answered += 1;
                    assert_eq!(u64::from(got.status.as_u16()), want_status, "{name}");
                    assert_eq!(got.json, case["answer"]["body"].as_str().unwrap(), "{name}");
                }
                // Node's 500s (preferences that are not JSON) are always left to it.
                None => assert!(name.starts_with("preferences"), "{name}: left to Node"),
            }
        }
        assert!(answered >= 20, "only {answered} answered");
    }
}
