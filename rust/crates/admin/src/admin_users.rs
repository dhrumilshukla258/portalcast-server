//! Admin › Users and the figures about accounts, as src/routes/account/userManagement.ts answers them:
//! GET /api/admin/stats, GET and POST /api/admin/users, PUT and DELETE /api/admin/users/{id}
//! (rust/tests/cases/admin-users.json is recorded from it; its `differs` says where this does otherwise and why).
//!
//! `users` is shared by column. Written here:
//! - a new account: email, name, role, isActive, preferences, passwordHash, salt
//! - a change: name, role, isActive; a new password: passwordHash, salt, resetToken, resetTokenExpires;
//!   signInsEndedAt
//!
//! and updatedAt with each. A deleted account takes its progress, My List and subtitle choices along; what it watched
//! counted in what others see first, so their Homes are made anew (`After::HistoryGone`).
//!
//! - One transaction per change, a writer's from its start: it reads whether the caller still is an admin,
//!   refuses what would leave no active admin, stores the change and ends the sign-ins. Two admins at once
//!   come one after the other.
//! - Switching an account off or on, another role and a new password end its sign-ins. On too: a sign-in
//!   stored while the account was being switched off must not come back with it.
//! - Switched off, deleted or with a new password, it loses its stream links too, and what plays on them ends.
//! - The time is read inside the transaction: hashing and waiting took theirs, and a sign-in may have been
//!   made meanwhile.
//! - A password is hashed before the database is locked, and never gets into what is stored, logged or told.

use crate::accounts_write::{PREFERENCES, hashed, log_ended};
use crate::admin::{Admin, After, Refused, Said, end_sign_ins, must_be_admin, part};
use crate::api::object;
use crate::auth::{Context, issue_refresh_token, made_at, truthy};
use crate::js_json::restringify;
use crate::mail;
use crate::outcome::viewer_labels;
use crate::route_gate::{ACCESS_S, js_truthy};
use crate::secret::Secret;
use crate::security::Event;
use crate::settings::js_trim;
use crate::time::{iso, parse_sequelize_date, sequelize_date};
use hyper::Method;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde_json::Value;
use std::sync::{Mutex, PoisonError};

const DAY_MS: u64 = 24 * 3600 * 1000;
/// The shortest password an admin may give, as at sign-up, in UTF-16 units without the spaces around it.
const MIN_PASSWORD: usize = 8;
/// The kind of the security event of every change here.
const CHANGED: &str = "account_changed";

const NEEDED: &str = "Email and Name are required";
const ROLE: &str = "Role must be user or admin";
const ACTIVE: &str = "isActive must be true or false";
const SHORT: &str = "Password must be at least 8 characters";
const LAST: &str = "This is the last active admin. Make somebody else an admin first.";

/// What the server around it knows.
pub struct Ctx<'a> {
    pub secret: &'a Secret,
    /// The time now, each time it is asked.
    pub now: &'a dyn Fn() -> u64,
    pub figures: Figures,
    /// password.rs ITERATIONS; fewer in tests.
    pub iterations: u32,
}

/// What of the figures is not in the database.
#[derive(Clone, Copy, Default)]
pub struct Figures {
    /// Apps connected now (live_connection.rs).
    pub devices: usize,
    /// Streams played now.
    pub streams: usize,
}

/// A password as it is stored.
pub struct Hashed {
    hash: String,
    salt: String,
}

pub struct NewUser {
    email: String,
    name: String,
    role: &'static str,
    is_active: bool,
}

/// None: stays as it is.
pub struct Change {
    name: Option<String>,
    role: Option<&'static str>,
    is_active: Option<bool>,
}

/// One request; the password beside what is stored of it.
pub enum Asked {
    Stats,
    List,
    Create(NewUser, Option<String>),
    Change(i64, Change, Option<String>),
    Delete(i64),
}

fn no_such_user() -> Refused {
    Refused::new(404, "User not found")
}

