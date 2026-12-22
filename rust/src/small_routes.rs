//! Small reads and writes of a signed-in viewer, answered here as Node answers them
//! (rust/tests/cases/small-routes.json is recorded from its routes):
//!
//! | Route | From |
//! |---|---|
//! | GET /api/v2/health/iptv, /api/v2/provider-key | what Node last said (`Facts`, in the answer stamp) |
//! | GET /api/v2/expiry | the provider, through Node (provider_door.rs) |
//! | GET, POST /api/v2/media-info | media_info.rs |
//! | GET, PUT, DELETE /api/user/opensubtitles; PUT, DELETE /api/user/subdl | subtitle_accounts.rs |
//!
//! For callers the route gate let through (route_gate.rs) whose token names a user. Everyone else, and
//! any form not read exactly as hapi reads it, is Node's (Err), always before anything is written.
//!
//! **Node must hear of a write**: it keeps the measured qualities, the users' subtitle keys and their
//! OpenSubtitles sessions in memory, and a new quality moves the version apps keep cards by for a year.
//! `tell_node` says so, `POST /__front/small-changed {mediaInfo: bool, subtitleUsers: [id]}`, until
//! Node answers. Saying it twice does no harm.

use crate::api::object;
use crate::auth::{Outcome, reply};
use crate::catalog_route::decoded;
use crate::js_json::{JsObject, restringify};
use crate::left_to_node::watched;
use crate::media_info;
use crate::provider_door::{Answer, Op, ProviderDoor};
use crate::secret::Secret;
use crate::subtitle_accounts::{
    self as accounts, Account, Internet, Said, ServerKeys, Sites, Step,
};
use bytes::Bytes;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, StatusCode};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::Value;
use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, watch};

/// Why a request is left to Node (left_to_node.rs).
type Left = &'static str;

/// Far more than a login or a key takes; a larger body is Node's.
const MAX_BODY: usize = 64 * 1024;
/// How long a request waits for the connection before it is left to Node.
const TURN: Duration = Duration::from_secs(5);
/// How long an answer waits for Node to hear of the write (viewer_writes.rs has the same).
const NODE_KNOWS: Duration = Duration::from_millis(300);
const CALL_LIMIT: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(1);

/// What Node knows and these routes answer with: `small` in the answer stamp (answerStamp.ts).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The active provider's key for the apps' own settings: a hash, never the address.
    pub provider_key: String,
    /// Since when the portal is what the stamp's `iptv` says, and when it was last looked at.
    pub since: String,
    pub checked_at: Option<String>,
    pub server_keys: ServerKeys,
}

