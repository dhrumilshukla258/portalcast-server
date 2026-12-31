//! Accounts made and passwords set: POST /api/auth/signup, forgot-password and reset-password
//! (src/routes/account/auth.ts), /api/auth/setup (setup.ts) and /api/auth/admin
//! (src/routes/providerConfig.ts). rust/tests/cases/accounts.json is recorded from them.
//!
//! `users` is shared with Node by column. Written here, never a whole row:
//! - sign-up: a new row's email, name, role, isActive, preferences, passwordHash, salt
//! - forgotten password: resetToken, resetTokenExpires
//! - new password: passwordHash, salt, resetToken, resetTokenExpires, signInsEndedAt
//! - set-up: a new row as sign-up, and lastLogin; or an account's name (when it has none), role,
//!   isActive, passwordHash, salt, resetToken, resetTokenExpires, lastLogin, signInsEndedAt
//!
//! and updatedAt with each.
//!
//! - Sign-up answers the same whether the address has an account or not, after the same work.
//! - A reset letter goes to an account that is switched on and has a password of its own, at most
//!   every ten minutes; the answer is always the same.
//! - A new password ends the account's sign-ins in the same transaction: its refresh tokens, its
//!   access tokens (`signInsEndedAt`, route_gate.rs is_over) and the pairing codes it approved. Its
//!   stream links end right after (`Made::streams_end`).
//! - Set-up looks for an admin and makes one in one transaction, so two at once give one. An account
//!   it takes over loses its sign-ins, pairing codes, stream links and reset link.
//! - An account that is not switched on and becomes an admin's by a sign-in starts over (`start_over`).
//!
//! Hashing a password takes a fifth of a second of one core. TURNS lets three at a time have a thread,
//! here or in Node, so that no flood of them takes the threads the database needs or Node's only one.
//!
//! What Node would answer in a way not matched here (an address that is not ASCII, a password that
//! is not text) is left to it (None).

use crate::api::{error, object};
use crate::auth::{
    Context, Outcome, account_by_email, issue_refresh_token, normalized_email, reply, signed_in,
    token_hash, truthy,
};
use crate::mail::{self, Letter};
use crate::password::{ITERATIONS, pbkdf2_sha512, secure_compare};
use crate::settings::{Settings, js_string, js_trim};
use crate::sign_in_page::{MIN_PASSWORD, mark_set_up, needs_set_up};
use crate::time::{parse_sequelize_date, sequelize_date};
use hyper::StatusCode;
use portalcast_net::outcome::viewer_labels;
use rusqlite::types::Value as Stored;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

const SIGNUP: &str = "/api/auth/signup";
const FORGOT: &str = "/api/auth/forgot-password";
const RESET: &str = "/api/auth/reset-password";
const SETUP: &str = "/api/auth/setup";
const ADMIN: &str = "/api/auth/admin";

/// What is answered here, all POST with a JSON object.
pub const ROUTES: [&str; 5] = [SIGNUP, FORGOT, RESET, SETUP, ADMIN];

/// How long a reset link works, and how long an account waits for the next one.
const RESET_MS: u64 = 60 * 60 * 1000;
const NEXT_RESET_MS: u64 = 10 * 60 * 1000;
/// The admin password's token (jwt.ts createJWT's default).
const ADMIN_TOKEN_S: u64 = 24 * 60 * 60;
/// The largest body hapi takes for the set-up (setup.ts maxBytes).
const MAX_SETUP: usize = 16 * 1024;
pub const PREFERENCES: &str =
    r#"{"preferredContentType":"movie","favorites":[],"recentChannels":[]}"#;

/// Who may hash a password now, one each: sign-ups wait for each other only, and an address somebody
/// is signed in from has a turn that strangers cannot take.
struct Turns {
    anyone: Semaphore,
    known: Semaphore,
    sign_up: Semaphore,
}

static TURNS: Turns = Turns::new();
/// How long a request waits for its turn to hash.
const TURN_WITHIN: Duration = Duration::from_secs(3);