impl Asked {
    /// A route of the area `users` (admin.rs) with its JSON body, `Null` when it has none.
    pub fn read(method: &Method, path: &str, body: &Value) -> Result<Asked, Refused> {
        let id = || -> Result<i64, Refused> {
            let id = part(path, 3).filter(|id| id.bytes().all(|b| b.is_ascii_digit()));
            id.and_then(|id| id.parse().ok()).ok_or_else(no_such_user)
        };
        let is_stats = part(path, 2).as_deref() == Some("stats");
        match method.as_str() {
            "GET" if is_stats => Ok(Asked::Stats),
            "GET" => Ok(Asked::List),
            "DELETE" => Ok(Asked::Delete(id()?)),
            _ if !body.is_object() => Err(Refused::bad("Invalid request body")),
            "POST" => Ok(Asked::Create(NewUser::read(body)?, password_in(body)?)),
            _ => Ok(Asked::Change(
                id()?,
                Change::read(body)?,
                password_in(body)?,
            )),
        }
    }

    /// Whether answering it hashes a password: it needs a turn (accounts_write.rs hash_turn), held until
    /// `answer` is done.
    pub fn hashes(&self) -> bool {
        self.password().is_some()
    }

    fn password(&self) -> Option<&str> {
        match self {
            Asked::Create(_, password) | Asked::Change(_, _, password) => password.as_deref(),
            _ => None,
        }
    }
}

fn role_in(role: &Value) -> Result<&'static str, Refused> {
    match role.as_str() {
        Some("user") => Ok("user"),
        Some("admin") => Ok("admin"),
        _ => Err(Refused::bad(ROLE)),
    }
}

fn active_in(active: &Value) -> Result<bool, Refused> {
    active.as_bool().ok_or_else(|| Refused::bad(ACTIVE))
}

/// None: none given.
fn password_in(body: &Value) -> Result<Option<String>, Refused> {
    let Some(password) = body.get("password").filter(|p| truthy(p)) else {
        return Ok(None);
    };
    let password = password
        .as_str()
        .filter(|p| js_trim(p).encode_utf16().count() >= MIN_PASSWORD);
    let password = password.ok_or_else(|| Refused::bad(SHORT))?;
    Ok(Some(password.to_string()))
}

impl NewUser {
    fn read(body: &Value) -> Result<NewUser, Refused> {
        let text = |key: &str| -> Result<&str, Refused> {
            let text = body.get(key).and_then(Value::as_str).map(js_trim);
            text.filter(|text| !text.is_empty())
                .ok_or_else(|| Refused::bad(NEEDED))
        };
        let role = body.get("role").filter(|role| truthy(role));
        Ok(NewUser {
            email: text("email")?.to_lowercase(),
            name: text("name")?.to_string(),
            role: role.map_or(Ok("user"), role_in)?,
            is_active: body.get("isActive").map_or(Ok(true), active_in)?,
        })
    }
}

impl Change {
    fn read(body: &Value) -> Result<Change, Refused> {
        let name = match body.get("name") {
            // The page sends back the null of an account without a name.
            None | Some(Value::Null) => None,
            Some(Value::String(name)) => Some(js_trim(name).to_string()),
            Some(_) => return Err(Refused::bad("Name must be text")),
        };
        Ok(Change {
            name,
            role: body.get("role").map(role_in).transpose()?,
            is_active: body.get("isActive").map(active_in).transpose()?,
        })
    }
}

/// Answers it. Takes a fifth of a second where a password is hashed; the database is not locked meanwhile.
/// The caller carries out `Said::after`, also when nobody waits for the answer any more.
pub fn answer(db: &Mutex<Connection>, asked: &Asked, who: &Admin, x: &Ctx) -> Said {
    let hash = asked.password().map(|password| {
        let (hash, salt) = hashed(password, x.iterations);
        Hashed { hash, salt }
    });
    let mut c = db.lock().unwrap_or_else(PoisonError::into_inner);
    let said = match asked {
        Asked::Stats => read_by(&c, who, |c| stats(c, x.figures, (x.now)())),
        Asked::List => read_by(&c, who, list),
        Asked::Create(user, _) => create(&mut c, user, hash.as_ref(), who, x),
        Asked::Change(id, to, _) => change(&mut c, *id, to, hash.as_ref(), who, x),
        Asked::Delete(id) => delete(&mut c, *id, who, x),
    };
    said.unwrap_or_else(Said::from)
}

fn read_by(
    c: &Connection,
    who: &Admin,
    read: impl FnOnce(&Connection) -> rusqlite::Result<String>,
) -> Result<Said, Refused> {
    must_be_admin(c, who)?;
    Ok(Said::ok(read(c)?))
}

