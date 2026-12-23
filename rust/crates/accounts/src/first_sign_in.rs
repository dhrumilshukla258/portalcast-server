//! The first sign-in with Google or Jellyfin of somebody no admin has let in yet (src/routes/account/auth.ts): the
//! account is made, switched off, and the admins get a letter. With Node behind, Node does this; `auth.rs` gives
//! None for it then. Without Node this is asked next. The texts are Node's.

use crate::accounts_write::PREFERENCES;
use crate::api::error;
use crate::auth::{
    Context, JellyfinConfig, LoginConfig, Outcome, UNCONFIRMED_EMAIL, reply, truthy,
};
use crate::google::Verdict;
use crate::jellyfin::SignIn;
use crate::mail::{Letter, approval_requests};
use crate::time::sequelize_date;
use hyper::StatusCode;
use rusqlite::{Connection, params};
use serde_json::Value;
use std::sync::{Mutex, PoisonError};

/// The answer, and the letters that go out after it.
pub struct Waiting {
    pub outcome: Outcome,
    pub letters: Vec<Letter>,
}

struct New<'a> {
    email: &'a str,
    name: &'a str,
    avatar: Option<&'a str>,
    jellyfin_id: Option<&'a str>,
    jellyfin_token: Option<String>,
}

/// Makes the account, switched off. False: there is one with this address already, which is not touched.
fn add(db: &Mutex<Connection>, ctx: &Context, new: &New<'_>) -> rusqlite::Result<bool> {
    let conn = db.lock().unwrap_or_else(PoisonError::into_inner);
    let rows = conn.execute(
        "INSERT INTO users (email, name, role, isActive, avatarUrl, jellyfinUserId, jellyfinTokenEnc, preferences, createdAt, updatedAt) \
         VALUES (?1, ?2, 'user', 0, ?3, ?4, ?5, ?6, ?7, ?7) ON CONFLICT (email) DO NOTHING",
        params![
            new.email,
            new.name,
            new.avatar,
            new.jellyfin_id,
            new.jellyfin_token,
            PREFERENCES,
            sequelize_date(ctx.now_ms)
        ],
    )?;
    Ok(rows == 1)
}

fn waiting(
    added: rusqlite::Result<bool>,
    message: &str,
    letters: impl FnOnce() -> Vec<Letter>,
) -> Option<Waiting> {
    match added {
        // Somebody else's case: what `auth.rs` could not read of it is an error.
        Ok(false) => None,
        Ok(true) => Some(Waiting {
            outcome: reply(StatusCode::FORBIDDEN, error(message)),
            letters: letters(),
        }),
        Err(error) => {
            crate::log(
                serde_json::json!({ "event": "account_not_made", "error": error.to_string() }),
            );
            None
        }
    }
}

/// POST /api/auth/google, when `auth::google` gave no answer. None: this has none either.
pub fn google(
    db: &Mutex<Connection>,
    ctx: &Context,
    config: &LoginConfig,
    body: &Value,
    verify: &dyn Fn(&str) -> Verdict,
) -> Option<Waiting> {
    let claims = match verify(body.get("idToken")?.as_str()?) {
        Verdict::Valid(claims) => claims,
        // A token this cannot read is none of Google's. One signed with a key that is not known does not come
        // here (`GoogleKeys::for_token`): it may be good.
        Verdict::Invalid | Verdict::Unsure => {
            return Some(Waiting {
                outcome: Outcome {
                    event: Some(("google_token_invalid", None, None)),
                    ..reply(StatusCode::UNAUTHORIZED, error("Invalid Google ID Token"))
                },
                letters: Vec::new(),
            });
        }
    };
    let text = |key: &str| {
        claims
            .get(key)
            .filter(|v| truthy(v))
            .and_then(Value::as_str)
    };
    let raw = text("email")?;
    // As `auth::google`: anybody can name an address that is not confirmed.
    if claims.get("email_verified") != Some(&Value::Bool(true)) {
        return Some(Waiting {
            outcome: reply(StatusCode::FORBIDDEN, error(UNCONFIRMED_EMAIL)),
            letters: Vec::new(),
        });
    }
    let email = raw.to_lowercase();
    let mut admins = config.admin_emails.iter().chain([&config.admin_email]);
    if admins.any(|admin| admin.to_lowercase() == email) {
        return None;
    }
    let name = text("name").unwrap_or_else(|| raw.split('@').next().unwrap_or(""));
    let added = add(
        db,
        ctx,
        &New {
            email: &email,
            name,
            avatar: text("picture"),
            jellyfin_id: None,
            jellyfin_token: None,
        },
    );
    let message = "Access Denied. Your request for access has been submitted. Please wait for administrator approval.";
    waiting(added, message, || {
        approval_requests(&config.admin_email, name, &email)
    })
}

