//! The server without Node (`PORTALCAST_ALONE=1`, off unless set). Nothing is left to anybody then:
//!
//! - every area is this program's, whatever its own switch says (`is_rust`); what cannot be so ends the start with
//!   a line that says why (`may_start`), for a half of a server that looks whole would be worse;
//! - what Node says of itself in its answer stamp (src/infra/answerStamp.ts) is made here (`Alone::renew`), every
//!   few seconds and before anything that would have waited for Node's answer goes on;
//! - what was said to Node (`/__front/...`) is answered here (`Alone::answer`);
//! - what an area here could not answer gets an error that says whose fault it is (`answer_to`): with Node it would
//!   have been asked next;
//! - a route Node had and nobody has here (`LEFT_OUT`) gets 501. It is counted in the `routes` line and named once in
//!   the log (`Alone::missing`). Any other path is not there: 404, by which the apps know an older server;
//! - what Node did by the clock and no job does: the daily clean-up (`clean_up`).

use crate::admin_desk::FiguresHere;
use crate::answer_version::Input;
use crate::api::{Stamp, Stamps};
use crate::catalog_keeper::Keeper;
use crate::live_connection::LiveConnection;
use crate::local_time::Zone;
use crate::online_lists::OnlineLists;
use crate::profile_secrets::{open, stored_config};
use crate::provider_side::{Now, Side};
use crate::security::Security;
use crate::settings::{Settings, js_string};
use crate::time::now_ms;
use crate::upstream::host_key;
use http_body_util::BodyExt;
use hyper::{Method, StatusCode};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Another profile is active, or the active one was changed.
const PROFILE_CHANGED: &str = "/__front/profile-changed";
/// How often the stamp is made again without being asked for: the portal's health, the day, the catalog's version.
const LOOK: Duration = Duration::from_secs(2);
/// How long until a provider that could not be taken is tried again (serverManager.ts tellFrontDoor).
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// Kinds of requests that are named in the log.
const NAMED: usize = 200;
/// The clean-up waits for the start's own work, comes once a day, and an hour after one that failed.
const CLEAN_AFTER: Duration = Duration::from_secs(10);
const CLEAN_EVERY: Duration = Duration::from_secs(24 * 3600);
const CLEAN_AGAIN: Duration = Duration::from_secs(3600);

/// What Node answered and nobody does here; no released app asks for any of it. A `/` at the end: all below it.
const LEFT_OUT: [&str; 17] = [
    "/api/user/avatar",
    "/api/admin/content-meta/",
    "/api/v2/channel-link",
    "/api/v2/debug/",
    "/api/v2/refresh-epg",
    "/api/v2/catchup-scan",
    "/api/v2/get-token",
    "/api/v2/clear-tokens",
    "/api/v2/warm-xtream-vod",
    "/api/v2/warm-xtream-series",
    "/api/v2/cleanup-genres",
    "/api/v2/clear-xtream-cache",
    "/api/v2/clear-content-cache",
    "/api/v2/reset-movies",
    "/portal/proxy",
    "/uploads/",
    "/contentmanager",
];

/// The OpenSubtitles key an official build has, given to the build as it is to Node's (src/content/builtInKeys.ts).
/// Empty: none. Never logged.
pub fn subtitle_key() -> &'static str {
    option_env!("PORTALCAST_OPENSUBTITLES_KEY").unwrap_or_default()
}
pub use portalcast_base::rust_switch::{is_on, is_rust};

/// Whether the catalog's packed copy is kept, which Home, Discover and the "All" lists are answered from: the setting
/// `catalogSnapshot`, and always without Node, whose other way is gone.
pub fn keeps_catalog(settings: &Settings) -> bool {
    is_on() || settings.flag("catalogSnapshot")
}

/// Err: why there is no start without Node here.
pub fn may_start() -> Result<(), String> {
    let set = |name: &str| std::env::var(name).is_ok_and(|value| !value.trim().is_empty());
    if set("RUST_LEAVE") {
        return Err("RUST_LEAVE leaves areas to Node, and PORTALCAST_ALONE=1 starts none: take one of them out".into());
    }
    // An outbound proxy that cannot be used must not become a direct connection.
    crate::outbound_way::at_start()?;
    Zone::system().map(|_| ())
}