/// A stored time as JavaScript writes it; one in another form as it is stored.
fn date(stored: Option<String>) -> Value {
    let Some(text) = stored else {
        return Value::Null;
    };
    Value::String(parse_sequelize_date(&text).map_or(text, iso))
}

/// How many accounts there are, who signed in lately, and what is going on.
pub fn stats(c: &Connection, figures: Figures, now: u64) -> rusqlite::Result<String> {
    let since = |days: u64| sequelize_date(now.saturating_sub(days * DAY_MS));
    let users = c.query_row(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE isActive = 1), COUNT(*) FILTER (WHERE isActive = 0), \
         COUNT(*) FILTER (WHERE role = 'admin'), COUNT(*) FILTER (WHERE lastLogin >= ?1), COUNT(*) FILTER (WHERE lastLogin >= ?2) FROM users",
        [since(1), since(7)],
        |r| {
            let count = |at: usize| r.get::<_, i64>(at).map(|n| Some(Value::from(n)));
            Ok(object(&[
                ("total", count(0)?),
                ("active", count(1)?),
                ("pending", count(2)?),
                ("admins", count(3)?),
                ("loggedInLast24h", count(4)?),
                ("loggedInLast7d", count(5)?),
            ]))
        },
    )?;
    let recent: Vec<String> = c
        .prepare_cached(
            "SELECT id, name, email, role, lastLogin FROM users WHERE lastLogin IS NOT NULL ORDER BY lastLogin DESC LIMIT 10",
        )?
        .query_map([], |r| {
            Ok(object(&[
                ("id", Some(r.get::<_, i64>(0)?.into())),
                ("name", Some(r.get::<_, Option<String>>(1)?.into())),
                ("email", Some(r.get::<_, Option<String>>(2)?.into())),
                ("role", Some(r.get::<_, Option<String>>(3)?.into())),
                ("lastLogin", Some(date(r.get(4)?))),
            ]))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let Figures { devices, streams } = figures;
    Ok(format!(
        "{{\"users\":{users},\"recentLogins\":[{}],\"connectedDevices\":{devices},\"activeStreams\":{streams}}}",
        recent.join(",")
    ))
}

/// What the page may know of an account; `shown` writes them in this order.
const COLUMNS: &str =
    "id, email, name, role, isActive, avatarUrl, preferences, lastLogin, createdAt, updatedAt";

fn shown(r: &Row) -> rusqlite::Result<String> {
    let text = |at: usize| r.get::<_, Option<String>>(at);
    let active: rusqlite::types::Value = r.get(4)?;
    let is_active = match active {
        rusqlite::types::Value::Null => Value::Null,
        stored => js_truthy(&stored).into(),
    };
    let before = object(&[
        ("id", Some(r.get::<_, i64>(0)?.into())),
        ("email", Some(text(1)?.into())),
        ("name", Some(text(2)?.into())),
        ("role", Some(text(3)?.into())),
        ("isActive", Some(is_active)),
        ("avatarUrl", Some(text(5)?.into())),
    ]);
    let after = object(&[
        ("lastLogin", Some(date(text(7)?))),
        ("createdAt", Some(date(text(8)?))),
        ("updatedAt", Some(date(text(9)?))),
    ]);
    let preferences = format!("{{\"preferences\":{}}}", preferences(text(6)?.as_deref()));
    Ok(joined(&joined(&before, &preferences), &after))
}

/// Two objects as one; neither is empty.
fn joined(first: &str, second: &str) -> String {
    format!("{},{}", &first[..first.len() - 1], &second[1..])
}

/// Preferences as JSON. Some were stored as text within text. What is no JSON is none: one such row does not
/// take the whole list away.
fn preferences(stored: Option<&str>) -> String {
    // Written as JavaScript would; if that cannot be told, at least with the same meaning.
    let plain = |text: &str| -> Option<String> {
        restringify(text).or_else(|| {
            let value: Value = serde_json::from_str(text).ok()?;
            Some(value.to_string())
        })
    };
    let Some(once) = stored.and_then(plain) else {
        return "null".into();
    };
    let inner = serde_json::from_str::<String>(&once).ok();
    inner.and_then(|text| plain(&text)).unwrap_or(once)
}

/// Every account, newest first.
pub fn list(c: &Connection) -> rusqlite::Result<String> {
    let users: Vec<String> = c
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM users ORDER BY createdAt DESC"
        ))?
        .query_map([], shown)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(format!("[{}]", users.join(",")))
}

