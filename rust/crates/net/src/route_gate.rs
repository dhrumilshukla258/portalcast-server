//! The route gate: who may reach each API route, decided as src/auth/routeGate.ts decides it
//! (rust/tests/cases/route-gate.json is made from it). A valid token; for a token naming a
//! user, an account that still exists and is active, whose current role counts (not the
//! token's); admin rights for admin paths and for changes outside the user's own data.
//!
//! The decision goes to Node in `x-portalcast-access` (and the role in `x-portalcast-role`);
//! Node answers 401/403 or runs the handler as that user. The security events are recorded
//! here. Accounts are looked up once a minute per user, as Node's accountStatus does, and
//! forgotten at once when Node changes one (control socket).

use crate::secret::Secret;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const ACCOUNT_TTL_MS: u64 = 60_000;
/// Refresh tokens remembered as marked; past it they are marked once more, which changes nothing.
const USED_MAX: usize = 10_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub active: bool,
    pub role: String,
    /// The second its sign-ins were ended (`signInsEndedAt`): older access tokens count no more.
    pub ended_s: Option<u64>,
}

/// How long an access token lives (its end tells when it was made).
pub const ACCESS_S: u64 = 3600;

/// accessToken.ts isOver: the access token with this payload was made before (or in the second in
/// which) its account's sign-ins were ended.
pub fn is_over(payload: &serde_json::Value, ended_s: Option<u64>) -> bool {
    let Some(ended) = ended_s else { return false };
    let end = payload.get("exp").and_then(serde_json::Value::as_f64);
    end.unwrap_or(0.0) - ACCESS_S as f64 <= ended as f64
}

/// `signInsEndedAt` as stored, in whole seconds.
pub fn ended_second(stored: &rusqlite::types::Value) -> Option<u64> {
    match stored {
        rusqlite::types::Value::Text(date) => {
            crate::time::parse_sequelize_date(date).map(|ms| ms / 1000)
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Open,
    /// `event`: (kind, user id) to record; none for a caller that sent no Authorization.
    Unauthorized {
        event: Option<(&'static str, Option<i64>)>,
    },
    Forbidden {
        detail: String,
        user_id: Option<i64>,
    },
    /// The token's payload with the account's current role.
    Allowed {
        user: serde_json::Value,
    },
}

impl Decision {
    pub fn access(&self) -> &'static str {
        match self {
            Decision::Open => "open",
            Decision::Unauthorized { .. } => "unauthorized",
            Decision::Forbidden { .. } => "forbidden",
            Decision::Allowed { .. } => "allowed",
        }
    }

    /// The role for Node, percent-encoded (it reads it with decodeURIComponent).
    pub fn role_header(&self) -> Option<String> {
        let Decision::Allowed { user } = self else {
            return None;
        };
        let role = match user.get("role") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Null) | None => return Some(String::new()),
            Some(other) => other.to_string(),
        };
        Some(
            role.bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect(),
        )
    }
}

/// routeGate.ts isOpenPath.
pub fn is_open_path(path: &str) -> bool {
    (!path.starts_with("/api/") && !path.starts_with("/v2/"))
        || path.starts_with("/api/auth/")
        || path == "/api/health"
        || path.starts_with("/api/images/")
        || path.starts_with("/api/proxy")
        || path.starts_with("/api/local/")
        || path.starts_with("/api/media/")
        || path.starts_with("/api/v2/download")
        || path.starts_with("/live.m3u8")
        || path.starts_with("/player/")
        || path.starts_with("/portal/proxy")
}

fn is_admin_only_path(path: &str) -> bool {
    path.starts_with("/api/admin/")
        || path.starts_with("/api/v2/debug")
        || path.starts_with("/api/v2/refresh-")
        || path.starts_with("/api/profiles")
        || path.starts_with("/api/config")
        || path == "/api/v2/reset-movies"
        || path == "/api/v2/get-token"
}

fn is_user_own_data(path: &str) -> bool {
    path.starts_with("/api/user/")
        || path == "/api/auth/device/authorize"
        || path == "/api/auth/logout"
        || path == "/api/v2/media-info"
        || path == "/api/v2/subtitles/kept"
}