/// What it is made of. The rest comes with `set`.
pub struct Parts {
    pub database: PathBuf,
    pub key: [u8; 32],
    pub security: Arc<Security>,
    pub stamps: Arc<Stamps>,
    pub side: Arc<Side>,
    /// start_up.rs `Started::defaults`: what a profile that leaves something out has.
    pub defaults: Value,
    /// Woken when a setting was saved: the gates read them again.
    pub settings_changed: Arc<Notify>,
}

/// What is started later than this.
pub struct Later {
    pub figures: Arc<FiguresHere>,
    pub keeper: Option<Keeper>,
    pub online: Arc<OnlineLists>,
    pub live: Arc<LiveConnection>,
}

pub struct Alone {
    parts: Parts,
    zone: Zone,
    later: OnceLock<Later>,
    db: Mutex<Option<Connection>>,
    named: Mutex<HashSet<String>>,
    started: Instant,
    /// The active profile's kind, for /api/health.
    kind: Mutex<String>,
    /// One stamp after the other: an older one never replaces a newer.
    turn: tokio::sync::Mutex<()>,
}

/// The active profile, as the stamp needs it.
#[derive(Default)]
struct Profile {
    id: Option<i64>,
    slot: Option<u64>,
    /// With what it leaves out filled in. It holds the account: never logged.
    config: Map<String, Value>,
    words: Value,
}

impl Alone {
    pub fn new(parts: Parts) -> Result<Arc<Alone>, String> {
        Ok(Arc::new(Alone {
            parts,
            zone: Zone::system()?,
            later: OnceLock::new(),
            db: Mutex::default(),
            named: Mutex::default(),
            started: Instant::now(),
            kind: Mutex::new("stalker".into()),
            turn: tokio::sync::Mutex::default(),
        }))
    }

    pub fn set(&self, later: Later) {
        let _ = self.later.set(later);
    }