/// The routes that hash a password.
pub fn hashes(path: &str) -> bool {
    matches!(path, "/api/auth/login" | SIGNUP | RESET | SETUP)
}

/// The turn of a request to a route that hashes; it is held until the hash is made. `is_known` (is
/// somebody signed in from that address?) is only asked when there is a queue. None: it is too long.
pub async fn hash_turn(
    path: &str,
    is_known: impl Future<Output = bool>,
) -> Option<SemaphorePermit<'static>> {
    TURNS.take(path, TURN_WITHIN, is_known).await.ok()
}

impl Turns {
    const fn new() -> Turns {
        Turns {
            anyone: Semaphore::const_new(1),
            known: Semaphore::const_new(1),
            sign_up: Semaphore::const_new(1),
        }
    }

    async fn take(
        &self,
        path: &str,
        limit: Duration,
        is_known: impl Future<Output = bool>,
    ) -> Result<SemaphorePermit<'_>, ()> {
        let turn = async {
            if path == SIGNUP {
                return self.sign_up.acquire().await;
            }
            if let Ok(turn) = self.anyone.try_acquire() {
                return Ok(turn);
            }
            if !is_known.await {
                return self.anyone.acquire().await;
            }
            tokio::select! {
                turn = self.known.acquire() => turn,
                turn = self.anyone.acquire() => turn,
            }
        };
        let turn = tokio::time::timeout(limit, turn).await;
        turn.map_err(|_| ())?.map_err(|_| ())
    }
}

/// Whether somebody is signed in from this address: a refresh token given out there still lives.
pub fn is_known(conn: &Connection, ip: &str, now_ms: u64) -> bool {
    let found = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM refresh_tokens WHERE ip = ?1 AND revokedAt IS NULL AND expiresAt > ?2)",
        params![ip, sequelize_date(now_ms)],
        |r| r.get(0),
    );
    found.unwrap_or(false)
}

/// The settings these routes read, for one request.
pub struct Config {
    admin_email: String,
    /// ADMIN_PASSWORD; None when unset or empty.
    admin_password: Option<String>,
    /// The public address from the settings, `https://host`.
    origin: Option<String>,
    iterations: u32,
}

impl Config {
    pub fn from(settings: &Settings) -> Config {
        Config {
            admin_email: settings.text("adminEmail").to_string(),
            admin_password: std::env::var("ADMIN_PASSWORD")
                .ok()
                .filter(|p| !p.is_empty()),
            origin: crate::auth::public_origin(settings.text("publicBaseUrl")),
            iterations: ITERATIONS,
        }
    }
}

/// An answer and what is to be done once it is made.
pub struct Made {
    pub outcome: Outcome,
    /// To send in the background (mail.rs send_later).
    pub letters: Vec<Letter>,
    /// The admin email was saved: both programs read their settings again.
    pub is_setting_saved: bool,
    /// This account's role changed or its sign-ins ended: the gate forgets what it knows of it.
    pub changed: Option<i64>,
    /// The links of these names of a viewer end, with what is open on them (stream_tokens.rs `end_viewer`).
    pub streams_end: Vec<String>,
}

impl From<Outcome> for Made {
    fn from(outcome: Outcome) -> Made {
        Made {
            outcome,
            letters: Vec::new(),
            is_setting_saved: false,
            changed: None,
            streams_end: Vec::new(),
        }
    }
}

/// One of ROUTES with this body, of `size` bytes. None: left to Node. Takes a fifth of a second
/// where a password is hashed; the database is not locked meanwhile.
pub fn answer(
    path: &str,
    db: &Mutex<Connection>,
    ctx: &Context,
    config: &Config,
    body: &Value,
    size: usize,
) -> Option<Made> {
    match path {
        SIGNUP => sign_up(db, ctx, config, body),
        FORGOT => forgotten(db, ctx, config, body),
        RESET => new_password(db, ctx, config, body),
        SETUP if size <= MAX_SETUP => set_up(db, ctx, config, body),
        ADMIN => Some(admin(db, ctx, config, body).into()),
        _ => None,
    }
}

