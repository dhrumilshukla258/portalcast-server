//! Sign-in routes answered here: POST /api/auth/refresh and /api/auth/logout, as
//! src/routes/account/auth.ts and services/RefreshTokens.ts do them
//! (rust/tests/cases/auth-refresh.json is recorded from them).
//!
//! Refresh tokens are recorded by SHA-256 in `refresh_tokens`. A refresh accepts a token only
//! if its record exists and is not revoked, then rotates it: the old record is revoked, a new
//! token in the same family keeps the same final expiry. A revoked token presented again
//! revokes its whole family (stolen), except the one just rotated: its answer got lost, or a second
//! tab asked at the same moment. A successor is signed from the token before it (`successor`), so such a repeat gets
//! the very same one again and stores nothing: within 30 s of the rotation, and later as long as the successor's
//! access token (`rt` names it) was never accepted (route_gate.rs `note_use`). A successor that is not there was made
//! by an older version, at random: then a repeat counts for 30 s and at most 3 times. A rotation also ends the
//! family's other live tokens of 30 s and older (`superseded`); one presented again is a reuse too. Tokens from before
//! records existed (no `jti`) are
//! accepted until they expire and get a family on first use. Sign-out revokes the family.
//!
//! POST /api/auth/login (rust/tests/cases/auth-login.json): the admin password (ADMIN_PASSWORD)
//! for an admin email, or for any email while none is configured (a fresh install), makes or
//! restores that admin account; otherwise the account's own password. Each sign-in is a new
//! refresh token family (30 days, 180 for TVs).
//!
//! Anything these do not handle exactly as Node does (a user id that is not a whole number, a
//! token whose expiry is not a whole number, a password that is not text) is left to Node (`None`).

use crate::accounts_write::{Made, log_ended, start_over};
use crate::api::{error, object};
use crate::route_gate::{ACCESS_S, ended_second, is_over, js_truthy};
use crate::secret::Secret;
use crate::time::{parse_sequelize_date, sequelize_date};
use hyper::StatusCode;
pub use portalcast_net::outcome::{Event, Outcome, public_origin, random_uuid, reply, truthy};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// What the request needs from the server around it.
pub struct Context<'a> {
    pub secret: &'a Secret,
    pub now_ms: u64,
    /// The client's address, as clientIp() gives it.
    pub ip: &'a str,
}

pub(crate) fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A user column as Sequelize hands it to JSON (a SQLite value).
fn json_of(v: rusqlite::types::Value) -> Value {
    use rusqlite::types::Value as V;
    match v {
        V::Null => Value::Null,
        V::Integer(n) => n.into(),
        V::Real(f) => serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number),
        V::Text(s) => s.into(),
        V::Blob(b) => String::from_utf8_lossy(&b).into_owned().into(),
    }
}

const REPEAT_MS: u64 = 30_000;
const MAX_REPEATS: i64 = 3;

/// Either way: a request that began first may come second.
fn is_just_now(revoked: &str, now_ms: u64) -> bool {
    parse_sequelize_date(revoked).is_some_and(|at| at.abs_diff(now_ms) < REPEAT_MS)
}