    /// Takes the active profile's provider. When none can be made of it, it is tried again; an admin's own change,
    /// which takes it too (admin_profiles.rs), ends that.
    pub async fn take_provider(self: &Arc<Self>) {
        if self.is_taken().await {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(TRY_AGAIN).await;
                if me.parts.side.now() != Now::Nobody || me.is_taken().await {
                    return;
                }
            }
        });
    }

    async fn is_taken(&self) -> bool {
        let (side, defaults) = (&self.parts.side, self.parts.defaults.clone());
        side.switch(false, defaults, true).await.is_ok()
    }

    /// The stamp again and again, for as long as the server runs.
    pub async fn keep(self: Arc<Self>) {
        loop {
            self.renew().await;
            tokio::time::sleep(LOOK).await;
        }
    }

    /// What Node would have sent, as things are now. One that cannot be made leaves the last one.
    pub async fn renew(self: &Arc<Self>) {
        let _turn = self.turn.lock().await;
        let me = self.clone();
        let read = tokio::task::spawn_blocking(move || me.read()).await;
        let profile = match read {
            Ok(Ok(profile)) => profile,
            failed => {
                let why = match failed {
                    Ok(Err(error)) => error.to_string(),
                    _ => "the work broke off".into(),
                };
                crate::front::log(json!({ "event": "stamp_not_made", "error": why }));
                return;
            }
        };
        *self.kind.lock().unwrap_or_else(PoisonError::into_inner) = kind_of(&profile.config);
        if let Some(stamp) = Stamp::from_json(&self.stamp(&profile)) {
            self.parts.stamps.set(stamp);
        }
    }

    fn read(&self) -> rusqlite::Result<Profile> {
        self.on_database(|c| self.profile_in(c))
    }

    fn on_database<T>(
        &self,
        work: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let mut held = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        let c = match held.take() {
            Some(c) => c,
            None => crate::db::open(&self.parts.database)?,
        };
        let done = work(&c)?;
        // Not after an error: it is opened anew then.
        *held = Some(c);
        Ok(done)
    }

    /// The other open pages of whoever saved preferences hear of it, with what is stored now (viewerSync.ts).
    async fn tell_preferences(self: &Arc<Self>, message: &Value) {
        let saved = message["preferences"].as_array().into_iter().flatten();
        let saved: Vec<i64> = saved.filter_map(Value::as_i64).collect();
        let live = self.later.get().map(|later| later.live.clone());
        let Some(live) = live.filter(|_| !saved.is_empty()) else {
            return;
        };
        let me = self.clone();
        let read = tokio::task::spawn_blocking(move || {
            me.on_database(|c| {
                let sql = "SELECT preferences FROM users WHERE id = ?1";
                let mut statement = c.prepare_cached(sql)?;
                let mut all = Vec::with_capacity(saved.len());
                for id in saved {
                    let row = statement.query_row([id], |r| r.get::<_, Option<String>>(0));
                    let text = row.optional()?.flatten();
                    all.push((id, text.unwrap_or_else(|| "null".into())));
                }
                Ok(all)
            })
        });
        let Ok(Ok(all)) = read.await else {
            // They read them again when they are looked at.
            return;
        };
        for (id, text) in all {
            // As it is stored: numbers and the order of the members stay.
            let message = format!(
                r#"{{"room":"user:{id}","event":"preferences_changed","data":{{"preferences":{text}}}}}"#
            );
            live.push(message.as_bytes());
        }
    }

    fn profile_in(&self, c: &Connection) -> rusqlite::Result<Profile> {
        let mut config = self.parts.defaults.as_object().cloned();
        let config = config.get_or_insert_default();
        let sql = "SELECT id, config FROM config_profiles WHERE isActive = 1 LIMIT 1";
        let row = c.prepare_cached(sql)?.query_row([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        });
        let Some((id, stored)) = row.optional()? else {
            return Ok(Profile {
                config: std::mem::take(config),
                ..Profile::default()
            });
        };
        let own = stored.as_deref().and_then(stored_config);
        let own = own.map(|own| open(&own, &self.parts.key).to_json());
        let own = own.and_then(|own| serde_json::from_str::<Map<String, Value>>(&own).ok());
        config.extend(own.unwrap_or_default());
        let sql = "SELECT value FROM system_config WHERE key = 'profile_id_slots'";
        let slots = c
            .prepare_cached(sql)?
            .query_row([], |r| r.get::<_, Option<String>>(0));
        let slots = slots.optional()?.flatten();
        let slots: Value = slots
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let words = crate::title_words::read(c, id)?.map(|words| words.json());
        let words = words.and_then(|words| serde_json::from_str::<Value>(&words).ok());
        Ok(Profile {
            id: Some(id),
            slot: slots[id.to_string()].as_u64(),
            config: std::mem::take(config),
            words: words.filter(has_words).unwrap_or_default(),
        })
    }

    /// answerStamp.ts currentAnswerStamp.
    fn stamp(&self, profile: &Profile) -> Value {
        let config = &profile.config;
        let text = |name: &str| config.get(name).filter(|v| !v.is_null()).map(js_string);
        let or_empty = |name: &str| text(name).unwrap_or_default();
        let kind = kind_of(config);
        let is_playlist = kind == "m3u";
        let is_https = matches!(text("https").as_deref(), Some("true"));
        let scheme = if is_https { "https" } else { "http" };
        let (host, port) = (or_empty("hostname"), or_empty("port"));
        let base = format!("{scheme}://{host}:{port}");
        let playlist = or_empty("m3uUrl");
        let provider = place(if is_playlist { &playlist } else { &base });
        let guide = is_playlist.then(|| place(&or_empty("xmltvUrl")));
        // config/server.ts providerKey.
        let named = if is_playlist {
            playlist.clone()
        } else {
            let host = if host.is_empty() {
                "default_host"
            } else {
                &host
            };
            format!("{host}:{port}")
        };
        let hash: String = Sha256::digest(named.as_bytes())
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect();

        let settings = self.parts.security.settings();
        let later = self.later.get();
        let health = later.map(|later| later.figures.health());
        let health = health.unwrap_or_else(
            || json!({ "iptv": "offline", "since": crate::time::iso(now_ms()), "checkedAt": null }),
        );
        let keeper = later.and_then(|later| later.keeper.as_ref());
        let version = keeper.and_then(Keeper::version);
        let home = version.as_ref().map(|version| format!("{version}.0"));
        let (trending, charts) = later.map_or_else(
            || ("0".to_string(), "0".to_string()),
            |later| (later.online.trending_stamp(), later.online.charts_stamp()),
        );
        let now = i64::try_from(now_ms() / 1000).unwrap_or(0);
        let day = (now + self.zone.offset(now)).div_euclid(24 * 3600);
        json!({
            "iptv": health["iptv"],
            "catalogVersion": version,
            // Only that there is one: with `homeParts` it is counted here (home_version.rs).
            "homeVersion": home,
            "viewers": null,
            "isPortal": kind == "stalker",
            "channelGroups": config.get("groups").filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([])),
            "titleWords": profile.words,
            // Until title_side.rs has read them.
            "channelLogos": {},
            "liveChannels": [],
            "homeParts": {
                "profile": profile.id, "generation": 0, "load": 0, "own": {}, "watched": 0, "hidden": 0,
                "catalogGen": "0", "rest": format!("{day}.{trending}.{charts}"),
            },
            "upstream": {
                "base": base, "provider": provider, "guide": guide.flatten(), "direct": true, "slot": profile.slot,
            },
            "contextPath": or_empty("contextPath"),
            "small": {
                "provider": format!("{kind}_{hash}"),
                "since": health["since"], "checkedAt": health["checkedAt"],
                "openSubtitles": !(settings.text("openSubtitlesKey").is_empty() && subtitle_key().is_empty()),
                "subdl": !settings.text("subdlKey").is_empty(),
            },
        })
    }

    /// The version of the lists moves for what the change log does not show, before the stamp says it: an app keeps
    /// what it has of the old one.
    async fn note(self: &Arc<Self>, path: &str, message: &Value) {
        let later = self.later.get();
        let Some(keeper) = later.and_then(|later| later.keeper.as_ref()) else {
            return;
        };
        let mut profile = 0;
        if path == PROFILE_CHANGED {
            let me = self.clone();
            let read = tokio::task::spawn_blocking(move || me.read()).await;
            profile = read
                .ok()
                .and_then(Result::ok)
                .and_then(|p| p.id)
                .unwrap_or(0);
        }
        if let Some(input) = input_of(path, message, profile) {
            keeper.note(input);
        }
    }

    /// What Node answered to a `/__front/...` call. What told it of a change is answered once the stamp has it.
    pub async fn answer(self: &Arc<Self>, path: &str, message: &Value) -> Result<Value, String> {
        if path == "/__front/setting-saved" {
            self.parts.settings_changed.notify_one();
        }
        match path {
            "/__front/setting-saved"
            | "/__front/overrides-changed"
            | "/__front/small-changed"
            | PROFILE_CHANGED
            | "/__front/titles-changed"
            | "/__front/lists-changed"
            | "/__front/home-stamps" => {
                self.note(path, message).await;
                self.renew().await;
                Ok(json!({ "ok": true }))
            }
            "/__front/viewer-changed" => {
                self.tell_preferences(message).await;
                Ok(json!({ "ok": true }))
            }
            // Nobody else holds anything of these.
            "/__front/viewer-ended" | "/__front/stream-events" | "/__front/outbound" => {
                Ok(json!({ "ok": true }))
            }
            // The leagues are fetched here; the two jobs after an index are put in the queue here too.
            "/__front/sports-wanted" | "/__front/imdb-built" => Ok(json!({ "ok": true })),
            "/__front/date" => {
                let at = message["at"].as_f64().ok_or("not a time")?;
                Ok(self.date_text(at as i64).into())
            }
            "/__front/jobs-list" => Ok(json!({ "items": [] })),
            "/__front/jobs-poster" => Ok(json!({ "result": "missing" })),
            _ => Err("there is no Node".into()),
        }
    }

    /// `new Date(at).toLocaleString()`, as the apps have always got it (providers/rust.ts dateText).
    fn date_text(&self, at: i64) -> String {
        let t = self.zone.fields(at);
        let half = if t.hour < 12 { "AM" } else { "PM" };
        let hour = (t.hour + 11) % 12 + 1;
        format!(
            "{}/{}/{}, {hour}:{:02}:{:02} {half}",
            t.month, t.day, t.year, t.minute, t.second
        )
    }

    /// /api/health: nothing about the setup for those who are not signed in.
    pub fn health(&self, is_signed_in: bool) -> String {
        if !is_signed_in {
            return r#"{"status":"ok"}"#.into();
        }
        let kind = self.kind.lock().unwrap_or_else(PoisonError::into_inner);
        let seconds = self.started.elapsed().as_secs();
        format!(
            r#"{{"status":"ok","uptimeSeconds":{seconds},"provider":{}}}"#,
            json!(*kind)
        )
    }

    /// Says once for each kind of request that nobody answers it.
    pub fn missing(&self, method: &str, path: &str) {
        let kind = format!("{method} {}", without_ids(path));
        let mut named = self.named.lock().unwrap_or_else(PoisonError::into_inner);
        if named.len() < NAMED && named.insert(kind.clone()) {
            crate::front::log(json!({ "event": "nobody_answers", "request": kind }));
        }
    }
}