/// routeGate.ts decideAccess. `status` looks an account up; None: no such account.
pub fn decide(
    method: &str,
    path: &str,
    authorization: Option<&str>,
    secret: &Secret,
    now_s: u64,
    mut status: impl FnMut(i64) -> Option<Account>,
) -> Decision {
    if is_open_path(path) {
        return Decision::Open;
    }
    let authorization = authorization.filter(|a| !a.is_empty());
    let Some(mut user) = secret.check_bearer(authorization, now_s) else {
        // A missing header is just a signed-out client, an expired token of ours one that slept; any other is
        // suspicious.
        let event = authorization
            .filter(|header| !secret.is_expired_bearer(header, now_s))
            .map(|_| ("token_invalid", None));
        return Decision::Unauthorized { event };
    };
    if let Some(id) = user.get("userId").filter(|v| v.is_number()) {
        // A fractional id names no account (findByPk finds nothing).
        let id = id.as_i64();
        let live = id.and_then(&mut status);
        match live {
            Some(account) if account.active && !is_over(&user, account.ended_s) => {
                if let Some(object) = user.as_object_mut() {
                    object.insert("role".into(), account.role.into());
                }
            }
            _ => {
                return Decision::Unauthorized {
                    event: Some(("token_user_disabled", id)),
                };
            }
        }
    }
    let mutation = ["POST", "PUT", "DELETE", "PATCH"]
        .iter()
        .any(|m| method.eq_ignore_ascii_case(m));
    let admin = user.get("role").and_then(|r| r.as_str()) == Some("admin");
    if (is_admin_only_path(path) || (mutation && !is_user_own_data(path))) && !admin {
        return Decision::Forbidden {
            detail: format!("{} {path}", method.to_ascii_uppercase()),
            user_id: user.get("userId").and_then(serde_json::Value::as_i64),
        };
    }
    Decision::Allowed { user }
}

/// Accounts as the gate sees them: read from `users`, kept a minute.
#[derive(Default)]
pub struct Accounts {
    cache: Mutex<HashMap<i64, (u64, Option<Account>)>>,
    /// The refresh tokens marked as used since the start (`note_use`).
    used: Mutex<HashSet<String>>,
}

/// RefreshTokens.ts noteUse: an access token that names its refresh token (`rt`, its hash) was accepted, so the app
/// has the answer both came in.
pub fn mark_used(conn: &Connection, hash: &str, now_ms: u64) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE refresh_tokens SET lastUsedAt = ?1 WHERE tokenHash = ?2 AND lastUsedAt IS NULL",
        [crate::time::sequelize_date(now_ms).as_str(), hash],
    )
}

impl Accounts {
    /// `mark_used` for this token's payload, once and beside the request. What could not be written is tried
    /// again with the next request.
    pub fn note_use(self: &Arc<Self>, user: &serde_json::Value, db: Arc<Mutex<Connection>>) {
        let Some(hash) = user.get("rt").and_then(serde_json::Value::as_str) else {
            return;
        };
        {
            let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
            if used.contains(hash) {
                return;
            }
            if used.len() >= USED_MAX {
                used.clear();
            }
            used.insert(hash.to_string());
        }
        let (me, hash) = (self.clone(), hash.to_string());
        tokio::task::spawn_blocking(move || {
            let marked = {
                let conn = db.lock().unwrap_or_else(|e| e.into_inner());
                mark_used(&conn, &hash, crate::time::now_ms())
            };
            if marked.is_err() {
                let mut used = me.used.lock().unwrap_or_else(|e| e.into_inner());
                used.remove(&hash);
            }
        });
    }