/// This rotated token, whose successor an older version made, may be answered once more (services/RefreshTokens.ts
/// mayRepeat).
fn may_repeat(
    conn: &Connection,
    hash: &str,
    family: &str,
    revoked: &str,
    now_ms: u64,
) -> rusqlite::Result<bool> {
    if !is_just_now(revoked, now_ms) {
        return Ok(false);
    }
    let (rotated_since, alive, made_since): (i64, i64, i64) = conn.query_row(
        "SELECT COUNT(CASE WHEN revokedReason = 'rotated' AND revokedAt >= ?3 THEN 1 END), \
                COUNT(CASE WHEN revokedAt IS NULL THEN 1 END), \
                COUNT(CASE WHEN createdAt >= ?3 THEN 1 END) \
         FROM refresh_tokens WHERE family = ?1 AND tokenHash != ?2",
        params![family, hash, revoked],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    // The rotation made one, each repeat one more.
    Ok(rotated_since == 0 && alive > 0 && made_since <= MAX_REPEATS)
}

/// The refresh token that follows the one with this hash (services/RefreshTokens.ts successorOf): the same fields and
/// the same end, so both programs always make the same one.
fn successor(
    secret: &Secret,
    hash: &str,
    user_id: &Value,
    client_type: Option<&str>,
    family: &str,
    expires_s: u64,
) -> String {
    let mut fields = vec![
        ("userId", user_id.clone()),
        ("type", Value::from("refresh")),
    ];
    if let Some(client_type) = client_type {
        fields.push(("clientType", client_type.into()));
    }
    fields.push(("jti", secret.successor_jti(hash).into()));
    fields.push(("fam", family.into()));
    secret.sign(&fields, expires_s, 0)
}

/// POST /api/auth/refresh with this JSON body.
pub fn refresh(conn: &mut Connection, ctx: &Context, body: &Value) -> Option<Outcome> {
    let token = body.get("refreshToken").unwrap_or(&Value::Null);
    if !truthy(token) {
        return Some(reply(
            StatusCode::BAD_REQUEST,
            error("Missing refresh token"),
        ));
    }
    let failed = |reason: &'static str, user_id: Option<i64>| Outcome {
        status: StatusCode::UNAUTHORIZED,
        json: error("Invalid or expired refresh token"),
        event: Some((
            if reason == "reuse" {
                "refresh_reuse"
            } else {
                "refresh_invalid"
            },
            Some(reason.into()),
            user_id,
        )),
    };
    let now_s = ctx.now_ms / 1000;
    // verifyJWT: a token that is not a string fails like a bad one.
    let Some(token) = token.as_str() else {
        return Some(failed("invalid", None));
    };
    let Some(decoded) = ctx.secret.verify(token, now_s) else {
        return Some(failed("invalid", None));
    };
    let user_value = decoded.get("userId").cloned().unwrap_or(Value::Null);
    if decoded.get("type").and_then(Value::as_str) != Some("refresh") || !user_value.is_number() {
        return Some(failed("invalid", None));
    }
    let user_id = user_value.as_i64().filter(|_| !user_value.is_f64())?;
    let client_type = decoded
        .get("clientType")
        .and_then(Value::as_str)
        .map(String::from);
    let expires_ms = match decoded.get("exp") {
        None | Some(Value::Null) => 0,
        Some(exp) => exp.as_u64()?.checked_mul(1000)?,
    };
    if expires_ms <= ctx.now_ms {
        return Some(failed("expired", Some(user_id)));
    }
    // Same final expiry as the sign-in it belongs to (no sliding renewal).
    let next_of = |hash: &str, family: &str| {
        let client_type = client_type.as_deref();
        let expires_s = expires_ms / 1000;
        successor(
            ctx.secret,
            hash,
            &user_value,
            client_type,
            family,
            expires_s,
        )
    };
    let now = sequelize_date(ctx.now_ms);
    let run = |conn: &mut Connection| -> rusqlite::Result<Outcome> {
        // Writes from the start: two requests with one token come one after the other.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let hash = token_hash(token);
        let mut made = now.clone();
        let mut event: Option<Event> = None;
        let mut is_stored = false;
        // Of a repeat's successor that is stored now: it counts for those 30 s, not for as long as it is unused.
        let mut used: Option<&str> = None;
        let row: Option<(String, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT family, revokedAt, revokedReason FROM refresh_tokens WHERE tokenHash = ?1",
                [&hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let family = match row {
            Some((family, Some(revoked), reason)) => {
                let next = token_hash(&next_of(&hash, &family));
                // Whether it is alive, whether its access token was used, and who got it.
                let next: Option<(bool, bool, Option<String>)> = tx
                    .query_row(
                        "SELECT revokedAt IS NULL, lastUsedAt IS NOT NULL, ip FROM refresh_tokens WHERE tokenHash = ?1",
                        [&next],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let is_repeat = reason.as_deref() == Some("rotated")
                    && match &next {
                        Some((is_alive, is_used, _)) => {
                            *is_alive && (!is_used || is_just_now(&revoked, ctx.now_ms))
                        }
                        None => may_repeat(&tx, &hash, &family, &revoked, ctx.now_ms)?,
                    };
                if !is_repeat {
                    // A token already rotated away or revoked, presented again: the family is compromised.
                    tx.execute(
                        "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = 'reuse detected', updatedAt = ?1 WHERE family = ?2 AND revokedAt IS NULL",
                        params![now, family],
                    )?;
                    tx.commit()?;
                    let reuse = matches!(
                        reason.as_deref(),
                        Some("reuse detected" | "rotated" | "superseded")
                    );
                    return Ok(failed(
                        if reuse { "reuse" } else { "revoked" },
                        Some(user_id),
                    ));
                }
                is_stored = next.is_some();
                used = Some(&now);
                let first = match next {
                    Some((.., ip)) => ip,
                    None => tx.query_row(
                        "SELECT ip FROM refresh_tokens WHERE family = ?1 AND tokenHash != ?2 ORDER BY rowid DESC LIMIT 1",
                        [&family, &hash],
                        |r| r.get(0),
                    )?,
                };
                let first = first.unwrap_or_else(|| "an unknown address".into());
                let detail = format!("first answered to {first}");
                event = Some(("refresh_repeated", Some(detail), Some(user_id)));
                // Never before the rotation: may_repeat counts from there.
                made = made.max(revoked);
                family
            }
            Some((family, None, _)) => {
                tx.execute(
                    "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = 'rotated', lastUsedAt = ?1, updatedAt = ?1 WHERE tokenHash = ?2",
                    params![now, hash],
                )?;
                // Younger ones stay: another tab may just have got one from an older version.
                tx.execute(
                    "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = 'superseded', updatedAt = ?1 WHERE family = ?2 AND revokedAt IS NULL AND createdAt <= ?3",
                    params![now, family, sequelize_date(ctx.now_ms.saturating_sub(REPEAT_MS))],
                )?;
                family
            }
            None if decoded.get("jti").is_none_or(|j| !truthy(j)) => {
                // No row to revoke: it ended with the sign-ins it was one of (accessToken.ts isMadeBefore).
                let ttl_s = refresh_ttl_s(client_type.as_deref());
                let made_s = (expires_ms / 1000).saturating_sub(ttl_s);
                let ended_s = sign_ins_ended(&tx, user_id)?.flatten();
                if ended_s.is_some_and(|ended| made_s <= ended) {
                    return Ok(failed("revoked", Some(user_id)));
                }
                // From before tokens were recorded: accepted until it expires, given a family now.
                let family = random_uuid();
                tx.execute(
                    "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, revokedAt, revokedReason, lastUsedAt, ip, createdAt, updatedAt) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'rotated', ?6, ?7, ?6, ?6)",
                    params![hash, user_id, family, client_type, sequelize_date(expires_ms), now, ctx.ip],
                )?;
                family
            }
            // Signed by this server but unknown: the database was reset, or it was purged.
            None => return Ok(failed("invalid", Some(user_id))),
        };
        let next = next_of(&hash, &family);
        let next_hash = token_hash(&next);
        if !is_stored {
            tx.execute(
                "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, ip, createdAt, updatedAt, lastUsedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
                params![next_hash, user_id, family, client_type, sequelize_date(expires_ms), ctx.ip, made, used],
            )?;
        }
        let ended_s = sign_ins_ended(&tx, user_id)?.flatten();
        let user: Option<(
            rusqlite::types::Value,
            rusqlite::types::Value,
            rusqlite::types::Value,
            rusqlite::types::Value,
        )> = tx
            .query_row(
                "SELECT id, email, role, isActive FROM users WHERE id = ?1",
                [user_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((id, email, role, active)) = user.filter(|u| js_truthy(&u.3)) else {
            let n = tx.execute(
                "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = 'account disabled', updatedAt = ?1 WHERE userId = ?2 AND revokedAt IS NULL",
                params![now, user_id],
            )?;
            tx.commit()?;
            if n > 0 {
                crate::log(
                    serde_json::json!({ "event": "sessions_revoked", "userId": user_id, "count": n, "reason": "account disabled" }),
                );
            }
            return Ok(Outcome {
                event,
                ..reply(
                    StatusCode::UNAUTHORIZED,
                    error("User is disabled or does not exist"),
                )
            });
        };
        let _ = active;
        tx.commit()?;
        let access = ctx.secret.sign(
            &[
                ("userId", json_of(id)),
                ("email", json_of(email)),
                ("role", json_of(role)),
                ("rt", next_hash.into()),
            ],
            ACCESS_S,
            made_at(ctx, ended_s),
        );
        Ok(Outcome {
            event,
            ..reply(
                StatusCode::OK,
                object(&[
                    ("accessToken", Some(access.into())),
                    ("refreshToken", Some(next.into())),
                ]),
            )
        })
    };
    Some(run(conn).unwrap_or_else(|e| {
        crate::log(serde_json::json!({ "event": "refresh_failed", "error": e.to_string() }));
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            error("Internal Server Error"),
        )
    }))
}

/// The sign-in settings, read for each request (Admin › Settings, the environment).
pub struct LoginConfig {
    pub admin_email: String,
    pub admin_emails: Vec<String>,
    /// ADMIN_PASSWORD; None when unset or empty.
    pub admin_password: Option<String>,
    /// The Google client id ID tokens must be for (empty: Google sign-in is off).
    pub google_client_id: String,
}

impl LoginConfig {
    pub fn from(settings: &crate::settings::Settings) -> Self {
        LoginConfig {
            admin_email: settings.text("adminEmail").to_string(),
            admin_emails: settings.list("adminEmails").to_vec(),
            admin_password: std::env::var("ADMIN_PASSWORD")
                .ok()
                .filter(|p| !p.is_empty()),
            google_client_id: settings.text("googleClientId").to_string(),
        }
    }
}

/// When a live account's sign-ins were ended, if they were. None: no such account, or it is switched off.
fn sign_ins_ended(conn: &Connection, user_id: i64) -> rusqlite::Result<Option<Option<u64>>> {
    let row = conn
        .query_row(
            "SELECT isActive, signInsEndedAt FROM users WHERE id = ?1",
            [user_id],
            |r| Ok((js_truthy(&r.get(0)?), ended_second(&r.get(1)?))),
        )
        .optional()?;
    Ok(row
        .filter(|(is_active, _)| *is_active)
        .map(|(_, ended)| ended))
}

const TV_TTL_S: u64 = 6 * 30 * 24 * 3600;
const WEB_TTL_S: u64 = 30 * 24 * 3600;

/// RefreshTokens.ts refreshTtlFor.
fn refresh_ttl_s(client_type: Option<&str>) -> u64 {
    match client_type {
        Some("tv") => TV_TTL_S,
        _ => WEB_TTL_S,
    }
}

/// RefreshTokens.ts issueRefreshToken: a new session family. Returns the token.
pub fn issue_refresh_token(
    conn: &Connection,
    ctx: &Context,
    user_id: i64,
    client_type: &str,
) -> rusqlite::Result<String> {
    let ttl = refresh_ttl_s(Some(client_type));
    let family = random_uuid();
    let token = ctx.secret.sign(
        &[
            ("userId", user_id.into()),
            ("type", "refresh".into()),
            ("clientType", client_type.into()),
            ("jti", random_uuid().into()),
            ("fam", family.as_str().into()),
        ],
        ttl,
        ctx.now_ms / 1000,
    );
    let now = sequelize_date(ctx.now_ms);
    conn.execute(
        "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, ip, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![token_hash(&token), user_id, family, client_type, sequelize_date(ctx.now_ms + ttl * 1000), ctx.ip, now],
    )?;
    Ok(token)
}

/// JavaScript's toLowerCase().trim(): how both programs store and compare an address, in any letters.
pub(crate) fn normalized_email(raw: &str) -> String {
    crate::settings::js_trim(&raw.to_lowercase()).to_string()
}

/// A user as the sign-in reads it.
pub(crate) struct Account {
    pub(crate) id: i64,
    email: rusqlite::types::Value,
    name: rusqlite::types::Value,
    role: rusqlite::types::Value,
    active: bool,
    password_hash: Option<String>,
    salt: Option<String>,
    avatar_url: rusqlite::types::Value,
    ended_s: Option<u64>,
}

pub(crate) fn account_by_email(
    conn: &Connection,
    email: &str,
) -> rusqlite::Result<Option<Account>> {
    account_where(conn, "email", &email)
}

fn account_where(
    conn: &Connection,
    column: &str,
    value: &dyn rusqlite::ToSql,
) -> rusqlite::Result<Option<Account>> {
    conn.query_row(
        &format!("SELECT id, email, name, role, isActive, passwordHash, salt, avatarUrl, signInsEndedAt FROM users WHERE {column} = ?1"),
        [value],
        |r| {
            Ok(Account {
                id: r.get(0)?,
                email: r.get(1)?,
                name: r.get(2)?,
                role: r.get(3)?,
                active: js_truthy(&r.get(4)?),
                password_hash: r.get::<_, Option<String>>(5)?.filter(|s| !s.is_empty()),
                salt: r.get::<_, Option<String>>(6)?.filter(|s| !s.is_empty()),
                avatar_url: r.get(7)?,
                ended_s: ended_second(&r.get(8)?),
            })
        },
    )
    .optional()
}

/// The second an access token made now counts from (accessToken.ts): never one in which the account's
/// sign-ins were ended, whose tokens are refused.
pub fn made_at(ctx: &Context, ended_s: Option<u64>) -> u64 {
    let now_s = ctx.now_ms / 1000;
    ended_s.map_or(now_s, |ended| now_s.max(ended + 1))
}

/// The signed-in answer: tokens and the user (avatarUrl left out for an account made just now,
/// as Sequelize's new instance has none).
pub(crate) fn signed_in(
    ctx: &Context,
    user: &Account,
    refresh: String,
    with_avatar: bool,
) -> String {
    let role = json_of(user.role.clone());
    let access = ctx.secret.sign(
        &[
            ("userId", user.id.into()),
            ("email", json_of(user.email.clone())),
            ("role", role.clone()),
        ],
        ACCESS_S,
        made_at(ctx, user.ended_s),
    );
    let user_json = object(&[
        ("id", Some(user.id.into())),
        ("email", Some(json_of(user.email.clone()))),
        ("name", Some(json_of(user.name.clone()))),
        ("role", Some(role)),
        (
            "avatarUrl",
            with_avatar.then(|| json_of(user.avatar_url.clone())),
        ),
    ]);
    let tokens = object(&[
        ("accessToken", Some(access.into())),
        ("refreshToken", Some(refresh.into())),
    ]);
    // The user object is already JSON text: put it in as written.
    format!("{},\"user\":{user_json}}}", &tokens[..tokens.len() - 1])
}

/// The same words in src/routes/account/auth.ts.
const DISABLED: &str = "Your account is disabled. Please contact the administrator.";

/// Why the sign-ins of an account that was switched off end when its admin signs in (`start_over`).
const ADMIN_SIGN_IN: &str = "admin sign-in";

/// Whether this body of a sign-in holds an admin's email (any, while none is configured) and the admin
/// password: such a sign-in hashes nothing.
pub fn is_admin_sign_in(config: &LoginConfig, body: &Value) -> bool {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let (Some(email), Some(password)) = (text("email").map(normalized_email), text("password"))
    else {
        return false;
    };
    let admin_email = crate::settings::js_trim(&config.admin_email).to_lowercase();
    let is_in_list = config
        .admin_emails
        .iter()
        .any(|e| e.to_lowercase() == email);
    let no_admin_email = admin_email.is_empty() && config.admin_emails.is_empty();
    let admin_password = config.admin_password.as_deref();
    (email == admin_email || is_in_list || no_admin_email)
        && admin_password.is_some_and(|admin| crate::password::secure_compare(password, admin))
}

/// POST /api/auth/login with this JSON body. The database lock is held only around reads and
/// writes, not while a password is checked (PBKDF2, a fifth of a second).
pub fn login(
    db: &std::sync::Mutex<Connection>,
    ctx: &Context,
    config: &LoginConfig,
    body: &Value,
) -> Option<Made> {
    let lock = || db.lock().unwrap_or_else(|e| e.into_inner());
    let email = body.get("email").unwrap_or(&Value::Null);
    let password = body.get("password").unwrap_or(&Value::Null);
    if !truthy(email) || !truthy(password) {
        let missing = error("Missing email or password");
        return Some(reply(StatusCode::BAD_REQUEST, missing).into());
    }
    let email = normalized_email(email.as_str()?);
    let password = password.as_str()?;
    let client_type = match body.get("clientType") {
        Some(v) if truthy(v) => v.as_str()?.to_string(),
        _ => "web".to_string(),
    };
    let failed = |e: rusqlite::Error| {
        crate::log(
            serde_json::json!({ "event": "login_failed_internally", "error": e.to_string() }),
        );
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            error("Internal Server Error"),
        )
    };
    let now = sequelize_date(ctx.now_ms);

    if is_admin_sign_in(config, body) {
        let mut conn = lock();
        let mut run = || -> rusqlite::Result<(String, Option<i64>)> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut changed = None;
            let mut ended = 0;
            let (user, created) = match account_by_email(&tx, &email)? {
                None => {
                    tx.execute(
                        "INSERT INTO users (email, name, role, isActive, preferences, createdAt, updatedAt) VALUES (?1, 'Administrator', 'admin', 1, ?2, ?3, ?3)",
                        params![email, r#"{"preferredContentType":"movie","favorites":[],"recentChannels":[]}"#, now],
                    )?;
                    (
                        account_by_email(&tx, &email)?
                            .ok_or(rusqlite::Error::QueryReturnedNoRows)?,
                        true,
                    )
                }
                Some(mut user) => {
                    if json_of(user.role.clone()) != "admin" || !user.active {
                        tx.execute("UPDATE users SET role = 'admin', isActive = 1, updatedAt = ?1 WHERE id = ?2", params![now, user.id])?;
                        changed = Some(user.id);
                        if !user.active {
                            ended = start_over(&tx, ctx, user.id, ADMIN_SIGN_IN)?;
                        }
                        user = account_by_email(&tx, &email)?
                            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
                    }
                    (user, false)
                }
            };
            tx.execute(
                "UPDATE users SET lastLogin = ?1, updatedAt = ?1 WHERE id = ?2",
                params![now, user.id],
            )?;
            crate::sign_in_page::mark_set_up(&tx, &now)?;
            let refresh = issue_refresh_token(&tx, ctx, user.id, &client_type)?;
            tx.commit()?;
            log_ended(user.id, ended, ADMIN_SIGN_IN);
            Ok((signed_in(ctx, &user, refresh, !created), changed))
        };
        return Some(match run() {
            Ok((json, changed)) => Made {
                changed,
                ..Made::from(reply(StatusCode::OK, json))
            },
            Err(e) => failed(e).into(),
        });
    }

    let user = match account_by_email(&lock(), &email) {
        Ok(user) => user,
        Err(e) => return Some(failed(e).into()),
    };
    // The password first, and as much work whatever is stored: until it is right, the answer and its time
    // say nothing about the account.
    let stored = user
        .as_ref()
        .and_then(|user| Some((user.password_hash.as_deref()?, user.salt.as_deref()?)));
    let is_right = crate::password::verify_evenly(password, stored)?;
    let refused = |detail: String, user: Option<i64>| Outcome {
        status: StatusCode::UNAUTHORIZED,
        json: error("Invalid email or password"),
        event: Some(("login_failed", Some(detail), user)),
    };
    let Some(user) = user else {
        let detail: String = format!("unknown account {email}")
            .chars()
            .take("unknown account ".len() + 80)
            .collect();
        return Some(refused(detail, None).into());
    };
    if !is_right {
        let detail = if user.password_hash.is_some() && user.salt.is_some() {
            "wrong password"
        } else {
            "no password set"
        };
        return Some(refused(detail.into(), Some(user.id)).into());
    }
    if !user.active {
        let disabled = Outcome {
            status: StatusCode::FORBIDDEN,
            json: error(DISABLED),
            event: Some(("login_disabled", None, Some(user.id))),
        };
        return Some(disabled.into());
    }
    let mut conn = lock();
    let mut run = || -> rusqlite::Result<Option<String>> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Only while that password still is the account's and it is on: both may have changed meanwhile.
        let changed = tx.execute(
            "UPDATE users SET lastLogin = ?1, updatedAt = ?1 WHERE id = ?2 AND passwordHash = ?3 AND isActive",
            params![now, user.id, user.password_hash],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let refresh = issue_refresh_token(&tx, ctx, user.id, &client_type)?;
        tx.commit()?;
        Ok(Some(signed_in(ctx, &user, refresh, true)))
    };
    let outcome = match run() {
        Ok(Some(json)) => reply(StatusCode::OK, json),
        Ok(None) => refused("wrong password".into(), Some(user.id)),
        Err(e) => failed(e),
    };
    Some(outcome.into())
}

/// An address that Google has not confirmed (src/routes/account/auth.ts has the same words).
pub(crate) const UNCONFIRMED_EMAIL: &str = "Google has not confirmed this account's email address yet. Confirm it with Google, then sign in again.";

/// POST /api/auth/google with this JSON body; `verify` judges the ID token (google.rs). An
/// admin email makes or promotes its admin account, but an admin who was switched off stays off; anyone else needs an
/// approved account. A first sign-in by anyone else is left to Node: it asks the admin by email.
pub fn google(
    db: &std::sync::Mutex<Connection>,
    ctx: &Context,
    config: &LoginConfig,
    body: &Value,
    verify: &dyn Fn(&str) -> crate::google::Verdict,
) -> Option<Made> {
    use crate::google::Verdict;
    let id_token = body.get("idToken").unwrap_or(&Value::Null);
    if !truthy(id_token) {
        return Some(reply(StatusCode::BAD_REQUEST, error("Missing ID Token")).into());
    }
    let id_token = id_token.as_str()?;
    let client_type = match body.get("clientType") {
        Some(v) if truthy(v) => v.as_str()?.to_string(),
        _ => "web".to_string(),
    };
    let claims = match verify(id_token) {
        Verdict::Valid(claims) => claims,
        Verdict::Unsure => return None,
        Verdict::Invalid => {
            let invalid = Outcome {
                status: StatusCode::UNAUTHORIZED,
                json: error("Invalid Google ID Token"),
                event: Some(("google_token_invalid", None, None)),
            };
            return Some(invalid.into());
        }
    };
    let unreadable = || -> Option<Made> {
        let message = error("Failed to parse Google user payload");
        Some(reply(StatusCode::BAD_REQUEST, message).into())
    };
    let raw_email = claims.get("email").unwrap_or(&Value::Null);
    if !truthy(raw_email) {
        return unreadable();
    }
    // The address says whose account it is: only one that Google has confirmed counts.
    if claims.get("email_verified") != Some(&Value::Bool(true)) {
        return Some(reply(StatusCode::FORBIDDEN, error(UNCONFIRMED_EMAIL)).into());
    }
    let raw_email = raw_email.as_str()?;
    let email = raw_email.to_lowercase();
    // Not as Node: a letter that only becomes a plain one here (the Kelvin sign, a "k") is another address, and
    // must not open the account of the plain one.
    if email.is_ascii() && !raw_email.is_ascii() {
        return unreadable();
    }
    // A claim's text when it is truthy text; None (left to Node) when truthy but not text.
    let text_or = |key: &str| -> Option<Option<String>> {
        match claims.get(key) {
            Some(v) if truthy(v) => v.as_str().map(|s| Some(s.to_string())),
            _ => Some(None),
        }
    };
    let name =
        text_or("name")?.unwrap_or_else(|| raw_email.split('@').next().unwrap_or("").to_string());
    let avatar = text_or("picture")?;
    let admin_emails: Vec<String> = config
        .admin_emails
        .iter()
        .map(|e| e.to_lowercase())
        .collect();
    let is_admin = email == config.admin_email.to_lowercase() || admin_emails.contains(&email);

    let mut conn = db.lock().unwrap_or_else(|e| e.into_inner());
    // Nobody switches the account off between here and the session.
    let conn = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .ok()?;
    let now = sequelize_date(ctx.now_ms);
    let found = account_by_email(&conn, &email).ok()?;
    let mut ended = 0;
    let mut user = match (found, is_admin) {
        (None, false) => return None,
        (Some(user), false) if !user.active => {
            let message = error("Access Denied. Your account is pending administrator approval.");
            return Some(reply(StatusCode::FORBIDDEN, message).into());
        }
        // Another admin did that; ADMIN_PASSWORD is the way back.
        (Some(user), true) if !user.active && json_of(user.role.clone()) == "admin" => {
            return Some(reply(StatusCode::FORBIDDEN, error(DISABLED)).into());
        }
        (Some(user), true) if !user.active => {
            ended = start_over(&conn, ctx, user.id, ADMIN_SIGN_IN).ok()?;
            conn.execute("UPDATE users SET isActive = 1 WHERE id = ?1", [user.id])
                .ok()?;
            account_by_email(&conn, &email).ok()??
        }
        (Some(user), _) => user,
        (None, true) => {
            conn.execute(
                "INSERT INTO users (email, name, role, isActive, avatarUrl, preferences, createdAt, updatedAt) VALUES (?1, ?2, 'admin', 1, ?3, ?4, ?5, ?5)",
                params![email, name, avatar, r#"{"preferredContentType":"movie","favorites":[],"recentChannels":[]}"#, now],
            )
            .ok()?;
            account_by_email(&conn, &email).ok()??
        }
    };
    let changed = (is_admin && json_of(user.role.clone()) != "admin").then_some(user.id);
    if is_admin {
        user.role = rusqlite::types::Value::Text("admin".into());
    }
    if let Some(avatar) = avatar {
        user.avatar_url = rusqlite::types::Value::Text(avatar);
    }
    // Node saves the role and picture, then the sign-in time: the row ends the same.
    let run = || -> rusqlite::Result<String> {
        conn.execute(
            "UPDATE users SET role = ?1, avatarUrl = ?2, lastLogin = ?3, updatedAt = ?3 WHERE id = ?4",
            params![user.role, user.avatar_url, now, user.id],
        )?;
        let refresh = issue_refresh_token(&conn, ctx, user.id, &client_type)?;
        Ok(signed_in(ctx, &user, refresh, true))
    };
    let made = run().and_then(|json| conn.commit().map(|()| json));
    Some(match made {
        Ok(json) => {
            log_ended(user.id, ended, ADMIN_SIGN_IN);
            Made {
                changed,
                ..Made::from(reply(StatusCode::OK, json))
            }
        }
        Err(e) => {
            crate::log(
                serde_json::json!({ "event": "google_sign_in_failed_internally", "error": e.to_string() }),
            );
            let message = error("Internal Server Error");
            reply(StatusCode::INTERNAL_SERVER_ERROR, message).into()
        }
    })
}

/// Settings › Jellyfin, as the sign-in reads them.
pub struct JellyfinConfig {
    /// "Sign in with Jellyfin" is on and Jellyfin is set up: the server's address.
    pub base: Option<String>,
    /// New Jellyfin sign-ins may come in at once ("allow"), else they wait for an admin.
    pub allow_new: bool,
    /// Jellyfin administrators are admins here.
    pub admins: bool,
}

impl JellyfinConfig {
    pub fn from(settings: &crate::settings::Settings) -> Self {
        let base = crate::jellyfin::base_url(
            settings.text("jellyfinUrl"),
            settings.text("jellyfinApiKey"),
        );
        JellyfinConfig {
            base: base.filter(|_| settings.flag("jellyfinSignIn")),
            allow_new: settings.text("jellyfinNewUsers") == "allow",
            admins: settings.flag("jellyfinAdmins"),
        }
    }
}

/// A Jellyfin sign-in to ask Jellyfin about.
pub struct JellyfinStart {
    pub base: String,
    pub username: String,
    pub password: String,
    pub client_type: &'static str,
}

/// `String(value ?? "").slice(0, n)` for text (or nothing); None for other values, or text
/// whose cut would fall inside a character JavaScript counts as two (left to Node).
fn js_text_prefix(value: Option<&Value>, n: usize, trim: bool) -> Option<String> {
    let text = match value {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return None,
    };
    let text = if trim {
        crate::settings::js_trim(text)
    } else {
        text
    };
    if text.encode_utf16().count() <= n {
        Some(text.to_string())
    } else if text.is_ascii() {
        Some(text[..n].to_string())
    } else {
        None
    }
}

/// POST /api/auth/jellyfin, before Jellyfin is asked: Err(answer) when it ends here (off, no
/// username); None to leave it to Node.
pub fn jellyfin_start(
    config: &JellyfinConfig,
    body: &Value,
) -> Option<Result<JellyfinStart, Outcome>> {
    let Some(base) = &config.base else {
        return Some(Err(reply(
            StatusCode::NOT_FOUND,
            error("Signing in with Jellyfin is not turned on"),
        )));
    };
    let username = js_text_prefix(body.get("username"), 128, true)?;
    let password = js_text_prefix(body.get("password"), 512, false)?;
    let client_type = if body.get("clientType").and_then(Value::as_str) == Some("tv") {
        "tv"
    } else {
        "web"
    };
    if username.is_empty() {
        return Some(Err(reply(
            StatusCode::BAD_REQUEST,
            error("Enter your Jellyfin username"),
        )));
    }
    Some(Ok(JellyfinStart {
        base: base.clone(),
        username,
        password,
        client_type,
    }))
}

/// POST /api/auth/jellyfin once Jellyfin has answered. A new account that must wait for an
/// admin is left to Node (None), which creates it and emails the admin.
pub fn jellyfin_finish(
    db: &std::sync::Mutex<Connection>,
    ctx: &Context,
    config: &JellyfinConfig,
    start: &JellyfinStart,
    answer: Result<Option<crate::jellyfin::SignIn>, String>,
) -> Option<Outcome> {
    let jf = match answer {
        Err(problem) => {
            crate::log(
                serde_json::json!({ "event": "jellyfin_sign_in_unreachable", "error": problem }),
            );
            return Some(reply(
                StatusCode::BAD_GATEWAY,
                error("Jellyfin is not reachable right now"),
            ));
        }
        Ok(None) => {
            let shown: String = start.username.chars().take(80).collect();
            return Some(Outcome {
                status: StatusCode::UNAUTHORIZED,
                json: error("Wrong Jellyfin username or password"),
                event: Some(("login_failed", Some(format!("jellyfin {shown}")), None)),
            });
        }
        Ok(Some(jf)) => jf,
    };
    let make_admin = jf.is_admin && config.admins;
    let token_enc = crate::crypto::encrypt(&ctx.secret.encryption_key(), &jf.token);
    let mut conn = db.lock().unwrap_or_else(|e| e.into_inner());
    // Nobody switches the account off between here and the session.
    let conn = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .ok()?;
    let now = sequelize_date(ctx.now_ms);
    let found = account_where(&conn, "jellyfinUserId", &jf.user_id).ok()?;
    let run = || -> rusqlite::Result<Option<Outcome>> {
        let (user, created) = match found {
            None => {
                if !(config.allow_new || make_admin) {
                    return Ok(None);
                }
                let email = format!("{}@jellyfin.invalid", jf.user_id);
                conn.execute(
                    "INSERT INTO users (email, name, role, isActive, jellyfinUserId, jellyfinTokenEnc, preferences, lastLogin, createdAt, updatedAt) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?7, ?7)",
                    params![email, jf.name, if make_admin { "admin" } else { "user" }, jf.user_id, token_enc, r#"{"preferredContentType":"movie","favorites":[],"recentChannels":[]}"#, now],
                )?;
                (
                    account_by_email(&conn, &email)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?,
                    true,
                )
            }
            Some(user) if !user.active => {
                return Ok(Some(Outcome {
                    status: StatusCode::FORBIDDEN,
                    json: error("Your account is waiting for an administrator or is turned off."),
                    event: Some(("login_disabled", None, Some(user.id))),
                }));
            }
            Some(mut user) => {
                user.name = rusqlite::types::Value::Text(jf.name.clone());
                if make_admin {
                    user.role = rusqlite::types::Value::Text("admin".into());
                }
                conn.execute(
                    "UPDATE users SET jellyfinTokenEnc = ?1, name = ?2, role = ?3, lastLogin = ?4, updatedAt = ?4 WHERE id = ?5",
                    params![token_enc, user.name, user.role, now, user.id],
                )?;
                (user, false)
            }
        };
        let refresh = issue_refresh_token(&conn, ctx, user.id, start.client_type)?;
        Ok(Some(reply(
            StatusCode::OK,
            signed_in(ctx, &user, refresh, !created),
        )))
    };
    let made = run().and_then(|outcome| conn.commit().map(|()| outcome));
    match made {
        Ok(outcome) => outcome,
        Err(e) => {
            crate::log(
                serde_json::json!({ "event": "jellyfin_sign_in_failed_internally", "error": e.to_string() }),
            );
            Some(reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                error("Internal Server Error"),
            ))
        }
    }
}

/// POST /api/auth/device/authorize: a signed-in viewer (`user_id`, from their token) approves
/// the code a TV shows. The code is read as auth.ts sanitizeCode reads it: capitals, and only
/// the characters codes are made of. `token` is the payload of theirs: one from before the account's
/// sign-ins were ended, or of an account that is switched off, approves nothing.
pub fn authorize(
    conn: &Connection,
    ctx: &Context,
    user_id: i64,
    token: &Value,
    body: &Value,
) -> Option<Outcome> {
    let ended = sign_ins_ended(conn, user_id).ok()?;
    if ended.is_none_or(|ended_s| is_over(token, ended_s)) {
        return Some(Outcome {
            status: StatusCode::UNAUTHORIZED,
            json: error("Unauthorized"),
            event: Some(("token_user_disabled", None, Some(user_id))),
        });
    }
    let input = body.get("userCode").unwrap_or(&Value::Null);
    if !truthy(input) {
        return Some(reply(StatusCode::BAD_REQUEST, error("Missing user code")));
    }
    // Of every letter, as Node does it: typed with a long dash or a space of another kind it is the same code.
    let sanitized: String = input
        .as_str()?
        .to_uppercase()
        .chars()
        .filter(|c| c.is_ascii_uppercase() || ('2'..='9').contains(c))
        .collect();
    let record = conn
        .query_row(
            "SELECT deviceCode, expiresAt FROM device_codes WHERE userCode = ?1 AND status = 'pending' LIMIT 1",
            [&sanitized],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, rusqlite::types::Value>(1)?)),
        )
        .optional()
        .ok()?;
    let usable = match &record {
        None => None,
        Some((code, rusqlite::types::Value::Null)) => Some((code, 0)),
        Some((code, rusqlite::types::Value::Text(t))) => {
            Some((code, crate::time::parse_sequelize_date(t)?))
        }
        Some(_) => return None,
    };
    let Some((device_code, _)) = usable.filter(|(_, expires)| ctx.now_ms <= *expires) else {
        return Some(Outcome {
            status: StatusCode::BAD_REQUEST,
            json: error("Invalid or expired user authorization code"),
            event: Some(("pairing_code_invalid", None, Some(user_id))),
        });
    };
    conn.execute(
        "UPDATE device_codes SET userId = ?1, status = 'authorized', updatedAt = ?2 WHERE deviceCode = ?3",
        params![user_id, sequelize_date(ctx.now_ms), device_code],
    )
    .ok()?;
    Some(reply(
        StatusCode::OK,
        object(&[
            ("success", Some(true.into())),
            ("message", Some("Device successfully authorized!".into())),
        ]),
    ))
}

/// auth.ts generateUserCode: six readable characters, a dash after the third.
fn user_code() -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNPQRSTUVWXYZ23456789";
    let mut code = String::with_capacity(7);
    while code.len() < 7 {
        let mut byte = [0u8; 1];
        getrandom::fill(&mut byte).expect("the system's random source");
        // Uniform, as crypto.randomInt: bytes past the last whole round are drawn again.
        if usize::from(byte[0]) >= CHARS.len() * (256 / CHARS.len()) {
            continue;
        }
        if code.len() == 3 {
            code.push('-');
        }
        code.push(char::from(CHARS[usize::from(byte[0]) % CHARS.len()]));
    }
    code
}

/// POST /api/auth/device/code: a TV starting to pair. It shows the code (and a QR code of the
/// address) for five minutes and polls until someone signed in approves it.
pub fn device_code(conn: &Connection, ctx: &Context, origin: &str) -> Option<Outcome> {
    let device_code = random_uuid();
    let code = user_code();
    let now = sequelize_date(ctx.now_ms);
    conn.execute(
        "INSERT INTO device_codes (deviceCode, userCode, status, expiresAt, createdAt, updatedAt) VALUES (?1, ?2, 'pending', ?3, ?4, ?4)",
        params![device_code, code.replace('-', ""), sequelize_date(ctx.now_ms + 5 * 60 * 1000), now],
    )
    .ok()?;
    let url = format!("{origin}/#/verify?code={code}");
    Some(reply(
        StatusCode::OK,
        object(&[
            ("deviceCode", Some(device_code.into())),
            ("userCode", Some(code.into())),
            ("verificationUrl", Some(url.into())),
            ("expiresIn", Some(300.into())),
        ]),
    ))
}

/// POST /api/auth/device/poll with this JSON body: the TV asking whether its pairing code was
/// approved. Once it is, the TV gets its tokens (a TV session) and the code is used up.
pub fn poll(conn: &mut Connection, ctx: &Context, body: &Value) -> Option<Outcome> {
    let device_code = body.get("deviceCode").unwrap_or(&Value::Null);
    if !truthy(device_code) {
        return Some(reply(StatusCode::BAD_REQUEST, error("Missing deviceCode")));
    }
    let device_code = device_code.as_str()?;
    let status_only = |status: Value| reply(StatusCode::OK, object(&[("status", Some(status))]));
    let tx = conn.transaction().ok()?;
    let record = tx
        .query_row(
            "SELECT userId, status, expiresAt FROM device_codes WHERE deviceCode = ?1",
            [device_code],
            |r| {
                Ok((
                    r.get::<_, rusqlite::types::Value>(0)?,
                    r.get::<_, rusqlite::types::Value>(1)?,
                    r.get::<_, rusqlite::types::Value>(2)?,
                ))
            },
        )
        .optional()
        .ok()?;
    let Some((user_id, status, expires_at)) = record else {
        return Some(status_only("expired".into()));
    };
    // `new Date() > record.expiresAt`: a missing date counts as long past.
    let expires_ms = match &expires_at {
        rusqlite::types::Value::Null => 0,
        rusqlite::types::Value::Text(t) => crate::time::parse_sequelize_date(t)?,
        _ => return None,
    };
    let status = json_of(status);
    if ctx.now_ms > expires_ms {
        // Sequelize writes only a change.
        if status != "expired" {
            tx.execute(
                "UPDATE device_codes SET status = 'expired', updatedAt = ?1 WHERE deviceCode = ?2",
                params![sequelize_date(ctx.now_ms), device_code],
            )
            .ok()?;
            tx.commit().ok()?;
        }
        return Some(status_only("expired".into()));
    }
    if status == "pending" {
        return Some(status_only(status));
    }
    if status == "authorized" && js_truthy(&user_id) {
        let rusqlite::types::Value::Integer(user_id) = user_id else {
            return None;
        };
        let user = account_where(&tx, "id", &user_id).ok()?;
        let Some(user) = user.filter(|u| u.active) else {
            return Some(reply(
                StatusCode::FORBIDDEN,
                error("Authorized user is inactive or deleted"),
            ));
        };
        let refresh = issue_refresh_token(&tx, ctx, user.id, "tv").ok()?;
        tx.execute(
            "DELETE FROM device_codes WHERE deviceCode = ?1",
            [device_code],
        )
        .ok()?;
        tx.commit().ok()?;
        let signed = signed_in(ctx, &user, refresh, true);
        return Some(reply(
            StatusCode::OK,
            format!("{{\"status\":\"authorized\",{}", &signed[1..]),
        ));
    }
    Some(status_only(status))
}

/// POST /api/auth/logout with this JSON body: revokes the token's family; never fails.
pub fn logout(conn: &Connection, ctx: &Context, body: &Value) -> Outcome {
    if let Some(token) = body
        .get("refreshToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        let now = sequelize_date(ctx.now_ms);
        let revoke = || -> rusqlite::Result<()> {
            let family: Option<String> = conn
                .query_row(
                    "SELECT family FROM refresh_tokens WHERE tokenHash = ?1",
                    [token_hash(token)],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(family) = family {
                conn.execute(
                    "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = 'signed out', updatedAt = ?1 WHERE family = ?2 AND revokedAt IS NULL",
                    params![now, family],
                )?;
            }
            Ok(())
        };
        if let Err(e) = revoke() {
            crate::log(
                serde_json::json!({ "event": "logout_revoke_failed", "error": e.to_string() }),
            );
        }
    }
    reply(StatusCode::OK, object(&[("success", Some(true.into()))]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_date(d: &str) -> i64 {
        // "2026-12-04 16:49:03.123 +00:00"
        let n = |a: usize, b: usize| d[a..b].parse::<i64>().unwrap();
        let (y, m, day) = (n(0, 4), n(5, 7), n(8, 10));
        let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
        let era = y2.div_euclid(400);
        let yoe = y2 - era * 400;
        let doy = (153 * m2 + 2) / 5 + day - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146097 + doe - 719468;
        days * 86400 + n(11, 13) * 3600 + n(14, 16) * 60 + n(17, 19)
    }

    fn normalize_token(token: &str, secret: &Secret, now_s: u64) -> Value {
        let parts: Vec<&str> = token.split('.').collect();
        let signed = secret.verify(token, now_s).is_some();
        let text = String::from_utf8(crate::secret::b64url_decode(parts[1]).unwrap()).unwrap();
        // Keys in the order written (serde_json's map is sorted: read the order from the text).
        let parsed: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
        let mut keys: Vec<String> = parsed.keys().cloned().collect();
        keys.sort_by_key(|k| text.find(&format!("\"{k}\":")).unwrap());
        let mut payload: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
        let jti = payload.remove("jti").map_or("undefined", |_| "string");
        let exp = payload.remove("exp").unwrap().as_i64().unwrap();
        // Counted from the second after the older sign-ins ended (`made_at`): by the clock, so one more at times.
        let left = match exp - now_s as i64 {
            3602..=3610 => 3601,
            left => left,
        };
        if let Some(Value::String(fam)) = payload.get_mut("fam")
            && !(fam.len() == 4 && fam.starts_with("fam"))
        {
            *fam = "new".into();
        }
        serde_json::json!({ "signed": signed, "keys": keys, "payload": payload, "jti": jti, "expiresIn": left })
    }

    /// The successors Node made (gen-auth-refresh.ts): the same bytes.
    #[test]
    fn a_successor_is_nodes_to_the_byte() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("auth-refresh.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let all = data["successors"].as_array().unwrap();
        for one in all {
            let next = successor(
                &secret,
                one["hash"].as_str().unwrap(),
                &one["userId"],
                one["clientType"].as_str(),
                one["family"].as_str().unwrap(),
                one["exp"].as_u64().unwrap(),
            );
            assert_eq!(token_hash(&next), one["sha256"].as_str().unwrap(), "{one}");
        }
        assert!(all.len() >= 4);
    }

    /// Every case in rust/tests/cases/auth-refresh.json (Node's own outcomes, gen-auth-refresh.ts).
    #[test]
    fn refresh_and_logout_match_node() {
        let dir = portalcast_base::testing::cases();
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("auth-refresh.json")).unwrap())
                .unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let ip = data["ip"].as_str().unwrap();
        let row_ip = data["rowIp"].as_str().unwrap();
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let mut conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            let now_ms = crate::time::now_ms();
            let now_s = now_ms / 1000;
            let at = sequelize_date(now_ms - 5000);
            for u in case["users"].as_array().unwrap() {
                let active = match &u["isActive"] {
                    Value::Null => None,
                    v => Some(v.as_bool().unwrap() as i64),
                };
                conn.execute(
                    "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                    params![u["id"].as_i64(), u["email"].as_str(), u["role"].as_str(), active, at],
                )
                .unwrap();
            }
            let mut tokens: Vec<(String, String)> = Vec::new();
            for (k, r) in case["tokens"].as_object().unwrap() {
                if r.get("successorOf").is_some() {
                    continue;
                }
                let fields: Vec<(&str, Value)> = r["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| (p[0].as_str().unwrap(), p[1].clone()))
                    .collect();
                let expires = r["expiresIn"].as_i64().unwrap();
                // A negative lifetime: signed in the past.
                let (life, signed_at) = if expires < 0 {
                    (0, (now_s as i64 + expires) as u64)
                } else {
                    (expires as u64, now_s)
                };
                tokens.push((k.clone(), secret.sign(&fields, life, signed_at)));
            }
            // Each once the one before it is there, whatever their order.
            let next_one = |tokens: &[(String, String)]| {
                let of = |name: &str| tokens.iter().find(|(k, _)| k == name);
                let all = case["tokens"].as_object().unwrap().iter();
                all.filter(|(k, _)| of(k).is_none()).find_map(|(k, r)| {
                    let (_, before) = of(r["successorOf"].as_str()?)?;
                    Some((k.clone(), before.clone()))
                })
            };
            while let Some((name, before)) = next_one(&tokens) {
                let payload = secret.verify(&before, 0).unwrap();
                let family = payload["fam"].as_str().unwrap();
                let exp = payload["exp"].as_u64().unwrap();
                let client = payload["clientType"].as_str();
                let hash = token_hash(&before);
                let next = successor(&secret, &hash, &payload["userId"], client, family, exp);
                tokens.push((name, next));
            }
            assert_eq!(tokens.len(), case["tokens"].as_object().unwrap().len());
            let name_of = |hash: &str| {
                let known = tokens.iter().find(|(_, t)| token_hash(t) == hash);
                Value::from(known.map_or("new", |(name, _)| name.as_str()))
            };
            let token = |n: &str| {
                tokens
                    .iter()
                    .find(|(k, _)| k == n)
                    .unwrap_or_else(|| panic!("{name}: no token {n}"))
                    .1
                    .clone()
            };
            for r in case["rows"].as_array().unwrap() {
                let exp = sequelize_date(
                    ((now_s as i64 + r["expiresIn"].as_i64().unwrap()) * 1000) as u64,
                );
                let reason = r.get("revokedReason").and_then(Value::as_str);
                let ago = |key: &str| match r.get(key).and_then(Value::as_u64) {
                    Some(s) => sequelize_date(now_ms - s * 1000),
                    None => at.clone(),
                };
                conn.execute(
                    "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, revokedAt, revokedReason, ip, createdAt, updatedAt, lastUsedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![token_hash(&token(r["token"].as_str().unwrap())), r["userId"].as_i64(), r["family"].as_str(), r["clientType"].as_str(), exp, reason.map(|_| ago("revokedAgo")), reason, row_ip, ago("createdAgo"), at, r.get("usedAgo").map(|_| ago("usedAgo"))],
                )
                .unwrap();
            }
            fn fill(v: &Value, token: &dyn Fn(&str) -> String) -> Value {
                match v {
                    Value::String(s) if s.starts_with('$') => token(&s[1..]).into(),
                    Value::Object(m) => {
                        Value::Object(m.iter().map(|(k, x)| (k.clone(), fill(x, token))).collect())
                    }
                    other => other.clone(),
                }
            }
            let body = fill(&case["body"], &token);
            let ctx = Context {
                secret: &secret,
                now_ms,
                ip,
            };
            let outcome = if case["path"] == "/api/auth/refresh" {
                refresh(&mut conn, &ctx, &body).expect(name)
            } else {
                logout(&conn, &ctx, &body)
            };
            let want = &case["answer"];
            assert_eq!(
                outcome.status.as_u16() as u64,
                want["status"].as_u64().unwrap(),
                "{name}"
            );
            let got_body: serde_json::Map<String, Value> =
                serde_json::from_str(&outcome.json).unwrap();
            let mut normalized = serde_json::Map::new();
            let mut keys: Vec<String> = got_body.keys().cloned().collect();
            keys.sort_by_key(|k| outcome.json.find(&format!("\"{k}\":")).unwrap());
            normalized.insert("keys".into(), keys.into());
            for (k, v) in &got_body {
                let n = match v.as_str() {
                    Some(t) if k.ends_with("Token") && t.split('.').count() == 3 => {
                        let mut n = normalize_token(t, &secret, now_s);
                        n["is"] = name_of(&token_hash(t));
                        if let Some(rt) = n["payload"]["rt"].as_str().map(name_of) {
                            n["payload"]["rt"] = rt;
                        }
                        n
                    }
                    _ => v.clone(),
                };
                normalized.insert(k.clone(), n);
            }
            assert_eq!(Value::Object(normalized), want["body"], "{name}");

            let mut stmt = conn.prepare("SELECT tokenHash, userId, family, clientType, expiresAt, lastUsedAt, revokedAt, revokedReason, ip, createdAt, updatedAt FROM refresh_tokens ORDER BY rowid").unwrap();
            let rows: Vec<Value> = stmt
                .query_map([], |r| {
                    let hash: String = r.get(0)?;
                    let when = |d: Option<String>| d.map(|d| if d <= at { "before" } else { "now" });
                    let family: String = r.get(2)?;
                    let fam_label = if family.len() == 4 && family.starts_with("fam") { family.clone() } else { "new".into() };
                    Ok(serde_json::json!({
                        "token": tokens.iter().find(|(_, t)| token_hash(t) == hash).map_or("new".to_string(), |(k, _)| k.clone()),
                        "userId": r.get::<_, i64>(1)?,
                        "family": fam_label,
                        "clientType": r.get::<_, Option<String>>(3)?,
                        "expiresIn": parse_date(&r.get::<_, String>(4)?) - now_s as i64,
                        "lastUsedAt": when(r.get(5)?),
                        "revokedAt": when(r.get(6)?),
                        "revokedReason": r.get::<_, Option<String>>(7)?,
                        "ip": r.get::<_, Option<String>>(8)?,
                        "createdAt": when(r.get(9)?),
                        "updatedAt": when(r.get(10)?),
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(rows), case["after"], "{name}");

            let events: Vec<Value> = outcome
                .event
                .iter()
                .map(|(kind, detail, user)| serde_json::json!({ "kind": kind, "userId": user, "path": case["path"], "detail": detail }))
                .collect();
            assert_eq!(Value::Array(events), case["events"], "{name}");
        }
    }

    /// Every case in rust/tests/cases/auth-login.json (Node's own outcomes, gen-auth-login.ts).
    #[test]
    fn login_matches_node() {
        let dir = portalcast_base::testing::cases();
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("auth-login.json")).unwrap())
                .unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let ip = data["ip"].as_str().unwrap();
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            let now_ms = crate::time::now_ms();
            let now_s = now_ms / 1000;
            let at = sequelize_date(now_ms - 5000);
            for u in case["users"].as_array().unwrap() {
                let id = u["id"].as_i64().unwrap();
                let (hash, salt) = match u.get("pw") {
                    Some(pw) => {
                        let hash = match pw.get("raw").and_then(Value::as_str) {
                            Some(raw) => raw.to_string(),
                            None => {
                                let n = pw["iterations"].as_u64().unwrap() as u32;
                                let h = hex(&crate::password::pbkdf2_sha512(
                                    pw["password"].as_str().unwrap().as_bytes(),
                                    pw["salt"].as_str().unwrap().as_bytes(),
                                    n,
                                ));
                                if pw.get("legacy").and_then(Value::as_bool) == Some(true) {
                                    h
                                } else {
                                    format!("{n}${h}")
                                }
                            }
                        };
                        // Node's hash for the same recipe.
                        assert_eq!(
                            token_hash(&hash),
                            case["hashSha256"][id.to_string()].as_str().unwrap(),
                            "{name}"
                        );
                        (Some(hash), pw["salt"].as_str().map(String::from))
                    }
                    None => (None, None),
                };
                let active = match &u["isActive"] {
                    Value::Null => None,
                    v => Some(v.as_bool().unwrap() as i64),
                };
                conn.execute(
                    "INSERT INTO users (id, email, name, role, isActive, avatarUrl, passwordHash, salt, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                    params![id, u["email"].as_str(), u["name"].as_str(), u["role"].as_str(), active, u.get("avatarUrl").and_then(Value::as_str), hash, salt, at],
                )
                .unwrap();
            }
            let cfg = &case["config"];
            let config = LoginConfig {
                admin_email: cfg
                    .get("adminEmail")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                admin_emails: cfg
                    .get("adminEmails")
                    .and_then(Value::as_str)
                    .map(|s| {
                        s.split(',')
                            .map(|x| x.trim().to_string())
                            .filter(|x| !x.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                admin_password: cfg
                    .get("adminPassword")
                    .and_then(Value::as_str)
                    .map(String::from),
                google_client_id: String::new(),
            };
            let db = std::sync::Mutex::new(conn);
            let ctx = Context {
                secret: &secret,
                now_ms,
                ip,
            };
            let outcome = login(&db, &ctx, &config, &case["body"])
                .expect(name)
                .outcome;
            let want = &case["answer"];
            assert_eq!(
                outcome.status.as_u16() as u64,
                want["status"].as_u64().unwrap(),
                "{name}"
            );
            let parsed: serde_json::Map<String, Value> =
                serde_json::from_str(&outcome.json).unwrap();
            let order = |text: &str, map: &serde_json::Map<String, Value>| {
                let mut keys: Vec<String> = map.keys().cloned().collect();
                keys.sort_by_key(|k| text.find(&format!("\"{k}\":")).unwrap());
                keys
            };
            let mut body = serde_json::Map::new();
            body.insert("keys".into(), order(&outcome.json, &parsed).into());
            for (k, v) in &parsed {
                let n = match v {
                    Value::String(t) if k.ends_with("Token") => normalize_token(t, &secret, now_s),
                    Value::Object(user) if k == "user" => {
                        let text = &outcome.json[outcome.json.find("\"user\":").unwrap()..];
                        let mut m = user.clone();
                        m.insert("keys".into(), order(text, user).into());
                        Value::Object(m)
                    }
                    other => other.clone(),
                };
                body.insert(k.clone(), n);
            }
            assert_eq!(Value::Object(body), want["body"], "{name}");

            let conn = db.into_inner().unwrap();
            let when = |d: Option<String>| d.map(|d| if d == at { "before" } else { "now" });
            let users: Vec<Value> = conn
                .prepare("SELECT id, email, name, role, isActive, preferences, passwordHash, salt, avatarUrl, lastLogin, createdAt, updatedAt FROM users ORDER BY id")
                .unwrap()
                .query_map([], |r| {
                    Ok(serde_json::json!({
                        "id": r.get::<_, i64>(0)?, "email": r.get::<_, Option<String>>(1)?, "name": r.get::<_, Option<String>>(2)?,
                        "role": r.get::<_, Option<String>>(3)?, "isActive": r.get::<_, Option<i64>>(4)?, "preferences": r.get::<_, Option<String>>(5)?,
                        "passwordHash": r.get::<_, Option<String>>(6)?.map(|_| "set"), "salt": r.get::<_, Option<String>>(7)?,
                        "avatarUrl": r.get::<_, Option<String>>(8)?, "lastLogin": when(r.get(9)?), "createdAt": when(r.get(10)?), "updatedAt": when(r.get(11)?),
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(users), case["users_after"], "{name}");
            let tokens: Vec<Value> = conn
                .prepare("SELECT userId, clientType, expiresAt, lastUsedAt, revokedAt, revokedReason, ip, createdAt, updatedAt FROM refresh_tokens ORDER BY rowid")
                .unwrap()
                .query_map([], |r| {
                    Ok(serde_json::json!({
                        "userId": r.get::<_, i64>(0)?, "family": "new", "clientType": r.get::<_, Option<String>>(1)?,
                        "expiresIn": ((parse_date(&r.get::<_, String>(2)?) - now_s as i64) as f64 / 10.0 + 0.5).floor() as i64 * 10,
                        "lastUsedAt": when(r.get(3)?), "revokedAt": when(r.get(4)?), "revokedReason": r.get::<_, Option<String>>(5)?,
                        "ip": r.get::<_, Option<String>>(6)?, "createdAt": when(r.get(7)?), "updatedAt": when(r.get(8)?),
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(tokens), case["tokens"], "{name}");
            let events: Vec<Value> = outcome
                .event
                .iter()
                .map(|(kind, detail, user)| serde_json::json!({ "kind": kind, "userId": user, "path": "/api/auth/login", "detail": detail }))
                .collect();
            assert_eq!(Value::Array(events), case["events"], "{name}");
        }
    }

    /// A random pairing value by its shape, as gen-auth-pairing.ts writes it.
    fn shape(v: &str) -> String {
        let readable = |c: char| (c.is_ascii_uppercase() && c != 'O') || ('2'..='9').contains(&c);
        let b: Vec<char> = v.chars().collect();
        let uuid = b.len() == 36
            && b.iter().enumerate().all(|(i, c)| {
                if [8, 13, 18, 23].contains(&i) {
                    *c == '-'
                } else {
                    c.is_ascii_digit() || ('a'..='f').contains(c)
                }
            })
            && b[14] == '4'
            && "89ab".contains(b[19]);
        if uuid {
            "<uuid>".into()
        } else if b.len() == 7
            && b[3] == '-'
            && b.iter().enumerate().all(|(i, c)| i == 3 || readable(*c))
        {
            "<user code>".into()
        } else if b.len() == 6 && b.iter().all(|c| readable(*c)) {
            "<user code, plain>".into()
        } else {
            v.into()
        }
    }

    /// An account whose address has letters outside ASCII is found, as Node stored it.
    #[test]
    fn an_address_in_other_letters_reaches_its_account() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let hash = crate::password::pbkdf2_sha512(b"Right-horse9", b"5a17", 1000);
        let hash: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        for email in ["zo\u{eb}@example.org", "kim@example.org"] {
            conn.execute(
                "INSERT INTO users (email, name, role, isActive, passwordHash, salt, createdAt, updatedAt) VALUES (?1, 'A', 'user', 1, ?2, '5a17', '', '')",
                params![email, format!("1000${hash}")],
            )
            .unwrap();
        }
        let db = std::sync::Mutex::new(conn);
        let secret = Secret::from_value("a secret of the tests");
        let ctx = Context {
            secret: &secret,
            now_ms: crate::time::now_ms(),
            ip: "203.0.113.5",
        };
        let config = LoginConfig {
            admin_email: "boss@example.org".into(),
            admin_emails: Vec::new(),
            admin_password: None,
            google_client_id: String::new(),
        };
        let body =
            serde_json::json!({ "email": " ZO\u{cb}@Example.org ", "password": "Right-horse9" });
        let said = login(&db, &ctx, &config, &body).unwrap().outcome;
        assert_eq!(said.status, StatusCode::OK, "{}", said.json);

        let with_google = |email: &str| {
            let claims = serde_json::json!({ "email": email, "email_verified": true });
            let verify =
                move |_: &str| crate::google::Verdict::Valid(claims.as_object().unwrap().clone());
            let body = serde_json::json!({ "idToken": "one" });
            google(&db, &ctx, &config, &body, &verify).map(|said| said.outcome.status)
        };
        assert_eq!(with_google("Zo\u{cb}@example.org"), Some(StatusCode::OK));
        // Somebody new: first_sign_in.rs, or Node.
        assert_eq!(with_google("ren\u{e9}@example.org"), None);
        // The Kelvin sign is no k.
        let other = with_google("\u{212a}im@example.org");
        assert_eq!(other, Some(StatusCode::BAD_REQUEST));
    }

    /// Whatever was set up on an account that nobody had let in ends when it becomes an admin's; an account in use keeps
    /// its password.
    #[test]
    fn an_account_that_becomes_an_admins_starts_over() {
        const OWN: &str = "Right-horse9";
        const ADMIN: &str = "the admin password";
        let hash = crate::password::pbkdf2_sha512(OWN.as_bytes(), b"5a17", 1000);
        let hash: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        let secret = Secret::from_value("a secret of the tests");
        let ctx = Context {
            secret: &secret,
            now_ms: crate::time::now_ms(),
            ip: "203.0.113.5",
        };
        let config = LoginConfig {
            admin_email: "boss@example.org".into(),
            admin_emails: Vec::new(),
            admin_password: Some(ADMIN.into()),
            google_client_id: String::new(),
        };
        for (is_google, role, is_active) in [
            (false, "user", false),
            (false, "admin", false),
            (false, "user", true),
            (true, "user", false),
            (true, "admin", false),
            (true, "user", true),
        ] {
            let name = format!("google {is_google}, {role}, active {is_active}");
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            conn.execute(
                "INSERT INTO users (id, email, name, role, isActive, passwordHash, salt, resetToken, createdAt, updatedAt) VALUES (1, 'boss@example.org', 'B', ?1, ?2, ?3, '5a17', 'r', '', '')",
                params![role, is_active, format!("1000${hash}")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO refresh_tokens (tokenHash, userId, family, expiresAt, createdAt, updatedAt) VALUES ('old', 1, 'f', '2099-01-01 00:00:00.000 +00:00', '', '')",
                [],
            )
            .unwrap();
            let db = std::sync::Mutex::new(conn);
            let sign_in = |password: &str| {
                let body = serde_json::json!({ "email": "boss@example.org", "password": password });
                login(&db, &ctx, &config, &body).unwrap()
            };
            let made = if is_google {
                let verify = |_: &str| {
                    let claims =
                        serde_json::json!({ "email": "boss@example.org", "email_verified": true });
                    crate::google::Verdict::Valid(claims.as_object().unwrap().clone())
                };
                let body = serde_json::json!({ "idToken": "one" });
                google(&db, &ctx, &config, &body, &verify).unwrap()
            } else {
                sign_in(ADMIN)
            };
            let left: (i64, bool, bool, bool) = db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT isActive, passwordHash IS NOT NULL, resetToken IS NOT NULL, (SELECT revokedAt IS NULL FROM refresh_tokens WHERE tokenHash = 'old') FROM users",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .unwrap();
            // Another admin switched this one off: Google does not undo that.
            if is_google && role == "admin" {
                assert_eq!(made.outcome.status, StatusCode::FORBIDDEN, "{name}");
                assert_eq!(left, (0, true, true, true), "{name}");
                continue;
            }
            assert_eq!(made.outcome.status, StatusCode::OK, "{name}");
            assert_eq!(made.changed, Some(1), "{name}");
            assert_eq!(left, (1, is_active, is_active, is_active), "{name}");
            let own = sign_in(OWN).outcome.status;
            assert_eq!(own == StatusCode::OK, is_active, "{name}");
            // The answer's token counts, though the older ones end in the same second.
            let answer: Value = serde_json::from_str(&made.outcome.json).unwrap();
            let token = answer["accessToken"].as_str().unwrap();
            let ended: Option<String> = db
                .lock()
                .unwrap()
                .query_row("SELECT signInsEndedAt FROM users", [], |r| r.get(0))
                .unwrap();
            let ended = ended.map_or(rusqlite::types::Value::Null, Into::into);
            let payload = secret.verify(token, ctx.now_ms / 1000).unwrap();
            assert!(!is_over(&payload, ended_second(&ended)), "{name}");
        }
    }

    /// One from before they were recorded has no row that could be revoked.
    #[test]
    fn an_unrecorded_refresh_token_ends_with_the_sign_ins() {
        let secret = Secret::from_value("a secret of the tests");
        let now_ms = crate::time::now_ms();
        let ctx = Context {
            secret: &secret,
            now_ms,
            ip: "203.0.113.5",
        };
        let hour = 3600;
        for (kind, ttl) in [("web", WEB_TTL_S), ("tv", TV_TTL_S)] {
            // Made two hours ago; the sign-ins ended never, before that, and after it.
            for (ended_ago, is_taken) in [(None, true), (Some(3 * hour), true), (Some(hour), false)]
            {
                let mut conn = Connection::open_in_memory().unwrap();
                conn.execute_batch(include_str!("../../../schema/schema.sql"))
                    .unwrap();
                let ended = ended_ago.map(|ago| sequelize_date(now_ms - ago * 1000));
                conn.execute(
                    "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt, signInsEndedAt) VALUES (1, 'a@example.org', 'user', 1, '', '', ?1)",
                    [ended],
                )
                .unwrap();
                let fields = [
                    ("userId", 1.into()),
                    ("type", "refresh".into()),
                    ("clientType", kind.into()),
                ];
                let token = secret.sign(&fields, ttl, now_ms / 1000 - 2 * hour);
                let body = serde_json::json!({ "refreshToken": token });
                let outcome = refresh(&mut conn, &ctx, &body).unwrap();
                let name = format!("{kind}, ended {ended_ago:?} s ago");
                assert_eq!(outcome.status == StatusCode::OK, is_taken, "{name}");
                let rows: i64 = conn
                    .query_row("SELECT COUNT(*) FROM refresh_tokens", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(rows, if is_taken { 2 } else { 0 }, "{name}");
            }
        }
    }

    #[test]
    fn public_origins_read_as_node_reads_them() {
        assert_eq!(
            public_origin("https://Play.Example.org:443/x?y#z").as_deref(),
            Some("https://play.example.org")
        );
        assert_eq!(
            public_origin("http://[::1]:3010").as_deref(),
            Some("http://[::1]:3010")
        );
        assert_eq!(public_origin(""), None);
        assert_eq!(public_origin("ftp://x.org"), None);
        for _ in 0..200 {
            assert_eq!(shape(&user_code()), "<user code>");
        }
    }

    #[test]
    fn a_pairing_code_is_read_however_it_was_typed() {
        let secret = Secret::from_value("a-secret-of-this-test-only-0123456789");
        let ctx = Context {
            secret: &secret,
            now_ms: crate::time::now_ms(),
            ip: "127.0.0.1",
        };
        let approve = |typed: &str, code: &str| {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            let until = sequelize_date(ctx.now_ms + 60_000);
            conn.execute_batch("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.org', 'user', 1, '', '')")
                .unwrap();
            conn.execute(
                "INSERT INTO device_codes (deviceCode, userCode, status, expiresAt, createdAt, updatedAt) VALUES ('d', ?1, 'pending', ?2, '', '')",
                params![code, until],
            )
            .unwrap();
            let token = serde_json::json!({ "exp": ctx.now_ms / 1000 + ACCESS_S });
            let body = serde_json::json!({ "userCode": typed });
            authorize(&conn, &ctx, 1, &token, &body)
                .expect(typed)
                .status
        };
        for typed in [
            "abc\u{2013}def",
            "abc\u{a0}def\u{2009}",
            "\u{feff}ABC\u{2011}DEF",
        ] {
            assert_eq!(approve(typed, "ABCDEF"), StatusCode::OK, "{typed:?}");
        }
        // As JavaScript's toUpperCase: two letters for one, and a letter of another script.
        assert_eq!(approve("ab\u{df}def", "ABSSDEF"), StatusCode::OK);
        assert_eq!(approve("abcde\u{444}", "ABCDEF"), StatusCode::BAD_REQUEST);
    }

    /// Every case in rust/tests/cases/auth-pairing.json (gen-auth-pairing.ts).
    #[test]
    fn pairing_matches_node() {
        let dir = portalcast_base::testing::cases();
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("auth-pairing.json")).unwrap())
                .unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let ip = data["ip"].as_str().unwrap();
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let mut conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            let now_ms = crate::time::now_ms();
            let now_s = now_ms / 1000;
            let at = sequelize_date(now_ms - 5000);
            for u in case["users"].as_array().unwrap() {
                let ended = u["endedIn"]
                    .as_i64()
                    .map(|s| sequelize_date((now_ms as i64 + s * 1000) as u64));
                conn.execute(
                    "INSERT INTO users (id, email, name, role, isActive, avatarUrl, createdAt, updatedAt, signInsEndedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
                    params![u["id"].as_i64(), u["email"].as_str(), u["name"].as_str(), u["role"].as_str(), u["isActive"].as_bool().map(i64::from), u.get("avatarUrl").and_then(Value::as_str), at, ended],
                )
                .unwrap();
            }
            for c in case["codes"].as_array().unwrap() {
                let expires = c["expiresIn"]
                    .as_i64()
                    .map(|s| sequelize_date((now_ms as i64 + s * 1000) as u64));
                conn.execute(
                    "INSERT INTO device_codes (deviceCode, userCode, userId, status, expiresAt, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![c["deviceCode"].as_str(), c["userCode"].as_str(), c["userId"].as_i64(), c["status"].as_str(), expires, at],
                )
                .unwrap();
            }
            let ctx = Context {
                secret: &secret,
                now_ms,
                ip,
            };
            let outcome = if case["path"].as_str().unwrap().ends_with("/code") {
                let origin = public_origin(
                    case.get("publicBaseUrl")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
                if case.get("leftToNode").and_then(Value::as_bool) == Some(true) {
                    assert_eq!(origin, None, "{name}");
                    continue;
                }
                device_code(&conn, &ctx, &origin.expect(name)).expect(name)
            } else if let Some(user) = case.get("signedInAs").and_then(Value::as_i64) {
                let token = serde_json::json!({ "exp": now_ms / 1000 + ACCESS_S });
                authorize(&conn, &ctx, user, &token, &case["body"]).expect(name)
            } else {
                poll(&mut conn, &ctx, &case["body"]).expect(name)
            };
            let given: Vec<String> = case["codes"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|c| {
                    [
                        c["deviceCode"].as_str().unwrap().to_string(),
                        c["userCode"].as_str().unwrap().to_string(),
                    ]
                })
                .collect();
            let shaped = |v: Value| match v.as_str() {
                Some(t) if !given.iter().any(|g| g == t) => Value::from(shape(t)),
                _ => v,
            };
            let want = &case["answer"];
            assert_eq!(
                outcome.status.as_u16() as u64,
                want["status"].as_u64().unwrap(),
                "{name}"
            );
            let parsed: serde_json::Map<String, Value> =
                serde_json::from_str(&outcome.json).unwrap();
            let order = |text: &str, map: &serde_json::Map<String, Value>| {
                let mut keys: Vec<String> = map.keys().cloned().collect();
                keys.sort_by_key(|k| text.find(&format!("\"{k}\":")).unwrap());
                keys
            };
            let mut body = serde_json::Map::new();
            body.insert("keys".into(), order(&outcome.json, &parsed).into());
            for (k, v) in &parsed {
                let n = match v {
                    Value::String(t) if k.ends_with("Token") => normalize_token(t, &secret, now_s),
                    Value::Object(user) if k == "user" => {
                        let text = &outcome.json[outcome.json.find("\"user\":").unwrap()..];
                        let mut m = user.clone();
                        m.insert("keys".into(), order(text, user).into());
                        Value::Object(m)
                    }
                    Value::String(t) if k == "verificationUrl" => {
                        let code = parsed["userCode"].as_str().unwrap();
                        assert_eq!(shape(code), "<user code>", "{name}");
                        Value::from(t.replace(&format!("code={code}"), "code=<user code>"))
                    }
                    other => shaped(other.clone()),
                };
                body.insert(k.clone(), n);
            }
            assert_eq!(Value::Object(body), want["body"], "{name}");
            let when = |d: Option<String>| d.map(|d| if d == at { "before" } else { "now" });
            let secs = |d: Option<String>| {
                d.map(|d| ((parse_date(&d) - now_s as i64) as f64 / 10.0 + 0.5).floor() as i64 * 10)
            };
            let codes: Vec<Value> = conn
                .prepare("SELECT deviceCode, userCode, userId, status, expiresAt, createdAt, updatedAt FROM device_codes ORDER BY rowid")
                .unwrap()
                .query_map([], |r| {
                    Ok(serde_json::json!({
                        "deviceCode": shaped(r.get::<_, String>(0)?.into()), "userCode": shaped(r.get::<_, Option<String>>(1)?.into()), "userId": r.get::<_, Option<i64>>(2)?,
                        "status": r.get::<_, Option<String>>(3)?, "expiresIn": secs(r.get(4)?), "createdAt": when(r.get(5)?), "updatedAt": when(r.get(6)?),
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(codes), case["codesAfter"], "{name}");
            let tokens: Vec<Value> = conn
                .prepare(
                    "SELECT userId, clientType, expiresAt, ip FROM refresh_tokens ORDER BY rowid",
                )
                .unwrap()
                .query_map([], |r| {
                    Ok(serde_json::json!({
                        "userId": r.get::<_, i64>(0)?, "clientType": r.get::<_, Option<String>>(1)?,
                        "ip": r.get::<_, Option<String>>(3)?, "expiresIn": secs(r.get(2)?),
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(tokens), case["tokensAfter"], "{name}");
            let events: Vec<Value> = outcome
                .event
                .iter()
                .map(|(k, d, u)| serde_json::json!({ "kind": k, "userId": u, "detail": d }))
                .collect();
            assert_eq!(Value::Array(events), case["events"], "{name}");
        }
    }

    /// Every sign-in in rust/tests/cases/auth-google.json (gen-auth-google.ts), with the token
    /// taken as verified (google.rs's own test covers the token checks).
    #[test]
    fn google_sign_in_matches_node() {
        use crate::google::Verdict;
        let dir = portalcast_base::testing::cases();
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("auth-google.json")).unwrap())
                .unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let ip = data["ip"].as_str().unwrap();
        let fresh = || {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            conn
        };
        let config_of = |cfg: &Value| LoginConfig {
            admin_email: cfg
                .get("adminEmail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            admin_emails: cfg
                .get("adminEmails")
                .and_then(Value::as_str)
                .map(|s| {
                    s.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            admin_password: None,
            google_client_id: data["clientId"].as_str().unwrap().to_string(),
        };
        let never = |_: &str| -> Verdict { panic!("verified before the body was checked") };

        for early in data["early"].as_array().unwrap() {
            let db = std::sync::Mutex::new(fresh());
            let ctx = Context {
                secret: &secret,
                now_ms: crate::time::now_ms(),
                ip,
            };
            let out = google(&db, &ctx, &config_of(&Value::Null), &early["body"], &never)
                .unwrap()
                .outcome;
            assert_eq!(
                out.status.as_u16() as u64,
                early["answer"]["status"].as_u64().unwrap()
            );
            assert_eq!(
                serde_json::from_str::<Value>(&out.json).unwrap(),
                early["answer"]["body"]
            );
        }
        {
            let db = std::sync::Mutex::new(fresh());
            let ctx = Context {
                secret: &secret,
                now_ms: crate::time::now_ms(),
                ip,
            };
            let out = google(
                &db,
                &ctx,
                &config_of(&Value::Null),
                &serde_json::json!({ "idToken": "x.y.z" }),
                &|_| Verdict::Invalid,
            )
            .unwrap()
            .outcome;
            let want = &data["refused"];
            assert_eq!(
                out.status.as_u16() as u64,
                want["answer"]["status"].as_u64().unwrap()
            );
            assert_eq!(
                serde_json::from_str::<Value>(&out.json).unwrap(),
                want["answer"]["body"]
            );
            let events: Vec<Value> = out
                .event
                .iter()
                .map(|(k, d, u)| serde_json::json!({ "kind": k, "userId": u, "detail": d }))
                .collect();
            assert_eq!(Value::Array(events), want["events"]);
        }

        for case in data["routes"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let conn = fresh();
            let now_ms = crate::time::now_ms();
            let now_s = now_ms / 1000;
            let at = sequelize_date(now_ms - 5000);
            for u in case["users"].as_array().unwrap() {
                conn.execute(
                    "INSERT INTO users (id, email, name, role, isActive, avatarUrl, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                    params![u["id"].as_i64(), u["email"].as_str(), u["name"].as_str(), u["role"].as_str(), u["isActive"].as_bool().map(i64::from), u.get("avatarUrl").and_then(Value::as_str), at],
                )
                .unwrap();
            }
            let claims = case["claims"].as_object().unwrap().clone();
            let mut body = serde_json::json!({ "idToken": "verified.by.test" });
            if let Some(ct) = case.get("clientType") {
                body["clientType"] = ct.clone();
            }
            let db = std::sync::Mutex::new(conn);
            let ctx = Context {
                secret: &secret,
                now_ms,
                ip,
            };
            let outcome = google(&db, &ctx, &config_of(&case["config"]), &body, &|_| {
                Verdict::Valid(claims.clone())
            });
            if case.get("leftToNode").and_then(Value::as_bool) == Some(true) {
                assert!(outcome.is_none(), "{name}");
                let conn = db.into_inner().unwrap();
                let n: i64 = conn
                    .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(
                    n,
                    case["users"].as_array().unwrap().len() as i64,
                    "{name}: nothing written"
                );
                continue;
            }
            let outcome = outcome.expect(name).outcome;
            let want = &case["answer"];
            assert_eq!(
                outcome.status.as_u16() as u64,
                want["status"].as_u64().unwrap(),
                "{name}"
            );
            let parsed: serde_json::Map<String, Value> =
                serde_json::from_str(&outcome.json).unwrap();
            let order = |text: &str, map: &serde_json::Map<String, Value>| {
                let mut keys: Vec<String> = map.keys().cloned().collect();
                keys.sort_by_key(|k| text.find(&format!("\"{k}\":")).unwrap());
                keys
            };
            let mut got = serde_json::Map::new();
            got.insert("keys".into(), order(&outcome.json, &parsed).into());
            for (k, v) in &parsed {
                let n = match v {
                    Value::String(t) if k.ends_with("Token") => normalize_token(t, &secret, now_s),
                    Value::Object(user) if k == "user" => {
                        let text = &outcome.json[outcome.json.find("\"user\":").unwrap()..];
                        let mut m = user.clone();
                        m.insert("keys".into(), order(text, user).into());
                        Value::Object(m)
                    }
                    other => other.clone(),
                };
                got.insert(k.clone(), n);
            }
            assert_eq!(Value::Object(got), want["body"], "{name}");
            let conn = db.into_inner().unwrap();
            let when = |d: Option<String>| d.map(|d| if d == at { "before" } else { "now" });
            let users: Vec<Value> = conn
                .prepare("SELECT id, email, name, role, isActive, preferences, avatarUrl, lastLogin, createdAt, updatedAt FROM users ORDER BY id")
                .unwrap()
                .query_map([], |r| {
                    Ok(serde_json::json!({
                        "id": r.get::<_, i64>(0)?, "email": r.get::<_, Option<String>>(1)?, "name": r.get::<_, Option<String>>(2)?,
                        "role": r.get::<_, Option<String>>(3)?, "isActive": r.get::<_, Option<i64>>(4)?, "preferences": r.get::<_, Option<String>>(5)?,
                        "avatarUrl": r.get::<_, Option<String>>(6)?, "lastLogin": when(r.get(7)?), "createdAt": when(r.get(8)?), "updatedAt": when(r.get(9)?),
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(users), case["usersAfter"], "{name}");
            let tokens: Vec<Value> = conn
                .prepare("SELECT userId, clientType, expiresAt, ip FROM refresh_tokens ORDER BY rowid")
                .unwrap()
                .query_map([], |r| {
                    Ok(serde_json::json!({
                        "userId": r.get::<_, i64>(0)?, "clientType": r.get::<_, Option<String>>(1)?, "ip": r.get::<_, Option<String>>(3)?,
                        "expiresIn": ((parse_date(&r.get::<_, String>(2)?) - now_s as i64) as f64 / 10.0 + 0.5).floor() as i64 * 10,
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(tokens), case["tokensAfter"], "{name}");
            let events: Vec<Value> = outcome
                .event
                .iter()
                .map(|(k, d, u)| serde_json::json!({ "kind": k, "userId": u, "detail": d }))
                .collect();
            assert_eq!(Value::Array(events), case["events"], "{name}");
        }
    }

    /// Every case in rust/tests/cases/auth-jellyfin.json (gen-auth-jellyfin.ts): the request
    /// sent to Jellyfin, how its answer is read, and what the sign-in does.
    #[test]
    fn jellyfin_sign_in_matches_node() {
        let dir = portalcast_base::testing::cases();
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("auth-jellyfin.json")).unwrap())
                .unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let ip = data["ip"].as_str().unwrap();
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let c = &case["config"];
            let config = JellyfinConfig {
                base: crate::jellyfin::base_url(
                    c["url"].as_str().unwrap_or(""),
                    c["key"].as_str().unwrap_or(""),
                )
                .filter(|_| c["signIn"].as_bool() == Some(true)),
                allow_new: c["newUsers"].as_str() == Some("allow"),
                admins: c["admins"].as_bool() == Some(true),
            };
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            let now_ms = crate::time::now_ms();
            let now_s = now_ms / 1000;
            let at = sequelize_date(now_ms - 5000);
            for u in case["users"].as_array().unwrap() {
                conn.execute(
                    "INSERT INTO users (id, email, name, role, isActive, jellyfinUserId, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                    params![u["id"].as_i64(), u["email"].as_str(), u["name"].as_str(), u["role"].as_str(), u["isActive"].as_bool().map(i64::from), u["jellyfinUserId"].as_str(), at],
                )
                .unwrap();
            }
            let db = std::sync::Mutex::new(conn);
            let ctx = Context {
                secret: &secret,
                now_ms,
                ip,
            };
            let outcome = match jellyfin_start(&config, &case["body"]).expect(name) {
                Err(outcome) => {
                    assert!(case["sent"].is_null(), "{name}: Jellyfin was asked");
                    Some(outcome)
                }
                Ok(start) => {
                    let (url, headers, body) = crate::jellyfin::sign_in_request(
                        &start.base,
                        &start.username,
                        &start.password,
                        start.client_type,
                    );
                    let sent = &case["sent"];
                    assert_eq!(url, sent["url"].as_str().unwrap(), "{name}");
                    assert_eq!(sent["method"], "POST");
                    assert_eq!(sent["redirect"], "error");
                    let headers: serde_json::Map<String, Value> = headers
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), Value::from(v)))
                        .collect();
                    assert_eq!(Value::Object(headers), sent["headers"], "{name}");
                    assert_eq!(body, sent["body"].as_str().unwrap(), "{name}");
                    let jf = &case["jellyfin"];
                    let status = jf["status"].as_u64().unwrap() as u16;
                    // fetch with redirect: "error" throws on a redirect.
                    let answer = if (300..400).contains(&status) {
                        Err("redirected".to_string())
                    } else {
                        crate::jellyfin::read_answer(
                            status,
                            jf["body"].as_str().unwrap().as_bytes(),
                            &start.username,
                        )
                    };
                    jellyfin_finish(&db, &ctx, &config, &start, answer)
                }
            };
            let conn = db.into_inner().unwrap();
            if case.get("leftToNode").and_then(Value::as_bool) == Some(true) {
                assert!(outcome.is_none(), "{name}");
                let n: i64 = conn
                    .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(
                    n,
                    case["users"].as_array().unwrap().len() as i64,
                    "{name}: nothing written"
                );
                continue;
            }
            let outcome = outcome.expect(name);
            let want = &case["answer"];
            assert_eq!(
                outcome.status.as_u16() as u64,
                want["status"].as_u64().unwrap(),
                "{name}"
            );
            let parsed: serde_json::Map<String, Value> =
                serde_json::from_str(&outcome.json).unwrap();
            let order = |text: &str, map: &serde_json::Map<String, Value>| {
                let mut keys: Vec<String> = map.keys().cloned().collect();
                keys.sort_by_key(|k| text.find(&format!("\"{k}\":")).unwrap());
                keys
            };
            let mut got = serde_json::Map::new();
            got.insert("keys".into(), order(&outcome.json, &parsed).into());
            for (k, v) in &parsed {
                let n = match v {
                    Value::String(t) if k.ends_with("Token") => normalize_token(t, &secret, now_s),
                    Value::Object(user) if k == "user" => {
                        let text = &outcome.json[outcome.json.find("\"user\":").unwrap()..];
                        let mut m = user.clone();
                        m.insert("keys".into(), order(text, user).into());
                        Value::Object(m)
                    }
                    other => other.clone(),
                };
                got.insert(k.clone(), n);
            }
            assert_eq!(Value::Object(got), want["body"], "{name}");
            let key = secret.encryption_key();
            let when = |d: Option<String>| d.map(|d| if d == at { "before" } else { "now" });
            let users: Vec<Value> = conn
                .prepare("SELECT id, email, name, role, isActive, preferences, avatarUrl, jellyfinUserId, jellyfinTokenEnc, lastLogin, createdAt, updatedAt FROM users ORDER BY id")
                .unwrap()
                .query_map([], |r| {
                    Ok(serde_json::json!({
                        "id": r.get::<_, i64>(0)?, "email": r.get::<_, Option<String>>(1)?, "name": r.get::<_, Option<String>>(2)?,
                        "role": r.get::<_, Option<String>>(3)?, "isActive": r.get::<_, Option<i64>>(4)?, "preferences": r.get::<_, Option<String>>(5)?,
                        "avatarUrl": r.get::<_, Option<String>>(6)?, "jellyfinUserId": r.get::<_, Option<String>>(7)?,
                        "jellyfinTokenEnc": r.get::<_, Option<String>>(8)?.map(|e| format!("opens to {}", crate::crypto::decrypt(&key, &e).unwrap())),
                        "lastLogin": when(r.get(9)?), "createdAt": when(r.get(10)?), "updatedAt": when(r.get(11)?),
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(users), case["usersAfter"], "{name}");
            let tokens: Vec<Value> = conn
                .prepare("SELECT userId, clientType, expiresAt, ip FROM refresh_tokens ORDER BY rowid")
                .unwrap()
                .query_map([], |r| {
                    Ok(serde_json::json!({
                        "userId": r.get::<_, i64>(0)?, "clientType": r.get::<_, Option<String>>(1)?, "ip": r.get::<_, Option<String>>(3)?,
                        "expiresIn": ((parse_date(&r.get::<_, String>(2)?) - now_s as i64) as f64 / 10.0 + 0.5).floor() as i64 * 10,
                    }))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::Array(tokens), case["tokensAfter"], "{name}");
            let events: Vec<Value> = outcome
                .event
                .iter()
                .map(|(k, d, u)| serde_json::json!({ "kind": k, "userId": u, "detail": d }))
                .collect();
            assert_eq!(Value::Array(events), case["events"], "{name}");
        }
    }

    /// An admin switches the account off just as its owner signs in: the change is under way when the
    /// sign-in reads the account, and stored before the sign-in is. No session comes of it.
    #[test]
    fn no_sign_in_of_an_account_switched_off_meanwhile() {
        type SignIn = fn(&std::sync::Mutex<Connection>, &Context) -> Option<Outcome>;
        const PASSWORD: &str = "Right-horse9";
        let ways: [(&str, SignIn); 4] = [
            ("password", |db, ctx| {
                let config = LoginConfig {
                    admin_email: "boss@example.org".into(),
                    admin_emails: Vec::new(),
                    admin_password: None,
                    google_client_id: String::new(),
                };
                let body = serde_json::json!({ "email": "anna@example.org", "password": PASSWORD });
                login(db, ctx, &config, &body).map(|made| made.outcome)
            }),
            ("google", |db, ctx| {
                let config = LoginConfig {
                    admin_email: "boss@example.org".into(),
                    admin_emails: Vec::new(),
                    admin_password: None,
                    google_client_id: String::new(),
                };
                let verify = |_: &str| {
                    let mut claims = serde_json::Map::new();
                    claims.insert("email".into(), "anna@example.org".into());
                    claims.insert("email_verified".into(), true.into());
                    crate::google::Verdict::Valid(claims)
                };
                let body = serde_json::json!({ "idToken": "one" });
                google(db, ctx, &config, &body, &verify).map(|made| made.outcome)
            }),
            ("jellyfin", |db, ctx| {
                let config = JellyfinConfig {
                    base: Some("http://jellyfin.invalid".into()),
                    allow_new: false,
                    admins: false,
                };
                let start = JellyfinStart {
                    base: "http://jellyfin.invalid".into(),
                    username: "anna".into(),
                    password: String::new(),
                    client_type: "web",
                };
                let known = crate::jellyfin::SignIn {
                    user_id: "jf".into(),
                    name: "Anna".into(),
                    is_admin: false,
                    token: "theirs".into(),
                };
                jellyfin_finish(db, ctx, &config, &start, Ok(Some(known)))
            }),
            ("pairing", |db, ctx| {
                let body = serde_json::json!({ "deviceCode": "d" });
                poll(&mut db.lock().unwrap(), ctx, &body)
            }),
        ];
        let secret = Secret::from_value("a secret of the tests");
        let hash = crate::password::pbkdf2_sha512(PASSWORD.as_bytes(), b"5a17", 1000);
        let hash: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        let folder =
            crate::db::test_folder().join(format!("pc-switched-off-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for (name, sign_in) in ways {
            let file = folder.join(format!("{name}.db"));
            let admin = crate::db::for_tests(&file);
            admin
                .execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            admin.execute_batch("PRAGMA journal_mode=WAL").unwrap();
            let ctx = Context {
                secret: &secret,
                now_ms: crate::time::now_ms(),
                ip: "127.0.0.1",
            };
            let later = sequelize_date(ctx.now_ms + 60_000);
            admin
                .execute(
                    "INSERT INTO users (id, email, name, role, isActive, passwordHash, salt, jellyfinUserId, createdAt, updatedAt) \
                     VALUES (1, 'anna@example.org', 'Anna', 'user', 1, ?1, '5a17', 'jf', '', '')",
                    [format!("1000${hash}")],
                )
                .unwrap();
            admin
                .execute(
                    "INSERT INTO device_codes (deviceCode, userId, status, expiresAt, createdAt, updatedAt) VALUES ('d', 1, 'authorized', ?1, '', '')",
                    [later],
                )
                .unwrap();
            let app = crate::db::for_tests(&file);
            app.busy_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            let app = std::sync::Mutex::new(app);

            admin
                .execute_batch("BEGIN IMMEDIATE; UPDATE users SET isActive = 0")
                .unwrap();
            let outcome = std::thread::scope(|s| {
                let waiting = s.spawn(|| sign_in(&app, &ctx));
                std::thread::sleep(std::time::Duration::from_millis(200));
                admin.execute_batch("COMMIT").unwrap();
                waiting.join().unwrap()
            });
            // None: left to Node, which looks for itself.
            let status = outcome.map(|o| o.status.as_u16());
            assert!(
                matches!(status, None | Some(401 | 403)),
                "{name}: {status:?}"
            );
            let sessions: i64 = admin
                .query_row("SELECT COUNT(*) FROM refresh_tokens", [], |r| r.get(0))
                .unwrap();
            assert_eq!(sessions, 0, "{name}");

            // The same account switched on signs in, so it was the switch that kept it out.
            admin.execute("UPDATE users SET isActive = 1", []).unwrap();
            let outcome = sign_in(&app, &ctx).expect(name);
            assert_eq!(outcome.status, StatusCode::OK, "{name}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn uuids_are_version_4() {
        let u = random_uuid();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(u, random_uuid());
    }

    #[test]
    fn odd_ids_are_left_to_node() {
        let secret = Secret::from_value("odd-ids-are-left-to-node-only-a-test-value");
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let now_ms = crate::time::now_ms();
        let t = secret.sign(
            &[("userId", 1.5.into()), ("type", "refresh".into())],
            600,
            now_ms / 1000,
        );
        let ctx = Context {
            secret: &secret,
            now_ms,
            ip: "127.0.0.1",
        };
        assert!(refresh(&mut conn, &ctx, &serde_json::json!({ "refreshToken": t })).is_none());
    }
}