/// What a message to Node says about the version (src/infra/answerVersion.ts `bumpAnswerInputs`, profileCalls.ts); a
/// changed override is noted where it is written.
fn input_of(path: &str, message: &Value, profile: i64) -> Option<Input> {
    match path {
        "/__front/setting-saved" => Some(Input::Setting),
        "/__front/small-changed" if message["mediaInfo"] == true => Some(Input::MediaInfo),
        PROFILE_CHANGED => Some(Input::Profile(profile)),
        _ => None,
    }
}

/// What a request gets that an area here could not answer (`why`: left_to_node.rs), or that no area takes.
pub fn answer_to(why: Option<&str>, method: &Method, path: &str) -> (StatusCode, &'static str) {
    let Some(why) = why else {
        return if is_left_out(path) {
            let message = "This server runs without Node, and cannot answer this";
            (StatusCode::NOT_IMPLEMENTED, message)
        } else if *method == Method::POST && path.starts_with("/api/auth/") {
            // Its route would have taken it in the usual form.
            (StatusCode::BAD_REQUEST, "Send JSON")
        } else {
            (StatusCode::NOT_FOUND, "Not Found")
        };
    };
    match why {
        // The request itself.
        "shape" | "headers" | "range" | "odd_header" | "odd_id" | "sealed" | "download"
        | "token" | "path" | "large" => (StatusCode::BAD_REQUEST, "Bad Request"),
        // It passes: the copies are being made, or somebody else has the database.
        "busy" | "database" | "memory" | "no_stamp" | "no_secret" | "no_profile" | "not_ready"
        | "index_missing" | "online_expired" | "list_changed" | "provider_changed" => (
            StatusCode::SERVICE_UNAVAILABLE,
            "The server is not ready for this yet. Please try again in a moment.",
        ),
        // The provider, or whoever else was asked.
        "tls" | "http" | "address" | "account" | "encoding" | "length" | "status" | "line"
        | "segment" | "json" | "number" | "times" | "command" | "referer" | "provider"
        | "portal" | "site" | "proxy" | "odd_host" | "odd_channel" | "odd_answer" => {
            (StatusCode::BAD_GATEWAY, "The source gave no usable answer")
        }
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"),
    }
}