fn account(c: &Connection, id: i64) -> rusqlite::Result<String> {
    c.prepare_cached(&format!("SELECT {COLUMNS} FROM users WHERE id = ?1"))?
        .query_row([id], shown)
}

/// A writer's transaction from its start, for somebody who is an admin in it.
fn begin<'c>(c: &'c mut Connection, who: &Admin) -> Result<Transaction<'c>, Refused> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    must_be_admin(&tx, who)?;
    Ok(tx)
}

/// For the security log: whose account and what of it, never an address, a name or a value.
fn event(who: &Admin, id: i64, what: &str) -> After {
    After::Event(Event {
        kind: CHANGED.into(),
        ip: who.ip.clone(),
        user_id: who.user,
        path: Some("/api/admin/users".into()),
        detail: Some(format!("user {id} {what}")),
        user_agent: who.agent.clone(),
    })
}

pub fn create(
    c: &mut Connection,
    user: &NewUser,
    hash: Option<&Hashed>,
    who: &Admin,
    x: &Ctx,
) -> Result<Said, Refused> {
    let tx = begin(c, who)?;
    let id: Option<i64> = tx
        .query_row(
            "INSERT INTO users (email, name, role, isActive, preferences, passwordHash, salt, createdAt, updatedAt) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8) ON CONFLICT (email) DO NOTHING RETURNING id",
            params![
                user.email,
                user.name,
                user.role,
                user.is_active,
                PREFERENCES,
                hash.map(|h| &h.hash),
                hash.map(|h| &h.salt),
                sequelize_date((x.now)())
            ],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = id else {
        return Err(Refused::bad("User with this email already exists"));
    };
    let json = account(&tx, id)?;
    tx.commit()?;
    Ok(Said::ok(json).then(event(who, id, "added")))
}

struct Stored {
    email: Option<String>,
    name: Option<String>,
    role: Option<String>,
    is_active: bool,
}

impl Stored {
    fn is_admin(&self) -> bool {
        self.is_active && self.role.as_deref() == Some("admin")
    }
}

fn stored(tx: &Transaction, id: i64) -> Result<Stored, Refused> {
    let found = tx
        .query_row(
            "SELECT email, name, role, isActive FROM users WHERE id = ?1",
            [id],
            |r| {
                Ok(Stored {
                    email: r.get(0)?,
                    name: r.get(1)?,
                    role: r.get(2)?,
                    is_active: js_truthy(&r.get(3)?),
                })
            },
        )
        .optional()?;
    found.ok_or_else(no_such_user)
}

/// Somebody else is an active admin, so this one may go.
fn must_be_another_admin(tx: &Transaction, id: i64) -> Result<(), Refused> {
    let is_there: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM users WHERE id != ?1 AND role = 'admin' AND isActive)",
        [id],
        |r| r.get(0),
    )?;
    if is_there {
        Ok(())
    } else {
        Err(Refused::bad(LAST))
    }
}

