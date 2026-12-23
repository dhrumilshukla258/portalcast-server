//! What every Admin route answered here shares: who asks, what an answer is, and what follows it.
//!
//! - Which route belongs to which area: ROUTES. Which areas are answered here, and with what: admin_desk.rs.
//! - The route gate let the caller through, but what it knows may be a minute old: `must_be_admin` reads the
//!   role again, in the transaction that writes.
//! - An answer is a list of allowed fields, never "the row without these". Every change is an `After::Event`
//!   with the thing's name, never its value.
//! - `After` is carried out also when the caller has hung up. While Node lives, `Setting`, `Overrides`,
//!   `HistoryGone` and `Profile` are told to it before the answer goes out.

use crate::api::error;
use crate::mail::Letter;
use crate::security::Event;
use crate::time::sequelize_date;
use hyper::Method;
use rusqlite::{Connection, Transaction, params};

/// Who asks.
#[derive(Clone, Debug)]
pub struct Admin {
    /// None: the recovery password, which is no account's.
    pub user: Option<i64>,
    pub ip: String,
    pub agent: Option<String>,
}

/// What is to be done once the change is stored (admin_desk.rs).
#[allow(dead_code)] // no area says `Job` yet, and only tests read which profile it is
pub enum After {
    /// For the security log.
    Event(Event),
    /// This setting was saved or reset: both programs read it again.
    Setting(String),
    /// Names, places or hidden titles changed: apps must not keep their lists.
    Overrides,
    /// Which guide a channel shows changed: one that is seen again may have run out. No list of the apps shows it.
    Guide,
    /// What is stored about titles changed.
    Titles,
    /// The provider's configuration changed: apps are told.
    Config,
    /// This profile's lists are gone or another one is active.
    Profile(i64),
    Letter(Letter),
    /// This account's role changed or its sign-ins ended: the gate forgets what it knows of it.
    Forget(i64),
    /// The links of this viewer end, with what is open on them (stream_tokens.rs `end_viewer`): all their names.
    StreamsEnd(Vec<String>),
    /// This account is gone with what it watched, on these profiles: the versions of the Homes move, and Node's
    /// (home_version.rs `account_gone`).
    HistoryGone {
        user: i64,
        profiles: Vec<i64>,
        watched: bool,
    },
    /// This job is to run now.
    Job(&'static str),
}

/// An answer and what follows it.
pub struct Said {
    pub status: u16,
    pub json: String,
    pub after: Vec<After>,
}

impl Said {
    /// 200 with nothing to follow.
    pub fn ok(json: String) -> Said {
        Said {
            status: 200,
            json,
            after: Vec::new(),
        }
    }

    pub fn then(mut self, after: After) -> Said {
        self.after.push(after);
        self
    }
}

/// Why something is not done. Nothing of it was stored. The message goes out: it names no value.
#[derive(Debug, PartialEq)]
pub struct Refused {
    pub status: u16,
    pub message: String,
}

impl Refused {
    pub fn new(status: u16, message: impl Into<String>) -> Refused {
        Refused {
            status,
            message: message.into(),
        }
    }

    /// 400.
    pub fn bad(message: impl Into<String>) -> Refused {
        Refused::new(400, message)
    }