fn is_left_out(path: &str) -> bool {
    let is_it = |route: &str| {
        if route.ends_with('/') {
            path.starts_with(route)
        } else {
            path == route
        }
    };
    LEFT_OUT.into_iter().any(is_it)
}

/// The daily clean-up of the database, by the rules of cleanup.rs; Node asked for it at its start and each day.
pub async fn clean_up(database: PathBuf) {
    let mut wait = CLEAN_AFTER;
    loop {
        tokio::time::sleep(wait).await;
        let database = database.clone();
        let work = tokio::task::spawn_blocking(move || {
            crate::cleanup::answer("/cleanup/daily", &json!({}), &database)
        });
        let done = match work.await {
            Ok(Some(done)) => done,
            Ok(None) => Err("no such clean-up".into()),
            Err(error) => Err(error.to_string()),
        };
        wait = match done {
            Ok(summary) => {
                crate::front::log(json!({ "event": "cleaned_up", "summary": summary }));
                CLEAN_EVERY
            }
            Err(error) => {
                crate::front::log(json!({ "event": "clean_up_failed", "error": error }));
                CLEAN_AGAIN
            }
        };
    }
}

/// The lines of requests, which Node wrote to its log.
pub async fn print_requests(lines: Arc<crate::access_log::AccessLog>) {
    let mut lines = lines.follow();
    while let Some(Ok(frame)) = lines.frame().await {
        if let Ok(line) = frame.into_data() {
            let line = String::from_utf8_lossy(&line);
            crate::front::log(json!({ "event": "request", "line": line.trim_end() }));
        }
    }
}