    /// A cached answer still fresh at `now_ms`, if any (Some(None): known not to exist is not
    /// cached, as in Node, so this is only ever Some(Some)).
    pub fn cached(&self, id: i64, now_ms: u64) -> Option<Option<Account>> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(&id)
            .filter(|(at, _)| crate::time::is_within(now_ms, *at, ACCOUNT_TTL_MS))
            .map(|(_, account)| account.clone())
    }

    /// Reads the account and keeps it (a missing one is forgotten, as Node does).
    pub fn load(
        &self,
        conn: &Connection,
        id: i64,
        now_ms: u64,
    ) -> rusqlite::Result<Option<Account>> {
        let row = conn
            .prepare_cached("SELECT isActive, role, signInsEndedAt FROM users WHERE id = ?1")?
            .query_row([id], |row| {
                Ok((
                    row.get::<_, rusqlite::types::Value>(0)?,
                    row.get::<_, rusqlite::types::Value>(1)?,
                    row.get::<_, rusqlite::types::Value>(2)?,
                ))
            });
        let account = match row {
            Ok((active, role, ended)) => Some(Account {
                active: js_truthy(&active),
                role: js_string(&role),
                ended_s: ended_second(&ended),
            }),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(error) => return Err(error),
        };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        match &account {
            Some(a) => {
                cache.insert(id, (now_ms, Some(a.clone())));
            }
            None => {
                cache.remove(&id);
            }
        }
        Ok(account)
    }

    pub fn forget(&self, id: i64) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
}

/// `!!value` for what SQLite returns.
pub fn js_truthy(value: &rusqlite::types::Value) -> bool {
    use rusqlite::types::Value;
    match value {
        Value::Null => false,
        Value::Integer(n) => *n != 0,
        Value::Real(f) => *f != 0.0 && !f.is_nan(),
        Value::Text(s) => !s.is_empty(),
        Value::Blob(_) => true,
    }
}