    /// What was not foreseen: the reason goes to the log only.
    pub fn broken(why: &str) -> Refused {
        crate::log(serde_json::json!({ "event": "admin_route_failed", "error": why }));
        Refused::new(500, "Internal Server Error")
    }
}

impl From<rusqlite::Error> for Refused {
    fn from(error: rusqlite::Error) -> Refused {
        Refused::broken(&error.to_string())
    }
}

impl From<Refused> for Said {
    fn from(refused: Refused) -> Said {
        Said {
            status: refused.status,
            json: error(&refused.message),
            after: Vec::new(),
        }
    }
}

/// Every Admin route of the web app: its area (the name for `RUST_LEAVE`), method and path. `*` is one part
/// of a path that is not empty.
const ROUTES: &[(&str, &str, &str)] = &[
    ("settings", "GET", "/api/admin/settings"),
    ("settings", "PUT", "/api/admin/settings/*"),
    ("settings", "DELETE", "/api/admin/settings/*"),
    ("settings", "POST", "/api/admin/settings/test-email"),
    ("settings", "GET", "/api/admin/jobs"),
    ("settings", "POST", "/api/admin/jobs/*/run"),
    ("settings", "GET", "/api/admin/setup-guide"),
    ("settings", "PUT", "/api/admin/setup-guide"),
    ("settings", "GET", "/api/admin/security/summary"),
    ("settings", "GET", "/api/admin/security/events"),
    ("settings", "GET", "/api/admin/security/bans"),
    ("settings", "POST", "/api/admin/security/bans"),
    ("settings", "DELETE", "/api/admin/security/bans/*"),
    ("settings", "GET", "/api/admin/security/sessions/*"),
    ("settings", "POST", "/api/admin/security/sessions/*/revoke"),
    ("figures", "GET", "/api/admin/stats"),
    ("users", "GET", "/api/admin/users"),
    ("users", "POST", "/api/admin/users"),
    ("users", "PUT", "/api/admin/users/*"),
    ("users", "DELETE", "/api/admin/users/*"),
    ("profiles", "GET", "/api/profiles"),
    ("profiles", "POST", "/api/profiles"),
    ("profiles", "GET", "/api/profiles/*"),
    ("profiles", "PUT", "/api/profiles/*"),
    ("profiles", "DELETE", "/api/profiles/*"),
    ("profiles", "POST", "/api/profiles/*/activate"),
    ("profiles", "POST", "/api/profiles/*/enable"),
    ("profiles", "POST", "/api/profiles/*/disable"),
    ("profiles", "GET", "/api/config"),
    ("profiles", "POST", "/api/config"),
    ("profiles", "POST", "/api/clear-cache"),
    ("profiles", "GET", "/api/admin/title-words/*"),
    ("profiles", "PUT", "/api/admin/title-words/*"),
    ("content", "GET", "/api/admin/genres"),
    ("content", "POST", "/api/admin/genres/*"),
    ("content", "PUT", "/api/admin/genres/*/reorder"),
    ("content", "PUT", "/api/admin/genres/*/*"),
    ("content", "DELETE", "/api/admin/genres/*/order"),
    ("content", "DELETE", "/api/admin/genres/*/*"),
    ("content", "GET", "/api/admin/items"),
    ("content", "PUT", "/api/admin/items/*/*/reorder"),
    ("content", "PUT", "/api/admin/items/*/*"),
    ("content", "DELETE", "/api/admin/items/*/*"),
    ("content", "GET", "/api/admin/channel-guides"),
    ("content", "GET", "/api/admin/channel-guides/*"),
    ("content", "PUT", "/api/admin/channel-guides/*"),
    ("failures", "GET", "/api/admin/stream-failures"),
    ("failures", "POST", "/api/admin/stream-failures/*/test"),
    ("failures", "POST", "/api/admin/stream-failures/*/unhide"),
    ("failures", "DELETE", "/api/admin/stream-failures/*"),
    ("figures", "GET", "/api/admin/overview"),
    ("figures", "GET", "/api/admin/streams"),
    ("figures", "GET", "/api/admin/portal-metrics"),
    ("titles-admin", "GET", "/api/admin/titles/*/images"),
    ("titles-admin", "POST", "/api/admin/titles/*/images"),
    ("titles-admin", "POST", "/api/admin/titles/*/images/upload"),
    ("titles-admin", "DELETE", "/api/admin/titles/*/images/*"),
    ("titles-admin", "GET", "/api/admin/titles/*/match"),
    ("titles-admin", "POST", "/api/admin/titles/*/match"),
    ("titles-admin", "GET", "/api/admin/titles/*/merges"),
    ("titles-admin", "GET", "/api/admin/titles/merge-search"),
    ("titles-admin", "POST", "/api/admin/titles/*/merge"),
    ("titles-admin", "DELETE", "/api/admin/title-merges"),
    ("titles-admin", "GET", "/api/admin/libraries"),
    ("titles-admin", "POST", "/api/admin/libraries"),
    ("titles-admin", "PUT", "/api/admin/libraries/*"),
    ("titles-admin", "DELETE", "/api/admin/libraries/*"),
    ("titles-admin", "POST", "/api/admin/libraries/*/scan"),
    ("titles-admin", "GET", "/api/admin/libraries/browse"),
    ("titles-admin", "GET", "/api/admin/libraries/match-search"),
    ("titles-admin", "GET", "/api/admin/libraries/*/items"),
    ("titles-admin", "POST", "/api/admin/libraries/items/*/match"),
    ("titles-admin", "GET", "/api/admin/jellyfin/test"),
];

fn fits(pattern: &str, path: &str) -> bool {
    let mut parts = path.split('/');
    pattern.split('/').all(|wanted| {
        parts
            .next()
            .is_some_and(|part| part == wanted || (wanted == "*" && !part.is_empty()))
    }) && parts.next().is_none()
}

/// Whose route this is; None: no Admin route.
pub fn area(method: &Method, path: &str) -> Option<&'static str> {
    ROUTES
        .iter()
        .find(|(_, its, pattern)| *its == method.as_str() && fits(pattern, path))
        .map(|(area, ..)| *area)
}

/// The `at`th part of a path (0 is `api`), percent-decoded. None: not there, or not text.
pub fn part(path: &str, at: usize) -> Option<String> {
    let raw = path.strip_prefix('/')?.split('/').nth(at)?.as_bytes();
    let hex = |b: Option<&u8>| char::from(*b?).to_digit(16);
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while let Some(b) = raw.get(i) {
        if *b == b'%' {
            let value = hex(raw.get(i + 1))? * 16 + hex(raw.get(i + 2))?;
            bytes.push(u8::try_from(value).ok()?);
            i += 3;
        } else {
            bytes.push(*b);
            i += 1;
        }
    }
    String::from_utf8(bytes).ok()
}

