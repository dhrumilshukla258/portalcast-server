//! Where the Admin routes answered here come together: which areas are on, whom a request goes to, and what
//! follows its answer (admin.rs says what the areas are).
//!
//! | Area | Answered by | On |
//! |---|---|---|
//! | `settings` | admin_settings.rs, admin_security.rs | unless `RUST_LEAVE` names it, or a variable the page shows is only in Node's `.env` file |
//! | `users` | admin_users.rs | unless `RUST_LEAVE` names it |
//! | `figures` | admin_overview.rs, watching.rs, portal_figures.rs, portal_health.rs, log.rs | only with `PORTALCAST_FIGURES=rust`, which needs the provider (both kinds) and the live connection to be Rust's |
//!
//! - **An answer is made in a task of its own**: whoever asked may hang up, and what was stored is followed by
//!   what has to follow all the same.
//! - **A saved setting counts before the answer goes out**, here and in Node (`/__front/setting-saved`). If Node
//!   does not answer, the row is there and it reads it at its next start.
//! - **Figures, while Node lives**: its own requests and streams are counted here too (`POST /figures/noted`), and it
//!   asks here whether the portal is there (`GET /figures/health`), so that one side alone probes it
//!   (src/services/figuresFromRust.ts).

use crate::admin::{Admin, After, Refused, Said, area};
use crate::admin_overview::{self, CatalogFacts, CountsCache, Failed, Outside};
use crate::admin_settings::{self, Asked, Fixed, Later, NodeJobs, body_of, every_job, jobs_here};
use crate::admin_users;
use crate::catalog_route::Catalog;
use crate::jobs::Jobs;
use crate::live_connection::LiveConnection;
use crate::log::{self, Feed, Level};
use crate::password::ITERATIONS;
use crate::portal_figures::Figures;
use crate::portal_health::{self, Health, Knock};
use crate::provider_side::{Now, Side};
use crate::route_gate::Accounts;
use crate::secret::{Secret, Source};
use crate::security::Security;
use crate::settings::Settings;
use crate::time::now_ms;
use crate::watching::{DEFAULT_IDLE_MS, Meta, Watching};
use hyper::Method;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// A question to Node (`/__front/...`), at most this long.
pub type Call = Arc<
    dyn Fn(&'static str, Value, Duration) -> Later<'static, Result<Value, String>> + Send + Sync,
>;

/// What the desk works with.
pub struct Given {
    pub db: Arc<Mutex<Connection>>,
    pub secret: Secret,
    pub security: Arc<Security>,
    pub accounts: Arc<Accounts>,
    pub live: Option<Arc<LiveConnection>>,
    pub jobs: Option<Arc<Jobs>>,
    pub settings_changed: Arc<Notify>,
    pub built_in_key: Arc<OnceLock<String>>,
    pub node: Call,
    pub figures: Option<Arc<FiguresHere>>,
}

pub struct Desk {
    areas: Vec<&'static str>,
    given: Given,
}

/// Node's own jobs, by its calls (src/services/jobsRust.ts).
struct JobsInNode(Call);

impl NodeJobs for JobsInNode {
    fn list(&self) -> Later<'_, Option<Vec<Value>>> {
        Box::pin(async {
            let asked = (self.0)("/__front/jobs-list", json!({}), Duration::from_secs(3));
            match asked.await.ok()?["items"].take() {
                Value::Array(items) => Some(items),
                _ => None,
            }
        })
    }

    fn run<'a>(&'a self, name: &'a str) -> Later<'a, Option<bool>> {
        Box::pin(async move {
            let message = json!({ "name": name });
            let asked = (self.0)("/__front/jobs-run", message, Duration::from_secs(5));
            asked.await.ok()?["started"].as_bool()
        })
    }
}

impl Desk {
    /// `is_left`: whether `RUST_LEAVE` names an area; `settings`: why the settings' page is Node's.
    pub fn new(
        given: Given,
        is_left: impl Fn(&str) -> bool,
        settings: Result<(), String>,
    ) -> Arc<Desk> {
        let mut areas = Vec::new();
        if settings.is_ok() && !is_left("settings") {
            areas.push("settings");
        }
        if !is_left("users") {
            areas.push("users");
        }
        if given.figures.is_some() {
            areas.push("figures");
        }
        crate::front::log(json!({
            "event": "admin_answered_here", "areas": areas, "settings_left": settings.err(),
        }));
        Arc::new(Desk { areas, given })
    }