/// `String(value)` for what SQLite returns.
fn js_string(value: &rusqlite::types::Value) -> String {
    use rusqlite::types::Value;
    match value {
        Value::Null => "null".into(),
        Value::Integer(n) => n.to_string(),
        Value::Real(f) => f.to_string(),
        Value::Text(s) => s.clone(),
        Value::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every case in rust/tests/cases/route-gate.json (decideAccess's own decisions).
    #[test]
    fn decisions_match_node() {
        let dir = portalcast_base::testing::cases();
        let data: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("route-gate.json")).unwrap())
                .unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let now = data["now"].as_u64().unwrap();
        let expires = data["expiresIn"].as_u64().unwrap();
        let accounts: HashMap<i64, Account> = data["accounts"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(id, a)| {
                (
                    id.parse().unwrap(),
                    Account {
                        active: a["isActive"].as_bool().unwrap(),
                        role: a["role"].as_str().unwrap().into(),
                        ended_s: a["endedS"].as_u64(),
                    },
                )
            })
            .collect();
        let mut headers: HashMap<String, Option<String>> = HashMap::new();
        for caller in data["callers"].as_array().unwrap() {
            let header = if let Some(raw) = caller["raw"].as_str() {
                Some(raw.to_string())
            } else if let Some(fields) = caller["fields"].as_array() {
                let fields: Vec<(&str, serde_json::Value)> = fields
                    .iter()
                    .map(|p| (p[0].as_str().unwrap(), p[1].clone()))
                    .collect();
                let ago = caller["ago"].as_u64();
                let (life, from) = ago.map_or((expires, now), |ago| (0, now - ago));
                let mut token = secret.sign(&fields, life, from);
                if caller["spoiled"] == true {
                    let at = token.len() - 5;
                    let other = if token.as_bytes()[at] == b'A' {
                        "B"
                    } else {
                        "A"
                    };
                    token.replace_range(at..=at, other);
                }
                Some(format!("Bearer {token}"))
            } else {
                None
            };
            headers.insert(caller["name"].as_str().unwrap().into(), header);
        }
        for case in data["cases"].as_array().unwrap() {
            let header = &headers[case["caller"].as_str().unwrap()];
            let got = decide(
                case["method"].as_str().unwrap(),
                case["path"].as_str().unwrap(),
                header.as_deref(),
                &secret,
                now,
                |id| accounts.get(&id).cloned(),
            );
            let answer = &case["answer"];
            assert_eq!(got.access(), answer["access"].as_str().unwrap(), "{case}");
            match got {
                Decision::Unauthorized { event } => {
                    let want = answer.get("event").map(|e| {
                        (
                            e["kind"].as_str().unwrap().to_string(),
                            e.get("userId").and_then(|u| u.as_i64()),
                        )
                    });
                    assert_eq!(event.map(|(k, u)| (k.to_string(), u)), want, "{case}");
                }
                Decision::Forbidden { detail, user_id } => {
                    assert_eq!(
                        detail,
                        answer["event"]["detail"].as_str().unwrap(),
                        "{case}"
                    );
                    assert_eq!(user_id, answer["event"]["userId"].as_i64(), "{case}");
                }
                Decision::Allowed { user } => assert_eq!(user, answer["user"], "{case}"),
                Decision::Open => {}
            }
        }
    }

    #[test]
    fn roles_reach_node_encoded() {
        let allowed = |role: serde_json::Value| Decision::Allowed {
            user: serde_json::json!({ "role": role }),
        };
        assert_eq!(allowed("admin".into()).role_header().unwrap(), "admin");
        assert_eq!(
            allowed("ad min\n".into()).role_header().unwrap(),
            "ad%20min%0A"
        );
        assert_eq!(allowed("é".into()).role_header().unwrap(), "%C3%A9");
        assert_eq!(Decision::Open.role_header(), None);
    }

    #[tokio::test]
    async fn a_used_answer_is_marked_once_and_after_a_restart_too() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE refresh_tokens (tokenHash VARCHAR(255) PRIMARY KEY, lastUsedAt DATETIME);
             INSERT INTO refresh_tokens VALUES ('one', NULL), ('two', NULL);",
        )
        .unwrap();
        let db = Arc::new(Mutex::new(conn));
        let last_used = |hash: &str| -> Option<String> {
            let conn = db.lock().unwrap();
            let sql = "SELECT lastUsedAt FROM refresh_tokens WHERE tokenHash = ?1";
            conn.query_row(sql, [hash], |r| r.get(0)).unwrap()
        };
        let marked = async |hash: &str| {
            for _ in 0..500 {
                if last_used(hash).is_some() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("{hash} was not marked");
        };
        let user = serde_json::json!({ "userId": 1, "rt": "one" });
        // The server ended before the mark was written: the next start's gate writes it.
        let accounts = Arc::<Accounts>::default();
        accounts.used.lock().unwrap().insert("one".into());
        accounts.note_use(&user, db.clone());
        let accounts = Arc::<Accounts>::default();
        accounts.note_use(&user, db.clone());
        marked("one").await;
        assert_eq!(last_used("two"), None);
        // It stays the first time, and a sign-in's own token names none.
        let first = last_used("one");
        assert_eq!(mark_used(&db.lock().unwrap(), "one", 1).unwrap(), 0);
        assert_eq!(last_used("one"), first);
        accounts.note_use(&serde_json::json!({ "userId": 1 }), db.clone());
        assert_eq!(accounts.used.lock().unwrap().len(), 1);
    }

    #[test]
    fn accounts_are_read_kept_a_minute_and_forgotten() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, isActive TINYINT(1), role VARCHAR(255), signInsEndedAt DATETIME);
             INSERT INTO users VALUES (1, 1, 'admin', '1970-01-01 00:01:40.900 +00:00'), (2, 0, 'user', NULL), (3, NULL, NULL, NULL);",
        )
        .unwrap();
        let accounts = Accounts::default();
        assert_eq!(
            accounts.load(&conn, 1, 0).unwrap(),
            Some(Account {
                active: true,
                role: "admin".into(),
                ended_s: Some(100)
            })
        );
        assert_eq!(
            accounts.load(&conn, 2, 0).unwrap(),
            Some(Account {
                active: false,
                role: "user".into(),
                ended_s: None
            })
        );
        assert_eq!(
            accounts.load(&conn, 3, 0).unwrap(),
            Some(Account {
                active: false,
                role: "null".into(),
                ended_s: None
            })
        );
        assert_eq!(accounts.load(&conn, 9, 0).unwrap(), None);
        assert!(accounts.cached(1, 59_999).is_some());
        assert!(accounts.cached(1, 60_000).is_none());
        assert!(accounts.cached(9, 0).is_none());
        accounts.forget(1);
        assert!(accounts.cached(1, 0).is_none());
    }
}