impl Facts {
    /// `{provider, since, checkedAt: text | null, openSubtitles: bool, subdl: bool}`.
    pub fn from_json(value: &Value) -> Option<Facts> {
        let text = |name: &str| value.get(name)?.as_str().map(String::from);
        let flag = |name: &str| value.get(name)?.as_bool();
        Some(Facts {
            provider_key: text("provider")?,
            since: text("since")?,
            checked_at: match value.get("checkedAt")? {
                Value::Null => None,
                at => Some(at.as_str()?.into()),
            },
            server_keys: ServerKeys {
                open_subtitles: flag("openSubtitles")?,
                subdl: flag("subdl")?,
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Asked {
    Health,
    ProviderKey,
    Expiry,
    /// The query as it came.
    MediaInfo(String),
    ReportMediaInfo,
    AccountStatus,
    SetAccount(Account),
    RemoveAccount(Account),
}

impl Asked {
    /// The request, when it is one of these. All but one of the routes ignore a query.
    pub fn read(method: &Method, path: &str, query: Option<&str>) -> Option<Asked> {
        Some(match (method.as_str(), path) {
            ("GET", "/api/v2/health/iptv") => Asked::Health,
            ("GET", "/api/v2/provider-key") => Asked::ProviderKey,
            ("GET", "/api/v2/expiry") => Asked::Expiry,
            ("GET", "/api/v2/media-info") => Asked::MediaInfo(query.unwrap_or("").into()),
            ("POST", "/api/v2/media-info") => Asked::ReportMediaInfo,
            ("GET", "/api/user/opensubtitles") => Asked::AccountStatus,
            ("PUT", "/api/user/opensubtitles") => Asked::SetAccount(Account::OpenSubtitles),
            ("DELETE", "/api/user/opensubtitles") => Asked::RemoveAccount(Account::OpenSubtitles),
            ("PUT", "/api/user/subdl") => Asked::SetAccount(Account::Subdl),
            ("DELETE", "/api/user/subdl") => Asked::RemoveAccount(Account::Subdl),
            _ => return None,
        })
    }

    /// Its name in the counts of left_to_node.rs.
    pub fn route(&self) -> &'static str {
        match self {
            Asked::Health => "portal health",
            Asked::ProviderKey => "provider key",
            Asked::Expiry => "expiry",
            Asked::MediaInfo(_) => "media info",
            Asked::ReportMediaInfo => "media info report",
            Asked::AccountStatus | Asked::SetAccount(_) | Asked::RemoveAccount(_) => {
                "subtitle accounts"
            }
        }
    }

    fn takes_body(&self) -> bool {
        matches!(self, Asked::ReportMediaInfo | Asked::SetAccount(_))
    }

    /// Whether the request comes in a form read here: JSON of a known length, or no body. Asked before
    /// the body is read.
    pub fn is_read_here(&self, headers: &HeaderMap) -> bool {
        // hapi cuts ranges itself.
        let odd = [
            header::RANGE,
            header::TRANSFER_ENCODING,
            header::CONTENT_ENCODING,
        ];
        if odd.iter().any(|name| headers.contains_key(name)) {
            return false;
        }
        let text = |name| {
            headers
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
        };
        if !self.takes_body() {
            return !headers.contains_key(header::CONTENT_LENGTH)
                || text(header::CONTENT_LENGTH) == Some("0");
        }
        let is_json = text(header::CONTENT_TYPE).is_some_and(|given| {
            let kind = given.split(';').next().unwrap_or("");
            kind.trim().eq_ignore_ascii_case("application/json")
        });
        let most = match self {
            Asked::ReportMediaInfo => media_info::MAX_BODY,
            _ => MAX_BODY,
        };
        let length = text(header::CONTENT_LENGTH).and_then(|n| n.parse::<usize>().ok());
        is_json && length.is_some_and(|n| n > 0 && n <= most)
    }
}

/// `String(request.query.ids ?? "")`: given twice it is a list, which JavaScript joins with commas.
fn ids_of(query: &str) -> Option<String> {
    let mut ids = Vec::new();
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decoded(name)? == "ids" {
            ids.push(decoded(value)?);
        }
    }
    Some(ids.join(","))
}

/// The members of a JSON body. None: hapi or JavaScript may read it another way.
fn object_of(body: &[u8]) -> Option<JsObject> {
    let text = std::str::from_utf8(body).ok()?;
    // hapi refuses it anywhere; `restringify` takes no escape that could spell it.
    if text.contains("__proto__") {
        return None;
    }
    JsObject::from_js(&restringify(text)?)
}

// ── telling Node ────────────────────────────────────────────────────────────────

#[derive(Default)]
struct Untold {
    media_info: bool,
    subtitle_users: HashSet<i64>,
    /// How many writes there were.
    ticket: u64,
}

/// The writes Node has not answered for yet.
pub struct Changes {
    untold: Mutex<Untold>,
    changed: Notify,
    told: watch::Sender<u64>,
}

impl Default for Changes {
    fn default() -> Self {
        Changes {
            untold: Mutex::default(),
            changed: Notify::new(),
            told: watch::Sender::new(0),
        }
    }
}

impl Changes {
    fn untold(&self) -> MutexGuard<'_, Untold> {
        self.untold.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes a write, once it is committed; gives the ticket to wait for.
    fn note(&self, note: impl FnOnce(&mut Untold)) -> u64 {
        let mut untold = self.untold();
        note(&mut untold);
        untold.ticket += 1;
        let ticket = untold.ticket;
        drop(untold);
        self.changed.notify_one();
        ticket
    }

    async fn node_knows(&self, ticket: u64, limit: Duration) -> bool {
        let mut told = self.told.subscribe();
        tokio::time::timeout(limit, told.wait_for(|t| *t >= ticket))
            .await
            .is_ok_and(|seen| seen.is_ok())
    }

    /// The message for what Node has not heard, and what it settles.
    fn take(&self) -> Option<(Value, Untold)> {
        let told = *self.told.borrow();
        let mut held = self.untold();
        if told >= held.ticket {
            return None;
        }
        let ticket = held.ticket;
        let empty = Untold {
            ticket,
            ..Untold::default()
        };
        let taken = std::mem::replace(&mut *held, empty);
        let mut users: Vec<i64> = taken.subtitle_users.iter().copied().collect();
        users.sort_unstable();
        let message = serde_json::json!({
            "mediaInfo": taken.media_info,
            "subtitleUsers": users,
        });
        Some((message, taken))
    }

    fn put_back(&self, taken: Untold) {
        let mut held = self.untold();
        held.media_info |= taken.media_info;
        held.subtitle_users.extend(taken.subtitle_users);
    }
}

/// Tells Node of every write, one message at a time; runs as long as the server. `call` sends the
/// message to `POST /__front/small-changed` and is Ok on a 200.
pub async fn tell_node<F, Fut>(changes: Arc<Changes>, call: F)
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut failing = false;
    loop {
        let Some((message, taken)) = changes.take() else {
            changes.changed.notified().await;
            continue;
        };
        let answered = match tokio::time::timeout(CALL_LIMIT, call(message)).await {
            Ok(answered) => answered,
            Err(_) => Err("no answer in time".into()),
        };
        match answered {
            Ok(()) => {
                changes.told.send_replace(taken.ticket);
                if failing {
                    crate::front::log(serde_json::json!({ "event": "small_changes_told" }));
                }
                failing = false;
            }
            Err(error) => {
                changes.put_back(taken);
                if !failing {
                    crate::front::log(
                        serde_json::json!({ "event": "small_changes_not_told", "error": error }),
                    );
                }
                failing = true;
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

// ── the routes ──────────────────────────────────────────────────────────────────

/// What a request is answered with, besides the database.
#[derive(Clone)]
pub struct Ctx {
    pub user: i64,
    pub secret: Secret,
    /// `online` or `offline`, as the answer's X-IPTV says (the stamp).
    pub iptv: String,
    pub facts: Facts,
}

pub struct Small<S = Internet> {
    path: PathBuf,
    /// A connection of its own, one request at a time; waiting for it takes no thread.
    conn: Arc<tokio::sync::Mutex<Option<Connection>>>,
    pub changes: Arc<Changes>,
    sites: S,
}

impl Small {
    pub fn new(path: PathBuf) -> Small {
        Small::with(path, Internet::default())
    }
}

impl<S: Sites> Small<S> {
    fn with(path: PathBuf, sites: S) -> Small<S> {
        Small {
            path,
            conn: Arc::default(),
            changes: Arc::default(),
            sites,
        }
    }

    /// Runs `work` on the connection. It goes on when the app hangs up.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Option<T> + Send + 'static,
    ) -> Result<T, Left> {
        let turn = tokio::time::timeout(TURN, self.conn.clone().lock_owned()).await;
        let mut held = turn.map_err(|_| "busy")?;
        let path = self.path.clone();
        let done = tokio::task::spawn_blocking(move || {
            let (made, reason) = watched(|| {
                if held.is_none() {
                    *held = crate::db::open(&path).ok();
                }
                work((*held).as_mut()?)
            });
            made.ok_or(reason)
        });
        done.await.map_err(|_| "failed")?
    }

    /// Runs `write` in a transaction; when it gives None nothing was written. `note` tells of what it
    /// wrote, when the flag beside its answer says it did.
    async fn write(
        &self,
        write: impl FnOnce(&Connection) -> Option<(Outcome, bool)> + Send + 'static,
        note: impl FnOnce(&mut Untold) + Send + 'static,
    ) -> Result<Outcome, Left> {
        let changes = self.changes.clone();
        let work = move |conn: &mut Connection| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .ok()?;
            let (outcome, changed) = write(&tx)?;
            tx.commit().ok()?;
            Some((outcome, if changed { changes.note(note) } else { 0 }))
        };
        let (outcome, ticket) = self.run(work).await?;
        self.changes.node_knows(ticket, NODE_KNOWS).await;
        Ok(outcome)
    }

    /// Answers one of these requests. `body` is read by then (`Asked::is_read_here`). Err: left to Node,
    /// for this reason, with nothing written and no provider asked.
    pub async fn answer(
        &self,
        asked: Asked,
        body: &Bytes,
        ctx: Ctx,
        door: &impl ProviderDoor,
    ) -> Result<Outcome, Left> {
        let Ctx {
            user,
            secret,
            iptv,
            facts,
        } = ctx;
        let keys = facts.server_keys;
        let ok = |json| Ok(reply(StatusCode::OK, json));
        let forget = move |untold: &mut Untold| {
            untold.subtitle_users.insert(user);
        };
        match asked {
            Asked::Health => ok(object(&[
                ("iptv", Some(iptv.into())),
                ("since", Some(facts.since.into())),
                ("checkedAt", Some(facts.checked_at.into())),
            ])),
            Asked::ProviderKey => ok(object(&[("providerKey", Some(facts.provider_key.into()))])),
            Asked::Expiry => match door.ask_provider(Op::Expiry, serde_json::json!({})).await {
                Answer::Ok(given) => ok(format!("{{\"success\":true,\"expiry\":{}}}", &*given)),
                Answer::Down | Answer::Failed(_) => Ok(reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    object(&[
                        ("success", Some(false.into())),
                        ("error", Some("Failed to retrieve expiry date.".into())),
                    ]),
                )),
            },
            Asked::MediaInfo(query) => {
                let ids = ids_of(&query).ok_or("shape")?;
                self.run(move |conn| media_info::list(conn, &ids)).await
            }
            Asked::ReportMediaInfo => {
                let report = object_of(body).ok_or("shape")?;
                let now = crate::time::now_ms();
                self.write(
                    move |conn| media_info::record(conn, &report, now),
                    |untold| untold.media_info = true,
                )
                .await
            }
            Asked::AccountStatus => {
                self.run(move |conn| accounts::status(conn, user, keys))
                    .await
            }
            Asked::RemoveAccount(account) => {
                let now = crate::time::now_ms();
                self.write(
                    move |conn| accounts::remove(conn, user, account, now),
                    forget,
                )
                .await
            }
            Asked::SetAccount(account) => {
                let given = object_of(body).ok_or("shape")?;
                let wanted = match accounts::read(account, &given).ok_or("shape")? {
                    Ok(wanted) => Arc::new(wanted),
                    Err(refused) => return Ok(refused),
                };
                let (of, with) = (wanted.clone(), secret.clone());
                let step = self
                    .run(move |conn| Some(accounts::question(conn, user, &of, &with, keys)))
                    .await??;
                let ask = match step {
                    Step::Done(outcome) => return Ok(outcome),
                    Step::Ask(ask) => ask,
                };
                let (status, said) = match self.sites.ask(ask).await {
                    Said::Answer(status, said) => (status, said),
                    Said::NotSent => return Err("site"),
                    // The site may have the login already: Node must not send it again.
                    Said::Lost => return wanted.login_failed().ok_or("site"),
                };
                if let Some(refused) = accounts::refusal(&wanted, status, &said) {
                    return Ok(refused);
                }
                // Node follows a redirect to where the key is checked.
                if (300..400).contains(&status) {
                    return Err("site");
                }
                let now = crate::time::now_ms();
                let kept = wanted.clone();
                let write =
                    move |conn: &Connection| accounts::store(conn, user, &kept, &secret, now);
                self.write(write, forget)
                    .await
                    .or_else(|why| wanted.login_failed().ok_or(why))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use crate::provider_door::{AskText, Door};
    use crate::route_gate::{Accounts, Decision, decide};
    use crate::subtitle_accounts::SiteAsk;
    use rusqlite::types::ValueRef;
    use serde_json::json;
    use std::path::Path;

    /// A site that says what the recording's stand-in said, once.
    #[derive(Default)]
    struct Site {
        says: Mutex<Option<Said>>,
        asked: Mutex<Vec<Value>>,
    }

    impl Sites for Arc<Site> {
        async fn ask(&self, ask: SiteAsk) -> Said {
            let mut told = json!({ "method": ask.method.as_str(), "url": ask.url });
            for (name, value) in &ask.headers {
                // Node's client says its own name where none is asked for.
                let name = name.to_ascii_lowercase();
                let is_subdl = ask.url.starts_with("https://api.subdl.com");
                if !(is_subdl && (name == "accept" || name == "user-agent")) {
                    told[name] = value.as_str().into();
                }
            }
            if let Some(body) = ask.body {
                told["body"] = body.into();
            }
            self.asked.lock().unwrap().push(told);
            let says = self.says.lock().unwrap().take();
            says.unwrap_or(Said::NotSent)
        }
    }

    struct Node(Option<String>);

    impl AskText for Node {
        async fn ask_text(
            &self,
            path: &'static str,
            message: Value,
            _: Duration,
        ) -> Result<String, String> {
            assert_eq!(path, "/__front/provider");
            assert_eq!(message, json!({ "op": "expiry", "args": {} }));
            self.0.clone().ok_or_else(|| "nobody asks this".into())
        }
    }

    const SEALED: [&str; 3] = [
        "openSubtitlesPasswordEnc",
        "openSubtitlesApiKeyEnc",
        "subdlApiKeyEnc",
    ];

    /// The recording holds what is encrypted in the clear, after `open:`.
    fn sealed(tables: &Value, key: &[u8; 32]) -> Value {
        let mut tables = tables.clone();
        for row in tables["users"].as_array_mut().unwrap() {
            for name in SEALED {
                if let Some(text) = row[name].as_str().and_then(|t| t.strip_prefix("open:")) {
                    row[name] = crate::crypto::encrypt(key, text).into();
                }
            }
        }
        tables
    }

    fn rows(conn: &Connection, sql: &str, key: &[u8; 32]) -> Value {
        let mut stmt = conn.prepare(sql).unwrap();
        let names: Vec<String> = stmt.column_names().map(|n| n.to_string()).collect();
        let mut rows = stmt.query([]).unwrap();
        let mut out = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let mut fields = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                let value = match row.get_ref(i).unwrap() {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => n.into(),
                    ValueRef::Real(n) if n.fract() == 0.0 => (n as i64).into(),
                    ValueRef::Real(n) => n.into(),
                    ValueRef::Text(t) => std::str::from_utf8(t).unwrap().into(),
                    ValueRef::Blob(_) => panic!("a blob"),
                };
                let open = value
                    .as_str()
                    .filter(|_| SEALED.contains(&name.as_str()))
                    .and_then(|text| crate::crypto::decrypt(key, text));
                let value = open.map_or(value, |text| format!("open:{text}").into());
                fields.insert(name.clone(), value);
            }
            out.push(Value::Object(fields));
        }
        Value::Array(out)
    }

    const USERS: &str = "SELECT id, openSubtitlesUsername, openSubtitlesPasswordEnc, openSubtitlesApiKeyEnc, subdlApiKeyEnc FROM users ORDER BY id";
    const MEDIA: &str = "SELECT profileId, itemType, itemId, width, height, fps, codec FROM media_info ORDER BY profileId, itemType, itemId";

    /// The rows whose `updatedAt` a request moved, by their place.
    fn stamps(conn: &Connection, table: &str) -> Vec<(i64, String)> {
        let sql = format!("SELECT id, updatedAt FROM {table} ORDER BY id");
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// Every request of the recording: the same answer, rows and questions to the sites as Node's.
    #[tokio::test]
    async fn answers_are_nodes() {
        let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let text = std::fs::read_to_string(cases.join("small-routes.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let secret = Secret::from_value(data["sealedWith"].as_str().unwrap());
        let key = secret.encryption_key();
        let folder =
            crate::db::test_folder().join(format!("pc-small-routes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let database = folder.join("database.db");
        let conn = Connection::open(&database).unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        fill(&conn, &sealed(&data["tables"], &key));

        let site = Arc::new(Site::default());
        let small = Arc::new(Small::with(database, site.clone()));
        let heard: Arc<Mutex<Vec<Value>>> = Arc::default();
        let hears = heard.clone();
        tokio::spawn(tell_node(small.changes.clone(), move |message| {
            hears.lock().unwrap().push(message);
            async { Ok(()) }
        }));

        let accounts = Accounts::default();
        let now_s = crate::time::now_ms() / 1000;
        let (mut answered, mut left, mut gated) = (0, 0, 0);
        let (mut users, mut media) = (data["users"].clone(), data["media"].clone());
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let text = |key: &str| case[key].as_str();
            let method: Method = text("method").unwrap().parse().unwrap();
            let url = text("url").unwrap();
            let (path, query) = match url.split_once('?') {
                Some((path, query)) => (path, Some(query)),
                None => (url, None),
            };
            if let Some(active) = case["active"].as_i64() {
                conn.execute("UPDATE config_profiles SET isActive = (id = ?1)", [active])
                    .unwrap();
            }

            if let Some(gone) = case["gone"].as_i64() {
                conn.execute("DELETE FROM users WHERE id = ?1", [gone])
                    .unwrap();
            }

            // The gate first: whoever it stops is Node's to answer.
            let token = case["user"]
                .as_i64()
                .map(|id| secret.sign(&[("userId", id.into())], 3600, now_s));
            let bearer = match text("token") {
                Some(odd) => Some(odd.to_string()),
                None => token.map(|token| format!("Bearer {token}")),
            };
            let access = decide(
                method.as_str(),
                path,
                bearer.as_deref(),
                &secret,
                now_s,
                |id| {
                    // Kept a minute, as Node keeps it.
                    let known = accounts.cached(id, now_s * 1000);
                    known.unwrap_or_else(|| accounts.load(&conn, id, now_s * 1000).unwrap())
                },
            );
            if !matches!(access, Decision::Allowed { .. }) {
                let status = match access {
                    Decision::Unauthorized { .. } => 401,
                    _ => 403,
                };
                assert_eq!(case["status"], status, "{name}: the gate");
                gated += 1;
                continue;
            }

            let asked = Asked::read(&method, path, query).unwrap();
            let body = Bytes::from(text("body").unwrap_or("").to_string());
            let mut headers = HeaderMap::new();
            if case.get("body").is_some() {
                let kind = text("type").unwrap_or("application/json");
                headers.insert(header::CONTENT_TYPE, kind.parse().unwrap());
                headers.insert(header::CONTENT_LENGTH, body.len().into());
            }
            let said = &case["site"]["says"];
            *site.says.lock().unwrap() = said["status"].as_u64().map(|status| {
                let text = said["body"].as_str().unwrap();
                Said::Answer(u16::try_from(status).unwrap(), text.as_bytes().to_vec())
            });
            site.asked.lock().unwrap().clear();
            heard.lock().unwrap().clear();
            // A write is told by its time, in ms: not the one of the case before.
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let before = (stamps(&conn, "users"), stamps(&conn, "media_info"));
            let ctx = Ctx {
                user: case["user"].as_i64().unwrap(),
                secret: secret.clone(),
                iptv: text("iptv").unwrap().into(),
                facts: Facts::from_json(&case["small"]).unwrap(),
            };
            let door = Door(Node(case["door"].as_str().map(String::from)));
            let got = if asked.is_read_here(&headers) {
                small.answer(asked, &body, ctx, &door).await
            } else {
                Err("shape")
            };
            let outcome = match got {
                Ok(outcome) => outcome,
                Err(why) => {
                    assert_eq!(case["left"], why, "{name}");
                    assert!(heard.lock().unwrap().is_empty(), "{name}");
                    left += 1;
                    // On from Node's rows.
                    if case.get("users").is_some() || case.get("media").is_some() {
                        panic!("{name}: a request left to Node may not write in this recording");
                    }
                    continue;
                }
            };
            assert!(case.get("left").is_none(), "{name}: answered");
            answered += 1;
            assert_eq!(case["status"], outcome.status.as_u16(), "{name}");
            assert_eq!(outcome.json, text("answer").unwrap(), "{name}");
            let asked = Value::Array(site.asked.lock().unwrap().clone());
            let want = case["site"].get("asked").cloned();
            assert_eq!(asked, want.unwrap_or(json!([])), "{name}: the site");

            // The rows, and whether they were written at all.
            if let Some(now) = case.get("users") {
                users = now.clone();
            }
            if let Some(now) = case.get("media") {
                media = now.clone();
            }
            assert_eq!(rows(&conn, USERS, &key), users, "{name}");
            assert_eq!(rows(&conn, MEDIA, &key), media, "{name}");
            let moved = |before: &[(i64, String)], table| -> Vec<i64> {
                let after = stamps(&conn, table);
                after
                    .iter()
                    .filter(|row| !before.contains(row))
                    .map(|(id, _)| *id)
                    .collect()
            };
            assert_eq!(
                json!(moved(&before.0, "users")),
                case["movedUsers"],
                "{name}"
            );
            let new_media = moved(&before.1, "media_info");
            assert_eq!(json!(new_media.len()), case["movedMedia"], "{name}");

            let told = heard.lock().unwrap().clone();
            let of = &case["forgets"];
            let want = match (new_media.is_empty(), of.is_null()) {
                (true, true) => vec![],
                (is_media, _) => vec![json!({
                    "mediaInfo": !is_media,
                    "subtitleUsers": if of.is_null() { json!([]) } else { json!([of]) },
                })],
            };
            assert_eq!(told, want, "{name}: Node is told");
        }
        drop(conn);
        *small.conn.lock().await = None;
        let _ = std::fs::remove_dir_all(&folder);
        assert!(
            answered >= 100 && left >= 15 && gated >= 10,
            "{answered} answered, {left} left, {gated} stopped by the gate"
        );
    }

    /// The site gets a login once: what is lost after that is a failed login, not Node's to try again.
    #[tokio::test]
    async fn a_login_is_never_left_to_node_once_it_is_sent() {
        let folder =
            crate::db::test_folder().join(format!("pc-small-login-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let database = folder.join("database.db");
        let conn = Connection::open(&database).unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        fill(&conn, &json!({ "users": [{ "id": 1 }] }));
        // Nothing can be kept.
        conn.execute_batch(
            "CREATE TRIGGER full BEFORE UPDATE ON users BEGIN SELECT RAISE(ABORT, 'full'); END",
        )
        .unwrap();
        let site = Arc::new(Site::default());
        let small = Small::with(database, site.clone());
        let own = "own-key-".repeat(3);
        let login = json!({ "username": "nils", "password": "pass word", "apiKey": own });
        let key = json!({ "apiKey": own });
        let taken = || Said::Answer(200, br#"{"token":"yes"}"#.to_vec());
        let moved = || Said::Answer(302, Vec::new());
        for (body, says, failed) in [
            (&login, Said::Lost, None),
            (&login, taken(), None),
            (&login, moved(), None),
            (&login, Said::NotSent, Some("site")),
            (&key, Said::Lost, Some("site")),
            (&key, moved(), Some("site")),
            (&key, taken(), Some("odd_value")),
        ] {
            *site.says.lock().unwrap() = Some(says);
            let ctx = Ctx {
                user: 1,
                secret: Secret::from_value("the secret of this test"),
                iptv: "online".into(),
                facts: Facts::default(),
            };
            let body = Bytes::from(body.to_string());
            let asked = Asked::SetAccount(Account::OpenSubtitles);
            match small.answer(asked, &body, ctx, &Door(Node(None))).await {
                Err(why) => assert_eq!(Some(why), failed),
                Ok(outcome) => {
                    assert_eq!(failed, None);
                    assert_eq!(outcome.status, StatusCode::BAD_REQUEST);
                    assert!(outcome.json.contains("OpenSubtitles login failed"));
                }
            }
        }
        assert!(small.changes.take().is_none());
        drop(conn);
        *small.conn.lock().await = None;
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn repeated_ids_are_one_list() {
        assert_eq!(
            ids_of("ids=movie%3A1&x=2&ids=a+b").as_deref(),
            Some("movie:1,a b")
        );
        assert_eq!(ids_of("").as_deref(), Some(""));
        assert_eq!(ids_of("ids=%E9"), None);
    }

    #[test]
    fn what_node_did_not_hear_is_said_again() {
        let changes = Changes::default();
        assert!(changes.take().is_none());
        assert_eq!(changes.note(|untold| untold.media_info = true), 1);
        let (message, taken) = changes.take().unwrap();
        assert_eq!(message, json!({ "mediaInfo": true, "subtitleUsers": [] }));
        changes.note(|untold| {
            untold.subtitle_users.insert(7);
        });
        changes.put_back(taken);
        let (message, taken) = changes.take().unwrap();
        assert_eq!(message, json!({ "mediaInfo": true, "subtitleUsers": [7] }));
        assert_eq!(taken.ticket, 2);
        changes.told.send_replace(taken.ticket);
        assert!(changes.take().is_none());
    }
}