    /// The area of this route, when it is answered here.
    pub fn takes(&self, method: &Method, path: &str) -> Option<&'static str> {
        area(method, path).filter(|area| self.areas.contains(area))
    }

    /// The answer, once what it changed is followed up: status and JSON.
    pub async fn answer(
        self: &Arc<Self>,
        area: &'static str,
        asked: Asked,
        who: Admin,
    ) -> (u16, String) {
        let desk = self.clone();
        let made = tokio::spawn(async move {
            let said = desk.made(area, asked, &who).await;
            for after in said.after {
                desk.follow(after).await;
            }
            (said.status, said.json)
        });
        made.await.unwrap_or_else(|_| {
            let said = Said::from(Refused::broken("the answer broke off"));
            (said.status, said.json)
        })
    }

    async fn made(&self, area: &str, asked: Asked, who: &Admin) -> Said {
        let given = &self.given;
        let node = JobsInNode(given.node.clone());
        let is_outside = given.secret.source == Source::Environment;
        let env = &admin_settings::environment;
        let x = admin_settings::Ctx {
            db: given.db.clone(),
            key: given.secret.encryption_key(),
            facts: Fixed::of(&crate::db::database_path(), is_outside, env),
            security: &given.security,
            has_built_in_key: given.built_in_key.get().is_some(),
            jobs: given.jobs.as_deref(),
            node: Some(&node),
            clock: Arc::new(now_ms),
            database: Some(crate::db::database_path()),
        };
        match (area, &given.figures) {
            ("settings", _) => admin_settings::answer(asked, who, &x).await,
            ("figures", Some(figures)) if asked.path != "/api/admin/stats" => {
                figures.answer(asked.path, who, &x).await
            }
            _ => self.account(asked, who).await,
        }
    }

    /// Admin › Users and the figures about accounts.
    async fn account(&self, asked: Asked, who: &Admin) -> Said {
        let body = match body_of(&asked) {
            Ok(body) => body,
            Err(said) => return said,
        };
        let asked_for = match admin_users::Asked::read(&asked.method, &asked.path, &body) {
            Ok(asked_for) => asked_for,
            Err(refused) => return refused.into(),
        };
        let turn = if asked_for.hashes() {
            // An admin does not wait behind strangers.
            let is_known = std::future::ready(true);
            match crate::accounts_write::hash_turn(&asked.path, is_known).await {
                Ok(turn) => Some(turn),
                Err(()) => {
                    let busy = "The server is busy. Please try again in a moment.";
                    return Refused::new(503, busy).into();
                }
            }
        } else {
            None
        };
        let figures = self.given.figures.as_ref();
        let figures = figures.map_or_else(Default::default, |figures| admin_users::Figures {
            devices: usize::try_from(figures.devices()).unwrap_or(usize::MAX),
            streams: figures.watching.count(now_ms()),
        });
        let (db, secret, who) = (
            self.given.db.clone(),
            self.given.secret.clone(),
            who.clone(),
        );
        let made = tokio::task::spawn_blocking(move || {
            // Until the hash is made.
            let _turn = turn;
            let x = admin_users::Ctx {
                secret: &secret,
                now: &now_ms,
                figures,
                iterations: ITERATIONS,
            };
            admin_users::answer(&db, &asked_for, &who, &x)
        });
        made.await
            .unwrap_or_else(|_| Refused::broken("the work broke off").into())
    }

    async fn follow(&self, after: After) {
        let given = &self.given;
        match after {
            After::Event(event) => given.security.record(event),
            After::Setting(name) => self.setting(name).await,
            After::Letter(letter) => {
                crate::mail::send_later(&given.security.settings(), letter);
            }
            After::Forget(user) => {
                given.accounts.forget(user);
                if let Some(live) = given.live.clone() {
                    tokio::spawn(async move { live.recheck().await });
                }
            }
            After::Job(name) => {
                let asked = json!({ "name": name });
                if let Some(jobs) = &given.jobs {
                    let _ = jobs.answer_now("POST", "/jobs/run", &asked);
                }
            }
            // No area that is on says one of these.
            After::Overrides | After::Titles | After::Config | After::Profile(_) => {
                crate::front::log(json!({ "event": "admin_change_not_told" }));
            }
        }
    }

    /// Both programs read the setting again, now.
    async fn setting(&self, name: String) {
        let given = &self.given;
        let (db, security) = (given.db.clone(), given.security.clone());
        let key = given.secret.encryption_key();
        let read = tokio::task::spawn_blocking(move || {
            let c = db.lock().unwrap_or_else(PoisonError::into_inner);
            let settings = Settings::load(&c, Some(&key));
            settings.map(|settings| security.set_settings(settings))
        });
        if !matches!(read.await, Ok(Ok(()))) {
            // The upkeep tries again within half a minute.
            crate::front::log(json!({ "event": "settings_unreadable", "after": name }));
        }
        if let Some(figures) = &given.figures {
            figures.look();
        }
        // What waits for a changed setting (an IMDb index to build).
        given.settings_changed.notify_one();
        let message = json!({ "key": name });
        let told = (given.node)("/__front/setting-saved", message, Duration::from_secs(5));
        if let Err(error) = told.await {
            crate::front::log(json!({ "event": "setting_not_passed_on", "error": error }));
        }
    }
}

