//! Sign-in routes answered here: POST /api/auth/refresh and /api/auth/logout, as
//! src/routes/account/auth.ts and services/RefreshTokens.ts do them
//! (rust/tests/cases/auth-refresh.json is recorded from them).
//!
//! Refresh tokens are recorded by SHA-256 in `refresh_tokens`. A refresh accepts a token only
//! if its record exists and is not revoked, then rotates it: the old record is revoked, a new
//! token in the same family keeps the same final expiry. A revoked token presented again
//! revokes its whole family (stolen). Tokens from before records existed (no `jti`) are
//! accepted until they expire and get a family on first use. Sign-out revokes the family.
//!
//! Anything these do not handle exactly as Node does (a user id that is not a whole number, a
//! token whose expiry is not a whole number) is left to Node (`None`).

use crate::api::{error, object};
use crate::route_gate::js_truthy;
use crate::secret::Secret;
use crate::time::sequelize_date;
use hyper::StatusCode;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// What the request needs from the server around it.
pub struct Context<'a> {
    pub secret: &'a Secret,
    pub now_ms: u64,
    /// The client's address, as clientIp() gives it.
    pub ip: &'a str,
}

/// A security event to record: kind, detail, user.
pub type Event = (&'static str, Option<String>, Option<i64>);

#[derive(Debug)]
pub struct Outcome {
    pub status: StatusCode,
    pub json: String,
    pub event: Option<Event>,
}

fn reply(status: StatusCode, json: String) -> Outcome {
    Outcome {
        status,
        json,
        event: None,
    }
}

fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// crypto.randomUUID(): a version 4 UUID.
pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    // The OS random source does not fail in practice; a zero UUID would only collide in a family name.
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// `!!value` for a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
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
    let now = sequelize_date(ctx.now_ms);
    let run = |conn: &mut Connection| -> rusqlite::Result<Outcome> {
        let tx = conn.transaction()?;
        let hash = token_hash(token);
        let row: Option<(String, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT family, revokedAt, revokedReason FROM refresh_tokens WHERE tokenHash = ?1",
                [&hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let family = match row {
            Some((family, Some(_), reason)) => {
                // A token already rotated away or revoked, presented again: the family is compromised.
                tx.execute(
                    "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = 'reuse detected', updatedAt = ?1 WHERE family = ?2 AND revokedAt IS NULL",
                    params![now, family],
                )?;
                tx.commit()?;
                let reuse = matches!(reason.as_deref(), Some("reuse detected" | "rotated"));
                return Ok(failed(
                    if reuse { "reuse" } else { "revoked" },
                    Some(user_id),
                ));
            }
            Some((family, None, _)) => {
                tx.execute(
                    "UPDATE refresh_tokens SET revokedAt = ?1, revokedReason = 'rotated', lastUsedAt = ?1, updatedAt = ?1 WHERE tokenHash = ?2",
                    params![now, hash],
                )?;
                family
            }
            None if decoded.get("jti").is_none_or(|j| !truthy(j)) => {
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
        // Same final expiry as the sign-in it belongs to (no sliding renewal).
        let remaining = ((expires_ms - ctx.now_ms) / 1000).max(60);
        let mut fields = vec![
            ("userId", user_value.clone()),
            ("type", Value::from("refresh")),
        ];
        if let Some(c) = &client_type {
            fields.push(("clientType", c.as_str().into()));
        }
        fields.push(("jti", random_uuid().into()));
        fields.push(("fam", family.as_str().into()));
        let next = ctx.secret.sign(&fields, remaining, now_s);
        tx.execute(
            "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, ip, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![token_hash(&next), user_id, family, client_type, sequelize_date(expires_ms), ctx.ip, now],
        )?;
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
                crate::front::log(
                    serde_json::json!({ "event": "sessions_revoked", "userId": user_id, "count": n, "reason": "account disabled" }),
                );
            }
            return Ok(reply(
                StatusCode::UNAUTHORIZED,
                error("User is disabled or does not exist"),
            ));
        };
        let _ = active;
        tx.commit()?;
        let access = ctx.secret.sign(
            &[
                ("userId", json_of(id)),
                ("email", json_of(email)),
                ("role", json_of(role)),
            ],
            3600,
            now_s,
        );
        Ok(reply(
            StatusCode::OK,
            object(&[
                ("accessToken", Some(access.into())),
                ("refreshToken", Some(next.into())),
            ]),
        ))
    };
    Some(run(conn).unwrap_or_else(|e| {
        crate::front::log(serde_json::json!({ "event": "refresh_failed", "error": e.to_string() }));
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            error("Internal Server Error"),
        )
    }))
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
            crate::front::log(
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
        if let Some(Value::String(fam)) = payload.get_mut("fam")
            && !(fam.len() == 4 && fam.starts_with("fam"))
        {
            *fam = "new".into();
        }
        serde_json::json!({ "signed": signed, "keys": keys, "payload": payload, "jti": jti, "expiresIn": exp - now_s as i64 })
    }

    /// Every case in rust/tests/cases/auth-refresh.json (Node's own outcomes, gen-auth-refresh.ts).
    #[test]
    fn refresh_and_logout_match_node() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("auth-refresh.json")).unwrap())
                .unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let ip = data["ip"].as_str().unwrap();
        let row_ip = data["rowIp"].as_str().unwrap();
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let mut conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../schema/schema.sql"))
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
                conn.execute(
                    "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, revokedAt, revokedReason, ip, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                    params![token_hash(&token(r["token"].as_str().unwrap())), r["userId"].as_i64(), r["family"].as_str(), r["clientType"].as_str(), exp, reason.map(|_| at.clone()), reason, row_ip, at],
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
                        normalize_token(t, &secret, now_s)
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
                    let when = |d: Option<String>| d.map(|d| if d == at { "before" } else { "now" });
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
        conn.execute_batch(include_str!("../schema/schema.sql"))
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