/// POST /api/auth/jellyfin, when `auth::jellyfin_finish` gave no answer to this sign-in of Jellyfin's.
pub fn jellyfin(
    db: &Mutex<Connection>,
    ctx: &Context,
    config: &JellyfinConfig,
    admins: &str,
    known: &SignIn,
) -> Option<Waiting> {
    if config.allow_new || (known.is_admin && config.admins) {
        return None;
    }
    let email = format!("{}@jellyfin.invalid", known.user_id);
    let token = crate::crypto::encrypt(&ctx.secret.encryption_key(), &known.token);
    let added = add(
        db,
        ctx,
        &New {
            email: &email,
            name: &known.name,
            avatar: None,
            jellyfin_id: Some(&known.user_id),
            jellyfin_token: Some(token),
        },
    );
    let message = "Your request for access has been sent. An administrator will let you in.";
    waiting(added, message, || {
        approval_requests(admins, &format!("{} (Jellyfin)", known.name), &email)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::Secret;
    use serde_json::json;

    fn database() -> Mutex<Connection> {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        Mutex::new(conn)
    }

    fn config() -> LoginConfig {
        LoginConfig {
            admin_email: "boss@example.org".into(),
            admin_emails: vec!["Second@example.org".into()],
            admin_password: None,
            google_client_id: String::new(),
        }
    }

    type Row = (String, String, i64, Option<String>);

    fn users(db: &Mutex<Connection>) -> Vec<Row> {
        let conn = db.lock().unwrap();
        let mut all = conn
            .prepare("SELECT email, role, isActive, avatarUrl FROM users ORDER BY id")
            .unwrap();
        let rows = all.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)));
        rows.unwrap().map(Result::unwrap).collect()
    }

    /// The words of Node's own answers are in auth.ts; the recordings only say that it answers.
    #[test]
    fn who_comes_with_google_first_waits_for_an_admin() {
        let secret = Secret::from_value("a secret of the tests");
        let ctx = Context {
            secret: &secret,
            now_ms: crate::time::now_ms(),
            ip: "203.0.113.5",
        };
        let db = database();
        let body = json!({ "idToken": "one" });
        let claims =
            |claims: Value| move |_: &str| Verdict::Valid(claims.as_object().unwrap().clone());
        let mut anna =
            json!({ "email": "Anna@Example.org", "picture": "https://pictures.example/a" });
        let said = google(&db, &ctx, &config(), &body, &claims(anna.clone())).unwrap();
        assert_eq!(said.outcome.status, StatusCode::FORBIDDEN);
        assert!(said.outcome.json.contains("not confirmed") && said.letters.is_empty());
        assert!(users(&db).is_empty());
        anna["email_verified"] = true.into();
        let said = google(&db, &ctx, &config(), &body, &claims(anna.clone())).unwrap();
        assert_eq!(said.outcome.status, StatusCode::FORBIDDEN);
        assert!(said.outcome.json.contains("has been submitted"));
        assert_eq!(said.letters.len(), 1);
        let row = (
            "anna@example.org".to_string(),
            "user".to_string(),
            0,
            Some("https://pictures.example/a".to_string()),
        );
        assert_eq!(users(&db), [row]);

        // `auth::google` knows the account from now on; nothing is made or sent twice.
        assert!(google(&db, &ctx, &config(), &body, &claims(anna)).is_none());
        // An admin is not made to wait, and a token that is none makes no account.
        let boss = json!({ "email": "second@example.org", "email_verified": true });
        assert!(google(&db, &ctx, &config(), &body, &claims(boss)).is_none());
        let bad = google(&db, &ctx, &config(), &body, &|_| Verdict::Unsure).unwrap();
        assert_eq!(bad.outcome.status, StatusCode::UNAUTHORIZED);
        assert!(bad.letters.is_empty() && bad.outcome.event.is_some());
        assert_eq!(users(&db).len(), 1);
    }

    #[test]
    fn who_comes_with_jellyfin_first_waits_for_an_admin() {
        let secret = Secret::from_value("a secret of the tests");
        let ctx = Context {
            secret: &secret,
            now_ms: crate::time::now_ms(),
            ip: "203.0.113.5",
        };
        let db = database();
        let known = SignIn {
            user_id: "0123456789abcdef".into(),
            name: "Anna".into(),
            is_admin: true,
            token: "theirs".into(),
        };
        let mut config = JellyfinConfig {
            base: Some("http://jellyfin.invalid".into()),
            allow_new: false,
            admins: true,
        };
        let admins = "boss@example.org; second@example.org";
        // Those come in at once.
        assert!(jellyfin(&db, &ctx, &config, admins, &known).is_none());
        config.admins = false;
        let said = jellyfin(&db, &ctx, &config, admins, &known).unwrap();
        assert_eq!(said.outcome.status, StatusCode::FORBIDDEN);
        assert!(
            said.outcome
                .json
                .contains("An administrator will let you in")
        );
        assert_eq!(said.letters.len(), 2);
        let row = (
            "0123456789abcdef@jellyfin.invalid".to_string(),
            "user".to_string(),
            0,
            None,
        );
        assert_eq!(users(&db), [row]);
        let stored: String = db
            .lock()
            .unwrap()
            .query_row("SELECT jellyfinTokenEnc FROM users", [], |r| r.get(0))
            .unwrap();
        assert!(!stored.contains("theirs"));
        let opened = crate::crypto::decrypt(&secret.encryption_key(), &stored);
        assert_eq!(opened.as_deref(), Some("theirs"));
        assert!(jellyfin(&db, &ctx, &config, admins, &known).is_none());
    }
}