/// `providerType`; a profile that does not say it is a portal's.
fn kind_of(config: &Map<String, Value>) -> String {
    let kind = config.get("providerType").and_then(Value::as_str);
    kind.filter(|kind| !kind.is_empty())
        .unwrap_or("stalker")
        .into()
}

/// What a route that is opened with a stream link alone says to one that is none, or that nobody made
/// (rust/tests/cases/refusals.json).
pub struct Refusal {
    pub status: u16,
    pub message: &'static str,
    /// As `{"error": message}`; else as a plain text.
    pub is_json: bool,
    /// It goes into the security log, when there was a link at all.
    pub is_noted: bool,
}

pub fn refusal_of(path: &str) -> Option<Refusal> {
    let of = |status, message, is_json, is_noted| {
        Some(Refusal {
            status,
            message,
            is_json,
            is_noted,
        })
    };
    let expired = "Invalid or expired link";
    match path {
        "/api/proxy" | "/api/proxy/stream" | "/live.m3u8" => of(401, "Unauthorized", true, true),
        "/api/v2/download" | "/api/media/info" => of(401, "Unauthorized", true, false),
        "/api/media/subtitle" | "/portal/proxy" => of(401, "Unauthorized", false, false),
        "/api/local/stream" => of(403, expired, true, true),
        "/api/local/subtitle"
        | "/api/local/hls/index.m3u8"
        | "/api/local/hls/seg.ts"
        | "/api/local/jf/master.m3u8"
        | "/api/local/jf/part" => of(403, expired, false, false),
        _ if path.starts_with("/player/") => of(403, "Invalid or expired token", false, false),
        _ => None,
    }
}

/// Whether the request names a link at all, be it one or not.
pub fn names_a_link(query: Option<&str>) -> bool {
    let pairs = url::form_urlencoded::parse(query.unwrap_or("").as_bytes());
    let mut links = pairs.filter(|(name, _)| name == "t");
    let first = links.next();
    first.is_some_and(|(_, link)| !link.is_empty()) || links.next().is_some()
}

/// `{host, port}` of an address (upstreamGuard.ts placeOf).
fn place(address: &str) -> Option<Value> {
    let url = url::Url::parse(address).ok()?;
    let host = host_key(url.host_str()?);
    Some(json!({ "host": host, "port": url.port_or_known_default()? }))
}

/// Whether any of the lists of title words has one (titleWords.ts isEmpty).
fn has_words(words: &Value) -> bool {
    let lists = words.as_object().into_iter().flat_map(Map::values);
    let mut lists = lists.filter_map(Value::as_object).flat_map(Map::values);
    lists.any(|list| list.as_array().is_some_and(|list| !list.is_empty()))
}