fn lock(db: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    db.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes from the start: two requests come one after the other, also when Node has one of them.
fn writing(conn: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
}

fn refused(message: &str) -> Outcome {
    reply(StatusCode::BAD_REQUEST, error(message))
}

/// Node's answer to anything unforeseen.
fn broken(route: &str, why: &str) -> Outcome {
    crate::log(
        serde_json::json!({ "event": "account_route_failed", "route": route, "error": why }),
    );
    reply(
        StatusCode::INTERNAL_SERVER_ERROR,
        error("Internal Server Error"),
    )
}

fn done(message: &str) -> Outcome {
    reply(
        StatusCode::OK,
        object(&[
            ("success", Some(true.into())),
            ("message", Some(message.into())),
        ]),
    )
}

/// `body?.key?.trim()` and the like: "" when it is missing; None for what has no such function,
/// where Node fails.
fn text<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    match body.get(key) {
        None | Some(Value::Null) => Some(""),
        Some(value) => value.as_str(),
    }
}

/// auth.ts passwordRegex: eight characters or more on one line (JavaScript counts UTF-16 units),
/// with a capital, a digit and one of these signs.
fn is_good_password(password: &str) -> bool {
    const SIGNS: &str = "!@#$%^&*()_+-=[]{};':\"\\|,.<>/?";
    let has = |fits: fn(char) -> bool| password.contains(fits);
    has(|c| c.is_ascii_uppercase())
        && has(|c| c.is_ascii_digit())
        && has(|c| SIGNS.contains(c))
        && !has(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
        && password.encode_utf16().count() >= 8
}

const WEAK: &str = "Password is not matching its criteria";

fn random_hex<const N: usize>() -> String {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system's random source");
    hex(&bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// password.ts hashPassword: what `passwordHash` and `salt` hold.
pub fn hashed(password: &str, iterations: u32) -> (String, String) {
    let salt = random_hex::<16>();
    let hash = pbkdf2_sha512(password.as_bytes(), salt.as_bytes(), iterations);
    (format!("{iterations}${}", hex(&hash)), salt)
}

fn sign_up(db: &Mutex<Connection>, ctx: &Context, config: &Config, body: &Value) -> Option<Made> {
    let (Some(email), Some(name)) = (text(body, "email"), text(body, "name")) else {
        return Some(broken("signup", "an email or name that is not text").into());
    };
    let (email, name) = (normalized_email(email), js_trim(name));
    let password = body.get("password").unwrap_or(&Value::Null);
    if email.is_empty() || name.is_empty() || !truthy(password) {
        return Some(refused("Missing email, name, or password").into());
    }
    let password = password.as_str()?;
    if !is_good_password(password) {
        return Some(refused(WEAK).into());
    }
    // Before the account is looked for: a known address takes as long as a new one.
    let (hash, salt) = hashed(password, config.iterations);
    let made = lock(db).execute(
        "INSERT INTO users (email, name, role, isActive, preferences, passwordHash, salt, createdAt, updatedAt) \
         VALUES (?1, ?2, 'user', 0, ?3, ?4, ?5, ?6, ?6) ON CONFLICT (email) DO NOTHING",
        params![email, name, PREFERENCES, hash, salt, sequelize_date(ctx.now_ms)],
    );
    let is_new = match made {
        Ok(rows) => rows == 1,
        Err(e) => return Some(broken("signup", &e.to_string()).into()),
    };
    let mut made = Made::from(done(
        "Signup successful. Your request for access has been submitted. Please wait for administrator approval.",
    ));
    if is_new {
        made.letters = mail::approval_requests(&config.admin_email, name, &email);
    }
    Some(made)
}

fn forgotten(db: &Mutex<Connection>, ctx: &Context, config: &Config, body: &Value) -> Option<Made> {
    let Some(email) = text(body, "email") else {
        return Some(broken("forgot-password", "an email that is not text").into());
    };
    let email = normalized_email(email);
    if email.is_empty() {
        return Some(refused("Missing email").into());
    }
    let token = random_hex::<32>();
    let mut conn = lock(db);
    // One statement for every address: it fits only an account that may have a letter now.
    let mut run = || -> rusqlite::Result<Option<String>> {
        let tx = writing(&mut conn)?;
        let found = tx
            .query_row(
                "UPDATE users SET resetToken = ?1, resetTokenExpires = ?2, updatedAt = ?3 \
                 WHERE email = ?4 AND passwordHash != '' AND isActive \
                   AND (resetTokenExpires IS NULL OR resetTokenExpires <= ?5) RETURNING email",
                params![
                    // Only its hash: a leaked database holds no working link.
                    token_hash(&token),
                    sequelize_date(ctx.now_ms + RESET_MS),
                    sequelize_date(ctx.now_ms),
                    email,
                    // The last one was asked for that long ago.
                    sequelize_date(ctx.now_ms + RESET_MS - NEXT_RESET_MS),
                ],
                |r| r.get(0),
            )
            .optional()?;
        tx.commit()?;
        Ok(found)
    };
    let found = match run() {
        Ok(found) => found,
        Err(e) => return Some(broken("forgot-password", &e.to_string()).into()),
    };
    let letter = found.map(|email| mail::password_reset(&email, config.origin.as_deref(), &token));
    let outcome = done("If an account exists for that email, a reset link has been sent.");
    Some(Made {
        letters: letter.into_iter().collect(),
        ..Made::from(outcome)
    })
}

fn new_password(
    db: &Mutex<Connection>,
    ctx: &Context,
    config: &Config,
    body: &Value,
) -> Option<Made> {
    let token = body.get("token").unwrap_or(&Value::Null);
    let password = body.get("password").unwrap_or(&Value::Null);
    if !truthy(token) || !truthy(password) {
        return Some(refused("Missing token or password").into());
    }
    let (token, password) = (token.as_str()?, password.as_str()?);
    if !is_good_password(password) {
        return Some(refused(WEAK).into());
    }
    let hash = token_hash(token);
    let found: rusqlite::Result<Option<(i64, Option<String>, Stored)>> = lock(db)
        .query_row(
            "SELECT id, email, resetTokenExpires FROM users WHERE resetToken = ?1",
            [&hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional();
    let invalid = || {
        Made::from(Outcome {
            event: Some(("reset_token_invalid", None, None)),
            ..refused("Invalid or expired reset token")
        })
    };
    let (user, email) = match found {
        Err(e) => return Some(broken("reset-password", &e.to_string()).into()),
        Ok(None | Some((_, _, Stored::Null))) => return Some(invalid()),
        Ok(Some((user, email, Stored::Text(ends)))) => {
            if ctx.now_ms > parse_sequelize_date(&ends)? {
                return Some(invalid());
            }
            (user, email)
        }
        Ok(Some(_)) => return None,
    };
    let (password_hash, salt) = hashed(password, config.iterations);
    let mut conn = lock(db);
    let mut run = || -> rusqlite::Result<Option<usize>> {
        let tx = writing(&mut conn)?;
        // The token once more: another request may have used it while the password was hashed.
        let changed = tx.execute(
            "UPDATE users SET passwordHash = ?1, salt = ?2, resetToken = NULL, resetTokenExpires = NULL, updatedAt = ?3 \
             WHERE id = ?4 AND resetToken = ?5",
            params![password_hash, salt, sequelize_date(ctx.now_ms), user, hash],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let ended = end_sign_ins(&tx, ctx, user, "password reset")?;
        tx.commit()?;
        Ok(Some(ended))
    };
    Some(match run() {
        Ok(Some(ended)) => {
            log_ended(user, ended, "password reset");
            Made {
                changed: Some(user),
                streams_end: viewer_labels(user, email.as_deref()),
                ..Made::from(done("Password reset successfully. You can now log in."))
            }
        }
        Ok(None) => invalid(),
        Err(e) => broken("reset-password", &e.to_string()).into(),
    })
}

/// Whoever is signed in as this account is not any more (RefreshTokens.ts revokeAllForUser): no refresh
/// token, no access token made until now, no pairing code it approved. How many sign-ins ended.
fn end_sign_ins(
    tx: &Transaction,
    ctx: &Context,
    user: i64,
    reason: &str,
) -> rusqlite::Result<usize> {
    tx.execute("DELETE FROM device_codes WHERE userId = ?1", [user])?;
    // Now, not when the request came: hashing took its time, and a token may have been made meanwhile.
    let ended = ctx.now_ms.max(crate::time::now_ms());
    tx.execute(
        "UPDATE users SET signInsEndedAt = ?1 WHERE id = ?2",
        params![sequelize_date(ended), user],
    )?;
    tx.execute(
        "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = ?2, updatedAt = ?1 WHERE userId = ?3 AND revokedAt IS NULL",
        params![sequelize_date(ctx.now_ms), reason, user],
    )
}

/// An account nobody has let in, or that was switched off, becomes an admin's: whatever was set up on it before ends,
/// its password and reset link too. How many sign-ins ended.
pub(crate) fn start_over(
    tx: &Transaction,
    ctx: &Context,
    user: i64,
    reason: &str,
) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE users SET passwordHash = NULL, salt = NULL, resetToken = NULL, resetTokenExpires = NULL WHERE id = ?1",
        [user],
    )?;
    end_sign_ins(tx, ctx, user, reason)
}

pub fn log_ended(user: i64, count: usize, reason: &str) {
    if count > 0 {
        crate::log(
            serde_json::json!({ "event": "sessions_revoked", "userId": user, "count": count, "reason": reason }),
        );
    }
}

/// setup.ts EMAIL_RE, `^[^\s@]+@[^\s@]+\.[^\s@]+$`, for ASCII text.
fn looks_like_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    // Not at its beginning or end.
    let mut inner = domain.chars();
    let _ = (inner.next(), inner.next_back());
    let has_inner_dot = inner.as_str().contains('.');
    !local.is_empty()
        && has_inner_dot
        && !domain.contains('@')
        && !email.contains(char::is_whitespace)
}

fn set_up(db: &Mutex<Connection>, ctx: &Context, config: &Config, body: &Value) -> Option<Made> {
    let over = || {
        Made::from(reply(
            StatusCode::CONFLICT,
            error("Setup is already done. Sign in instead."),
        ))
    };
    let failed = |e: rusqlite::Error| Made::from(broken("setup", &e.to_string()));
    let is_password_set = config.admin_password.is_some();
    match needs_set_up(&lock(db), is_password_set) {
        Ok(true) => {}
        Ok(false) => return Some(over()),
        Err(e) => return Some(failed(e)),
    }
    // `String(value || "")`
    let given = |key: &str| {
        body.get(key)
            .filter(|v| truthy(v))
            .map_or(String::new(), js_string)
    };
    let email = normalized_email(&given("email"));
    let name = first_units(js_trim(&given("name")), 80);
    let name = if name.is_empty() {
        "Administrator"
    } else {
        &name
    };
    let password = given("password");
    let client_type = match body.get("clientType") {
        Some(v) if truthy(v) => v.as_str()?,
        _ => "web",
    };
    if !looks_like_email(&email) {
        return Some(refused("Enter a valid email address").into());
    }
    if password.encode_utf16().count() < MIN_PASSWORD as usize {
        let message = format!("Use a password of at least {MIN_PASSWORD} characters");
        return Some(refused(&message).into());
    }
    let (hash, salt) = hashed(&password, config.iterations);
    let now = sequelize_date(ctx.now_ms);
    let mut conn = lock(db);
    let mut run = || -> rusqlite::Result<Option<Made>> {
        let tx = writing(&mut conn)?;
        // Once more, now that nobody else can write: another set-up may have come first.
        if !needs_set_up(&tx, is_password_set)? {
            return Ok(None);
        }
        let known = tx
            .query_row("SELECT id FROM users WHERE email = ?1", [&email], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?;
        let mut ended = 0;
        if let Some(id) = known {
            tx.execute(
                "UPDATE users SET name = COALESCE(NULLIF(name, ''), ?1), role = 'admin', isActive = 1, passwordHash = ?2, salt = ?3, \
                 resetToken = NULL, resetTokenExpires = NULL, lastLogin = ?4, updatedAt = ?4 WHERE id = ?5",
                params![name, hash, salt, now, id],
            )?;
            // Theirs were an ordinary account's sign-ins, not an admin's.
            ended = end_sign_ins(&tx, ctx, id, "first set-up")?;
        } else {
            tx.execute(
                "INSERT INTO users (email, name, role, isActive, preferences, passwordHash, salt, lastLogin, createdAt, updatedAt) \
                 VALUES (?1, ?2, 'admin', 1, ?3, ?4, ?5, ?6, ?6, ?6)",
                params![email, name, PREFERENCES, hash, salt, now],
            )?;
        }
        mark_set_up(&tx, &now)?;
        let user = account_by_email(&tx, &email)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        // The admin email also gets the approval mails: kept unless one is set.
        let is_setting_saved = config.admin_email.is_empty();
        if is_setting_saved {
            tx.execute(
                "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:adminEmail', ?1, ?2, ?2) \
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
                params![object(&[("v", Some(email.as_str().into()))]), now],
            )?;
        }
        let refresh = issue_refresh_token(&tx, ctx, user.id, client_type)?;
        tx.commit()?;
        crate::log(
            serde_json::json!({ "event": "first_admin_made", "userId": user.id, "ip": ctx.ip }),
        );
        log_ended(user.id, ended, "first set-up");
        Ok(Some(Made {
            outcome: reply(
                StatusCode::OK,
                signed_in(ctx, &user, refresh, known.is_some()),
            ),
            letters: Vec::new(),
            is_setting_saved,
            changed: Some(user.id),
            streams_end: known.map_or_else(Vec::new, |id| viewer_labels(id, Some(&email))),
        }))
    };
    Some(match run() {
        Ok(made) => made.unwrap_or_else(over),
        Err(e) => failed(e),
    })
}

/// `text.slice(0, most)`, which counts UTF-16 units; half a character at the end is left out.
fn first_units(text: &str, most: usize) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= most
        })
        .collect()
}

/// The admin password alone: a day's token that is an admin's and no account's.
fn admin(db: &Mutex<Connection>, ctx: &Context, config: &Config, body: &Value) -> Outcome {
    let Some(expected) = &config.admin_password else {
        return reply(
            StatusCode::SERVICE_UNAVAILABLE,
            error("Server misconfiguration: ADMIN_PASSWORD not set"),
        );
    };
    let given = body.get("password").and_then(Value::as_str);
    if !given.is_some_and(|given| secure_compare(given, expected)) {
        return Outcome {
            event: Some(("login_failed", Some("admin password".into()), None)),
            ..reply(StatusCode::UNAUTHORIZED, error("Invalid password"))
        };
    }
    // There is an admin now, with or without an account.
    if let Err(e) = mark_set_up(&lock(db), &sequelize_date(ctx.now_ms)) {
        return broken("admin", &e.to_string());
    }
    let token = ctx.secret.sign(
        &[("role", "admin".into())],
        ADMIN_TOKEN_S,
        ctx.now_ms / 1000,
    );
    reply(
        StatusCode::OK,
        object(&[
            ("success", Some(true.into())),
            ("token", Some(token.into())),
        ]),
    )
}

#[cfg(test)]
#[path = "accounts_write_tests.rs"]
mod tests;