/// Whoever asks is an admin now. For a change: in the transaction that makes it.
pub fn must_be_admin(c: &Connection, who: &Admin) -> Result<(), Refused> {
    let Some(user) = who.user else {
        return Ok(());
    };
    let is_admin: bool = c
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM users WHERE id = ?1 AND role = 'admin' AND isActive)",
        )?
        .query_row([user], |r| r.get(0))?;
    if is_admin {
        Ok(())
    } else {
        Err(Refused::new(403, "Forbidden"))
    }
}

/// Whoever is signed in as this account is not any more (RefreshTokens.ts revokeAllForUser): no refresh
/// token, no access token made until now, no pairing code it approved. How many sign-ins ended. After it:
/// `After::Forget`.
pub fn end_sign_ins(
    tx: &Transaction,
    user: i64,
    reason: &str,
    now: u64,
) -> rusqlite::Result<usize> {
    let now = sequelize_date(now);
    tx.execute("DELETE FROM device_codes WHERE userId = ?1", [user])?;
    tx.execute(
        "UPDATE users SET signInsEndedAt = ?1 WHERE id = ?2",
        params![now, user],
    )?;
    tx.execute(
        "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = ?2, updatedAt = ?1 WHERE userId = ?3 AND revokedAt IS NULL",
        params![now, reason, user],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(method: &str, path: &str) -> Option<&'static str> {
        area(&method.parse().unwrap(), path)
    }

    #[test]
    fn every_route_has_its_area() {
        assert_eq!(asks("GET", "/api/admin/settings"), Some("settings"));
        assert_eq!(
            asks("PUT", "/api/admin/settings/logLevel"),
            Some("settings")
        );
        assert_eq!(
            asks("DELETE", "/api/admin/security/bans/2001%3Adb8%3A%3A1"),
            Some("settings")
        );
        assert_eq!(asks("PUT", "/api/admin/users/7"), Some("users"));
        assert_eq!(
            asks("GET", "/api/admin/titles/merge-search"),
            Some("titles-admin")
        );
        // Another method, a part too many, an empty part, a path that only begins like one.
        assert_eq!(asks("PATCH", "/api/admin/settings"), None);
        assert_eq!(asks("GET", "/api/admin/settings/logLevel"), None);
        assert_eq!(asks("PUT", "/api/admin/settings/"), None);
        assert_eq!(asks("PUT", "/api/admin/settings/a/b"), None);
        assert_eq!(asks("GET", "/api/admin/settingsx"), None);
        assert_eq!(asks("GET", "/api/admin/content-meta/status"), None);
    }

    #[test]
    fn parts_of_a_path_are_decoded() {
        assert_eq!(
            part("/api/admin/x/a%20b%C3%A9", 3).as_deref(),
            Some("a b\u{e9}")
        );
        assert_eq!(part("/api/admin", 1).as_deref(), Some("admin"));
        for bad in [
            "/api/%", "/api/%2", "/api/%zz", "/api/%+1", "/api/%ff", "/api",
        ] {
            assert_eq!(part(bad, 1), None, "{bad}");
        }
    }

    fn who(user: Option<i64>) -> Admin {
        Admin {
            user,
            ip: "203.0.113.5".into(),
            agent: None,
        }
    }

    #[test]
    fn the_role_is_the_one_stored_now() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        c.execute_batch(
            "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES \
             (1, 'a@example.org', 'admin', 1, '', ''), (2, 'b@example.org', 'admin', 0, '', ''), (3, 'c@example.org', 'user', 1, '', '');
             INSERT INTO refresh_tokens (tokenHash, userId, family, expiresAt, revokedAt, createdAt, updatedAt) VALUES \
             ('t1', 1, 'f1', '', NULL, '', ''), ('t2', 1, 'f2', '', 'before', '', ''), ('t3', 3, 'f3', '', NULL, '', '');
             INSERT INTO device_codes (deviceCode, userId, createdAt, updatedAt) VALUES ('d', 1, '', '');",
        )
        .unwrap();
        assert_eq!(must_be_admin(&c, &who(None)), Ok(()));
        assert_eq!(must_be_admin(&c, &who(Some(1))), Ok(()));
        for user in [2, 3, 4] {
            let refused = must_be_admin(&c, &who(Some(user))).unwrap_err();
            assert_eq!(Said::from(refused).json, r#"{"error":"Forbidden"}"#);
        }
        let tx = c.transaction().unwrap();
        assert_eq!(end_sign_ins(&tx, 1, "revoked by admin", 0).unwrap(), 1);
        tx.commit().unwrap();
        let left = "SELECT (SELECT COUNT(*) FROM device_codes) + (SELECT COUNT(*) FROM refresh_tokens WHERE revokedAt IS NULL) * 10 \
                    + (SELECT signInsEndedAt = '1970-01-01 00:00:00.000 +00:00' FROM users WHERE id = 1) * 100";
        let left: i64 = c.query_row(left, [], |r| r.get(0)).unwrap();
        assert_eq!(left, 110);
    }
}