/// A path without what may name a title, a person or a link.
fn without_ids(path: &str) -> String {
    let is_word = |part: &str| {
        part.len() <= 24
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || matches!(b, b'-' | b'_' | b'.'))
    };
    let parts = path.split('/').take(8);
    let parts = parts.map(|part| match part {
        "v2" => part,
        part if is_word(part) => part,
        _ => "*",
    });
    parts.collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_program_and_the_release_have_one_version() {
        let package: Value = serde_json::from_str(include_str!("../../package.json")).unwrap();
        assert_eq!(package["version"], crate::front::VERSION);
    }

    #[test]
    fn a_link_nobody_made_is_refused_as_by_node() {
        let file = portalcast_base::testing::cases().join("refusals.json");
        let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let links = all["links"].as_array().unwrap();
        assert!(links.len() >= 65);
        for link in links {
            let url = link["url"].as_str().unwrap();
            let (path, query) = match url.split_once('?') {
                Some((path, query)) => (path, Some(query)),
                None => (url, None),
            };
            let (refusal, want) = (refusal_of(path).unwrap(), &link["answer"]);
            assert_eq!(want["status"], refusal.status, "{url}");
            let kind = want["headers"]["content-type"].as_str().unwrap();
            assert_eq!(
                kind.starts_with("application/json"),
                refusal.is_json,
                "{url}"
            );
            let body = if refusal.is_json {
                crate::api::error(refusal.message)
            } else {
                refusal.message.into()
            };
            assert_eq!(want["body"], body, "{url}");
            let noted = refusal.is_noted && names_a_link(query);
            let events = if noted {
                json!(["stream_token_invalid"])
            } else {
                json!([])
            };
            assert_eq!(link["events"], events, "{url}");
            assert_eq!(want["stamped"], path.starts_with("/api/"), "{url}");
        }
    }

    #[test]
    fn the_version_moves_for_what_the_log_does_not_show() {
        let of = |path: &str, message: Value| input_of(path, &message, 4);
        let setting = of("/__front/setting-saved", json!({ "key": "seriesFlag" }));
        assert_eq!(setting, Some(Input::Setting));
        let small = |is_media: bool| json!({ "mediaInfo": is_media, "subtitleUsers": [1] });
        let picture = of("/__front/small-changed", small(true));
        assert_eq!(picture, Some(Input::MediaInfo));
        assert_eq!(of("/__front/small-changed", small(false)), None);
        let profile = of(PROFILE_CHANGED, json!({ "missing": false }));
        assert_eq!(profile, Some(Input::Profile(4)));
        assert_eq!(of("/__front/home-stamps", json!({})), None);
    }

    #[test]
    fn what_nobody_answers_says_why() {
        let of = |why: Option<&str>, method: Method, path: &str| {
            answer_to(why, &method, path).0.as_u16()
        };
        let (get, post) = (Method::GET, Method::POST);
        // The apps take a 404 for a server that does not have the route yet.
        assert_eq!(of(None, get.clone(), "/api/v2/from-a-newer-app"), 404);
        assert_eq!(of(None, get.clone(), "/api/auth/login"), 404);
        assert_eq!(of(None, post, "/api/auth/login"), 400);
        for path in ["/api/v2/debug/epg", "/uploads/a.png", "/contentmanager"] {
            assert_eq!(of(None, get.clone(), path), 501, "{path}");
        }
        assert_eq!(of(None, get.clone(), "/contentmanager2"), 404);
        for (why, status) in [
            ("shape", 400),
            ("not_ready", 503),
            ("busy", 503),
            ("tls", 502),
            ("odd_value", 500),
            ("a new one", 500),
        ] {
            assert_eq!(of(Some(why), get.clone(), "/api/v2/home"), status, "{why}");
        }
    }

    #[test]
    fn a_kind_of_request_names_nobody() {
        for (path, kind) in [
            ("/api/v2/debug/epg", "/api/v2/debug/epg"),
            ("/api/v2/people/123", "/api/v2/people/*"),
            ("/api/x/Anna%20B", "/api/x/*"),
            ("/", "/"),
        ] {
            assert_eq!(without_ids(path), kind);
        }
    }

    #[test]
    fn no_words_are_the_defaults() {
        let none = json!({ "languages": { "add": [], "remove": [] }, "tags": { "add": [] } });
        assert!(!has_words(&none));
        assert!(has_words(&json!({ "tags": { "add": ["shiny"] } })));
        assert!(!has_words(&Value::Null));
    }
}