// ── the figures ─────────────────────────────────────────────────────────────────

impl log::Follow for LiveConnection {
    fn follows(&self, feed: Feed) -> bool {
        let field = match feed {
            Feed::Log => "logging",
            Feed::Requests => "portalMetrics",
        };
        self.devices()[field] == true
    }

    fn push(&self, message: &[u8]) -> bool {
        LiveConnection::push(self, message)
    }
}

/// The provider, asked whether it is there.
struct Door(Arc<Side>);

impl Knock for Door {
    async fn probe(&self) -> bool {
        let asked = json!({ "op": "alive" });
        self.0.answer(&asked).await.starts_with("{\"ok\":true")
    }
}

/// "Now watching", the numbers of requests, the portal's health: kept here, in place of Node.
pub struct FiguresHere {
    pub watching: Arc<Watching>,
    pub figures: Arc<Figures>,
    health: Arc<Health>,
    counts: CountsCache,
    provider: Arc<Side>,
    security: Arc<Security>,
    catalog: Arc<Catalog>,
    live: Arc<LiveConnection>,
    started: Instant,
}

/// What a count on the overview is when nobody knows it.
fn number(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

impl FiguresHere {
    /// Whether they are to be kept here. Err: why not, though they are wanted.
    pub fn is_wanted(asks_all: bool, has_live: bool) -> Result<bool, String> {
        if admin_settings::environment("PORTALCAST_FIGURES").as_deref() != Some("rust") {
            return Ok(false);
        }
        if !asks_all {
            return Err("PORTALCAST_PROVIDER and PORTALCAST_M3U are not both on".into());
        }
        if !has_live {
            return Err("the live connection is Node's".into());
        }
        Ok(true)
    }

    /// Starts them, for the life of the program.
    pub fn start(
        security: Arc<Security>,
        provider: Arc<Side>,
        catalog: Arc<Catalog>,
        live: Arc<LiveConnection>,
    ) -> Arc<FiguresHere> {
        let now = now_ms();
        let here = Arc::new(FiguresHere {
            watching: Arc::new(Watching::new(DEFAULT_IDLE_MS)),
            figures: Arc::new(Figures::new(now)),
            health: Arc::new(Health::new(now)),
            counts: CountsCache::default(),
            provider: provider.clone(),
            security,
            catalog: catalog.clone(),
            live: live.clone(),
            started: Instant::now(),
        });
        // Before the first probe: nobody can be asked until the profile is known.
        here.look();
        tokio::spawn(crate::portal_figures::keep(here.figures.clone()));
        let door = Arc::new(Door(provider));
        let (health, figures) = (here.health.clone(), here.figures.clone());
        tokio::spawn(portal_health::keep(health, figures, door));
        let bytes = move || number(&catalog.held()["bytes"]);
        tokio::spawn(admin_overview::keep_memory(bytes));
        tokio::spawn(log::keep(live));
        here
    }

    /// Takes over what may have changed: the settings, and whether there is a provider to ask.
    fn look(&self) {
        let settings = self.security.settings();
        let idle = settings.number("streamIdleTimeoutMs").max(0.0);
        self.watching.set_idle(idle as u64);
        log::set_level(Level::named(settings.text("logLevel")).unwrap_or(Level::Info));
        let asked = self.provider.now();
        self.health.set_configured(asked != Now::Node);
        if self.health.set_missing(asked == Now::Nobody, now_ms()) {
            let (health, last) = (self.health.clone(), self.figures.last_contact());
            let door = Door(self.provider.clone());
            tokio::spawn(async move { portal_health::look(&health, last, now_ms(), &door).await });
        }
    }

    /// `GET /figures/health`: `{iptv, since, checkedAt}`, for Node's answers.
    pub fn health(&self) -> Value {
        self.look();
        self.health.shown().json()
    }

    /// `POST /figures/noted`: what Node asked of others and streamed itself, `{counts, portalAnsweredAt,
    /// portalFailedAt, touches: [{type, ip, resource, user, meta}]}`.
    pub fn noted(&self, message: &Value) {
        let now = now_ms();
        self.figures.absorb(message, now);
        for touch in message["touches"].as_array().into_iter().flatten() {
            let text = |value: &'static str| touch[value].as_str();
            let transport = text("type").filter(|t| matches!(*t, "proxy" | "live" | "vod"));
            let (Some(transport), Some(ip), Some(resource)) =
                (transport, text("ip"), text("resource"))
            else {
                continue;
            };
            let meta = Meta {
                kind: touch["meta"]["kind"].as_str(),
                label: touch["meta"]["label"].as_str(),
                category: touch["meta"]["category"].as_str(),
            };
            self.watching
                .touch(transport, ip, resource, text("user"), meta, now);
        }
    }

    fn devices(&self) -> u64 {
        number(&self.live.devices()["devices"])
    }

    /// The overview, the streams and the portal's numbers.
    async fn answer(
        self: &Arc<Self>,
        path: String,
        who: &Admin,
        x: &admin_settings::Ctx<'_>,
    ) -> Said {
        let outside = if path == "/api/admin/overview" {
            self.look();
            // Without Node's jobs the rest of the page still says what it can.
            let jobs = every_job(x).await.unwrap_or_else(|_| jobs_here(x));
            let asked = json!({ "op": "pace" });
            let pace = self.provider.answer(&asked).await;
            let mut pace: Value = serde_json::from_str(&pace).unwrap_or_default();
            self.outside(&jobs, x.jobs, &pace["ok"].take())
        } else {
            self.outside(&[], None, &Value::Null)
        };
        let (here, asker) = (self.clone(), who.clone());
        let made = x.reading(who, move |c| {
            let x = admin_overview::Ctx {
                who: &asker,
                db: c,
                cache: &here.counts,
                now: now_ms(),
                watching: &here.watching,
                figures: &here.figures,
                health: &here.health,
                outside: &outside,
            };
            Ok(admin_overview::answer(&path, &x).unwrap_or_else(admin_settings::not_found))
        });
        made.await.unwrap_or_else(Said::from)
    }

    fn outside(&self, jobs: &[Value], here: Option<&Jobs>, pace: &Value) -> Outside {
        let text = |job: &Value, field: &str| job[field].as_str().unwrap_or("").to_string();
        let is_running = |job: &&Value| job["running"] == true;
        let failed = jobs.iter().filter(|job| !is_running(job));
        let failed = failed.filter(|job| !text(job, "lastError").is_empty());
        let checked = here.and_then(|jobs| jobs.answer_now("GET", "/jobs/list", &Value::Null));
        let issues = checked.map_or(0, |(_, said)| number(&said["integrity"]["issues"]));
        let settings = self.security.settings();
        let held = self.catalog.held();
        let bytes = number(&held["bytes"]);
        Outside {
            failed_jobs: failed
                .map(|job| Failed {
                    name: text(job, "name"),
                    label: text(job, "label"),
                    error: text(job, "lastError"),
                })
                .collect(),
            running_jobs: jobs
                .iter()
                .filter(is_running)
                .map(|job| text(job, "label"))
                .collect(),
            provider_notes: provider_notes(self.provider.now(), pace),
            portal_pace: match &pace["portals"] {
                Value::Null => json!([]),
                portals => portals.clone(),
            },
            sign_in: pace["signIn"].clone(),
            data_issues: issues,
            // What Node's comparison of its answers found is not known here.
            catalog: settings.flag("catalogSnapshot").then(|| CatalogFacts {
                version: number(&held["modifiedMs"]),
                size_mb: bytes.div_ceil(1024 * 1024),
                checked: 0,
                differed: 0,
            }),
            connected_devices: self.devices(),
            uptime_seconds: self.started.elapsed().as_secs(),
            memory: admin_overview::memory_now(bytes),
        }
    }
}

/// What an admin has to know before anything is restarted or switched back, in plain words
/// (src/providers/rust.ts providerNotes).
fn provider_notes(now: Now, pace: &Value) -> Vec<String> {
    let minutes = |ms: u64| {
        let n = ms.div_ceil(60_000).max(1);
        format!("{n} minute{}", if n == 1 { "" } else { "s" })
    };
    let wait = |of: &Value| of["forMs"].as_u64().map(minutes);
    let why = |of: &Value| of["why"].as_str().unwrap_or("").to_string();
    let mut notes = Vec::new();
    if now == Now::Nobody {
        notes.push(
            "Nobody asks the provider: there is no client for its profile (the log says why)"
                .into(),
        );
    }
    if now == Now::M3u {
        for (what, of) in [("playlist", &pace["signIn"]), ("guide", &pace["guide"])] {
            if let Some(wait) = wait(of) {
                let said = if why(of) == "away" {
                    "it could not be downloaded"
                } else {
                    "its server refuses it"
                };
                notes.push(format!(
                    "The {what} is tried again in {wait}: {said}. What was there before stays"
                ));
            }
        }
        return notes;
    }
    if let Some(wait) = wait(&pace["signIn"]) {
        let said = match why(&pace["signIn"]).as_str() {
            "refused" => "it refused the account",
            "blocked" => "it says that the account is blocked",
            _ => "it could not be reached",
        };
        notes.push(format!(
            "Signing in to the provider waits {wait}: {said}. Don't change which side asks it until then"
        ));
    }
    let portals = pace["portals"].as_array().into_iter().flatten();
    let paused = portals.map(|portal| number(&portal["pausedForMs"])).max();
    if let Some(ms) = paused.filter(|ms| *ms > 0) {
        notes.push(format!(
            "The provider wants fewer requests: background work pauses {}",
            minutes(ms)
        ));
    }
    if pace["hasNoLocks"] == true {
        notes.push("The data folder can't lock files: never run a second server on it".into());
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_holds_the_provider_up_is_said_in_words() {
        let pace = json!({
            "portals": [{ "pausedForMs": 0 }, { "pausedForMs": 61_000 }],
            "signIn": { "forMs": 30_000, "why": "refused" }, "hasNoLocks": true,
        });
        let notes = provider_notes(Now::Stalker, &pace);
        assert_eq!(notes.len(), 3);
        assert!(notes[0].starts_with("Signing in to the provider waits 1 minute: it refused"));
        assert!(notes[1].ends_with("pauses 2 minutes"));
        let notes = provider_notes(Now::M3u, &json!({ "guide": { "forMs": 1, "why": "away" } }));
        assert_eq!(
            notes,
            [
                "The guide is tried again in 1 minute: it could not be downloaded. What was there before stays"
            ]
        );
        assert_eq!(provider_notes(Now::Nobody, &Value::Null).len(), 1);
        assert!(provider_notes(Now::Node, &Value::Null).is_empty());
    }
}