pub fn change(
    c: &mut Connection,
    id: i64,
    to: &Change,
    hash: Option<&Hashed>,
    who: &Admin,
    x: &Ctx,
) -> Result<Said, Refused> {
    let tx = begin(c, who)?;
    let old = stored(&tx, id)?;
    let is_own = who.user == Some(id);
    let (goes_off, loses_role) = (to.is_active == Some(false), to.role == Some("user"));
    if is_own && goes_off {
        return Err(Refused::bad("You cannot disable your own account"));
    }
    if is_own && loses_role {
        return Err(Refused::bad("You cannot change your own admin role"));
    }
    if old.is_admin() && (goes_off || loses_role) {
        must_be_another_admin(&tx, id)?;
    }

    let has_new_name = to.name.is_some() && to.name != old.name;
    let has_new_role = to.role.is_some() && to.role != old.role.as_deref();
    let is_switched = to.is_active.is_some_and(|active| active != old.is_active);
    let changed: Vec<&str> = [
        (has_new_name, "name"),
        (has_new_role, "role"),
        (is_switched, "isActive"),
        (hash.is_some(), "password"),
    ]
    .into_iter()
    .filter_map(|(is_changed, name)| is_changed.then_some(name))
    .collect();

    let now = (x.now)();
    if !changed.is_empty() {
        tx.execute(
            "UPDATE users SET name = COALESCE(?1, name), role = COALESCE(?2, role), isActive = COALESCE(?3, isActive), updatedAt = ?4 WHERE id = ?5",
            params![to.name, to.role, to.is_active, sequelize_date(now), id],
        )?;
    }
    if let Some(Hashed { hash, salt }) = hash {
        tx.execute(
            "UPDATE users SET passwordHash = ?1, salt = ?2, resetToken = NULL, resetTokenExpires = NULL WHERE id = ?3",
            params![hash, salt, id],
        )?;
    }
    let reason = if goes_off {
        // Also when it was off before.
        Some("account disabled")
    } else if has_new_role {
        Some("role changed")
    } else if hash.is_some() {
        Some("password set by admin")
    } else {
        is_switched.then_some("account enabled")
    };
    let ended = match reason {
        Some(reason) => end_sign_ins(&tx, id, reason, now)?,
        None => 0,
    };
    let mut json = account(&tx, id)?;
    if is_own && hash.is_some() {
        // Their own password: this sign-in ended with the others, so here is a new one.
        json = joined(&json, &new_sign_in(&tx, id, &old, who, x.secret, now)?);
    }
    tx.commit()?;

    let mut said = Said::ok(json);
    if let Some(reason) = reason {
        log_ended(id, ended, reason);
        said = said.then(After::Forget(id));
    }
    if goes_off || hash.is_some() {
        said = said.then(After::StreamsEnd(viewer_labels(id, old.email.as_deref())));
    }
    if !changed.is_empty() {
        said = said.then(event(who, id, &format!("changed: {}", changed.join(", "))));
    }
    if let (true, Some(true), Some(email)) = (is_switched, to.is_active, &old.email) {
        let name = to.name.as_ref().or(old.name.as_ref());
        let letter = mail::account_approved(name.map_or("", String::as_str), email);
        said = said.then(After::Letter(letter));
    }
    Ok(said)
}

/// `{"accessToken", "refreshToken"}` for an account whose sign-ins ended just now.
fn new_sign_in(
    tx: &Transaction,
    id: i64,
    user: &Stored,
    who: &Admin,
    secret: &Secret,
    now: u64,
) -> rusqlite::Result<String> {
    let ctx = Context {
        secret,
        now_ms: now,
        ip: &who.ip,
    };
    let refresh = issue_refresh_token(tx, &ctx, id, "web")?;
    let access = secret.sign(
        &[
            ("userId", id.into()),
            ("email", user.email.clone().into()),
            ("role", user.role.clone().into()),
        ],
        ACCESS_S,
        made_at(&ctx, Some(now / 1000)),
    );
    Ok(object(&[
        ("accessToken", Some(access.into())),
        ("refreshToken", Some(refresh.into())),
    ]))
}

/// What goes with an account. Its refresh tokens stay a week, ended, so that one shown again is known.
const BELONGINGS: [&str; 4] = [
    "DELETE FROM user_progress WHERE userId = ?1",
    "DELETE FROM user_list WHERE userId = ?1",
    "DELETE FROM subtitle_choices WHERE userId = ?1",
    "DELETE FROM users WHERE id = ?1",
];

pub fn delete(c: &mut Connection, id: i64, who: &Admin, x: &Ctx) -> Result<Said, Refused> {
    let tx = begin(c, who)?;
    let old = stored(&tx, id)?;
    if who.user == Some(id) {
        return Err(Refused::bad("You cannot delete your own account"));
    }
    if old.is_admin() {
        must_be_another_admin(&tx, id)?;
    }
    let reason = "account deleted";
    let ended = end_sign_ins(&tx, id, reason, (x.now)())?;
    let (profiles, watched) = crate::viewer::history_of(&tx, id)?;
    for sql in BELONGINGS {
        tx.execute(sql, [id])?;
    }
    tx.commit()?;
    log_ended(id, ended, reason);
    let json = object(&[
        ("success", Some(true.into())),
        ("message", Some("User deleted successfully".into())),
    ]);
    let mut said = Said::ok(json)
        .then(After::Forget(id))
        .then(After::StreamsEnd(viewer_labels(id, old.email.as_deref())));
    if !profiles.is_empty() {
        said = said.then(After::HistoryGone {
            user: id,
            profiles,
            watched,
        });
    }
    Ok(said.then(event(who, id, "deleted")))
}

#[cfg(test)]
#[path = "admin_users_tests.rs"]
mod tests;
