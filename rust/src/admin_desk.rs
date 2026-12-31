//! Where the Admin routes answered here come together: which areas are on, whom a request goes to, and what
//! follows its answer (admin.rs says what the areas are).
//!
//! | Area | Answered by | On |
//! |---|---|---|
//! | `settings` | admin_settings.rs, admin_security.rs | unless `RUST_LEAVE` names it, or a variable the page shows is only in Node's `.env` file |
//! | `users` | admin_users.rs | unless `RUST_LEAVE` names it |
//! | `content` | admin_content.rs, override_store.rs | unless `RUST_LEAVE` names it |
//! | `profiles` | admin_profiles.rs, profile_secrets.rs, title_words.rs | unless `RUST_LEAVE` names it, where the provider's lists (`PORTALCAST_LISTS=rust`) and the live connection are Rust's |
//! | `failures` | stream_failures.rs (its rows: failure_rows.rs) | unless `RUST_LEAVE` names it, where the provider is Rust's, both kinds |
//! | `titles-admin` | admin_titles.rs, admin_libraries.rs, by way of title_side.rs | where the titles are kept here (`PORTALCAST_TITLES=rust`), and then always |
//! | `figures` | admin_overview.rs, watching.rs, portal_figures.rs, portal_health.rs, log.rs | only with `PORTALCAST_FIGURES=rust`, which needs the provider (both kinds) and the live connection to be Rust's |
//!
//! - **An answer is made in a task of its own**: whoever asked may hang up, and what was stored is followed by
//!   what has to follow all the same.
//! - **A saved setting counts before the answer goes out**, here and in Node (`/__front/setting-saved`), and so does a
//!   changed name or place (`/__front/overrides-changed`). If Node does not answer it is told until
//!   it does (node_news.rs).
//! - **Figures, while Node lives**: its own requests and streams are counted here too (`POST /figures/noted`), and it
//!   asks here whether the portal is there (`GET /figures/health`), so that one side alone probes it
//!   (src/services/figuresFromRust.ts).

use crate::admin::{Admin, After, Refused, Said, area, part};
use crate::admin_content;
use crate::admin_overview::{self, CatalogFacts, CountsCache, Failed, Outside};
use crate::admin_profiles;
use crate::admin_settings::{
    self, Asked, Fixed, Later, NodeJobs, body_of, every_job, jobs_here, json_in,
};
use crate::admin_users;
use crate::api::Stamps;
use crate::body::Body;
use crate::catalog_route::Catalog;
use crate::failure_rows::Overrides;
use crate::guide::Guides;
use crate::home_version::HomeCounters;
use crate::jobs::Jobs;
use crate::list_side::Lists;
use crate::live_connection::LiveConnection;
use crate::log::{self, Level};
use crate::node_news::NodeNews;
use crate::notices::NoticesHere;
use crate::password::ITERATIONS;
use crate::portal_figures::Figures;
use crate::portal_health::{self, Health, Knock};
use crate::provider_lists::ProviderLists;
use crate::provider_side::{Now, Side};
use crate::route_gate::Accounts;
use crate::secret::{Secret, Source};
use crate::security::Security;
use crate::settings::Settings;
use crate::stream_failures;
use crate::stream_tokens::StreamTokens;
use crate::time::now_ms;
use crate::title_side::TitleSide;
use crate::upstream::Upstream;
use crate::watching::{DEFAULT_IDLE_MS, Meta, Watching};
use hyper::Method;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub use portalcast_admin::admin_settings::Call;

/// How long an answer waits for Node to know of a change; it is told until it knows (home_version.rs).
const NODE_KNOWS: Duration = Duration::from_secs(5);

/// What the desk works with.
pub struct Given {
    pub db: Arc<Mutex<Connection>>,
    pub secret: Secret,
    pub security: Arc<Security>,
    pub accounts: Arc<Accounts>,
    pub live: Option<Arc<LiveConnection>>,
    /// What moves the apps' Homes.
    pub counters: Arc<HomeCounters>,
    pub jobs: Option<Arc<Jobs>>,
    pub settings_changed: Arc<Notify>,
    pub built_in_key: Arc<OnceLock<String>>,
    pub node: Call,
    pub news: Arc<NodeNews>,
    /// The links streams are played through.
    pub tokens: Arc<StreamTokens>,
    pub figures: Option<Arc<FiguresHere>>,
    pub overrides: Arc<Overrides>,
    pub guides: Arc<Guides>,
    /// The provider's lists and the guide's download, when they are here; None: Node's.
    pub lists: Option<Arc<Lists>>,
    /// The broken streams, when their rows are written here.
    pub failures: Option<FailuresHere>,
    /// The titles, when they are kept here.
    pub titles: Option<Arc<TitleSide>>,
    /// The provider's profiles, when they are changed here.
    pub profiles: Option<ProfilesHere>,
}

/// The provider and all that has to hear of a change of it.
pub struct ProfilesHere {
    pub outside: admin_profiles::Here,
    /// One change after the other.
    pub turn: admin_profiles::Turn,
}

/// What a test of a broken stream asks.
pub struct FailuresHere {
    pub provider: Arc<Side>,
    pub stamps: Arc<Stamps>,
    pub upstream: Arc<Upstream>,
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

/// Ends the links of these names of a viewer and what is open on them: here at once, then in Node.
pub fn end_streams(
    tokens: Arc<StreamTokens>,
    news: Arc<NodeNews>,
    viewers: Vec<String>,
) -> impl Future<Output = ()> + Send + 'static {
    let at = now_ms();
    let (links, open) = tokens.end_viewer(&viewers, at);
    crate::front::log(json!({ "event": "viewer_streams_ended", "links": links, "open": open }));
    async move {
        let message = json!({ "viewers": viewers, "at": at });
        news.tell("/__front/viewer-ended", message, NODE_KNOWS)
            .await;
        // What Node had made by then and only just handed over.
        tokens.end_viewer(&viewers, at);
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
        if !is_left("content") {
            areas.push("content");
        }
        if given.profiles.is_some() {
            areas.push("profiles");
        }
        if given.failures.is_some() {
            areas.push("failures");
        }
        if given.figures.is_some() {
            areas.push("figures");
        }
        if given.titles.is_some() {
            areas.push("titles-admin");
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

    /// The answer, once what it changed is followed up: status and JSON. `stream_failures::NOT_HERE`: nothing
    /// was changed, and Node can answer it.
    /// `origin`: this server as whoever asks reaches it (catalog_route.rs `origin`).
    pub async fn answer(
        self: &Arc<Self>,
        area: &'static str,
        asked: Asked,
        who: Admin,
        origin: String,
    ) -> (u16, String) {
        let desk = self.clone();
        self.to_its_end(async move {
            match &desk.given.titles {
                Some(titles) if area == "titles-admin" => titles.admin(asked, &who, origin).await,
                _ => desk.made(area, asked, &who).await,
            }
        })
        .await
    }

    /// A picture that is sent for a title (admin_titles.rs `is_upload`), its body unread.
    pub async fn upload(
        self: &Arc<Self>,
        path: String,
        content_type: Option<String>,
        body: Body,
        who: Admin,
        origin: String,
    ) -> (u16, String) {
        let titles = self.given.titles.clone();
        self.to_its_end(async move {
            let Some(titles) = titles else {
                return admin_settings::not_found();
            };
            let kind = content_type.as_deref();
            titles.upload(&path, kind, body, &who, origin).await
        })
        .await
    }

    /// Makes an answer in a task of its own, and does what follows it.
    async fn to_its_end(
        self: &Arc<Self>,
        answer: impl Future<Output = Said> + Send + 'static,
    ) -> (u16, String) {
        let desk = self.clone();
        let made = tokio::spawn(async move {
            let said = answer.await;
            // What is only noted first: Node may take its time over the rest.
            let is_event = |after: &After| matches!(after, After::Event(_));
            let (events, rest): (Vec<_>, Vec<_>) = said.after.into_iter().partition(is_event);
            for after in events.into_iter().chain(rest) {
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
            ("failures", _) => self.failure(asked, who).await,
            ("content", _) => self.content(asked, who).await,
            ("profiles", _) => self.profile(asked, who).await,
            _ => self.account(asked, who).await,
        }
    }

    /// Admin › IPTV.
    async fn profile(&self, asked: Asked, who: &Admin) -> Said {
        let Some(here) = &self.given.profiles else {
            return admin_settings::not_found();
        };
        let x = admin_profiles::Ctx {
            db: self.given.db.clone(),
            key: self.given.secret.encryption_key(),
            clock: Arc::new(now_ms),
            outside: &here.outside,
            turn: &here.turn,
        };
        admin_profiles::answer(asked, who, &x).await
    }

    /// Admin › Content manager.
    async fn content(&self, asked: Asked, who: &Admin) -> Said {
        let body = match json_in(&asked.body) {
            Ok(body) => body,
            Err(said) => return said,
        };
        let is_read = asked.method == Method::GET;
        let query = asked.query.as_deref();
        let asked = admin_content::Asked::read(&asked.method, &asked.path, query, &body);
        let (db, who) = (self.given.db.clone(), who.clone());
        let guides = self.given.guides.clone();
        let made = tokio::task::spawn_blocking(move || {
            let own = is_read.then(|| admin_content::reader(&db)).flatten();
            let db = own.as_ref().unwrap_or(&db);
            let x = admin_content::Ctx {
                now: &now_ms,
                guides: &guides,
            };
            admin_content::answer(db, &asked, &who, &x)
        });
        match made.await {
            Ok(Some(said)) => said,
            Ok(None) => Refused::new(stream_failures::NOT_HERE, "an odd stored value").into(),
            Err(_) => Refused::broken("the work broke off").into(),
        }
    }

    /// Admin › Broken streams.
    async fn failure(&self, asked: Asked, who: &Admin) -> Said {
        let id = part(&asked.path, 3).map(|id| stream_failures::id_of(&id));
        let what = part(&asked.path, 4);
        if let (Some(id), Some("test")) = (id, what.as_deref()) {
            return self.failure_test(id, who).await;
        }
        let (db, who) = (self.given.db.clone(), who.clone());
        let made = tokio::task::spawn_blocking(move || {
            let mut c = db.lock().unwrap_or_else(PoisonError::into_inner);
            match id {
                None => {
                    let status = crate::admin_security::field(asked.query.as_deref(), "status");
                    stream_failures::list(&c, &who, status.as_deref())
                }
                Some(id) if what.is_some() => stream_failures::unhide(&mut c, &who, id, now_ms()),
                Some(id) => stream_failures::dismiss(&mut c, &who, id, now_ms()),
            }
        });
        made.await
            .unwrap_or_else(|_| Err(Refused::broken("the work broke off")))
            .unwrap_or_else(Said::from)
    }

    async fn failure_test(&self, id: i64, who: &Admin) -> Said {
        let given = &self.given;
        let ready = given.failures.as_ref();
        let ready = ready.and_then(|here| Some((here, here.stamps.get()?.upstream?)));
        let Some((here, facts)) = ready else {
            let soon = "The server is still starting. Try again in a moment.";
            return Refused::new(503, soon).into();
        };
        let lists = ProviderLists::for_a_person(here.provider.clone());
        let x = stream_failures::TestCtx {
            db: &given.db,
            lists: &lists,
            upstream: &here.upstream,
            facts: &facts,
            home_network: given.security.settings().flag("homeNetworkStreams"),
            who,
            clock: now_ms,
        };
        let made = stream_failures::test(&x, id).await;
        made.unwrap_or_else(Said::from)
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
                Some(turn) => Some(turn),
                None => {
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
            After::StreamsEnd(viewers) => {
                end_streams(given.tokens.clone(), given.news.clone(), viewers).await;
            }
            After::HistoryGone {
                user,
                profiles,
                watched,
            } => {
                let ticket = given.counters.account_gone(user, &profiles, watched);
                given.counters.node_knows(ticket, NODE_KNOWS).await;
            }
            After::Job(name) => {
                let asked = json!({ "name": name });
                if let Some(jobs) = &given.jobs {
                    let _ = jobs.answer_now("POST", "/jobs/run", &asked);
                }
            }
            After::Overrides => given.overrides.changed().await,
            After::Guide => match &given.lists {
                Some(lists) => lists.guide_chosen(),
                None => {
                    let limit = Duration::from_secs(10);
                    let told = (given.node)("/__front/guide-chosen", json!({}), limit);
                    if let Err(error) = told.await {
                        // It looks for what is due every half hour, too.
                        crate::front::log(json!({ "event": "guide_not_told", "error": error }));
                    }
                }
            },
            After::Titles => {
                if let Some(titles) = &given.titles {
                    titles.changed().await;
                }
            }
            // Only `profiles` says one of these.
            After::Profile(_) => {
                if let Some(here) = &given.profiles {
                    here.outside.tell_node().await;
                }
            }
            After::Config => {
                if let Some(here) = &given.profiles {
                    let key = given.secret.encryption_key();
                    here.outside.tell_apps(given.db.clone(), key).await;
                }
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
        given
            .news
            .tell("/__front/setting-saved", message, NODE_KNOWS)
            .await;
    }
}

// ── the figures ─────────────────────────────────────────────────────────────────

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
    /// What the start left undone (start_up.rs), for the overview.
    problems: Vec<String>,
    notices: Arc<NoticesHere>,
}

/// What a count on the overview is when nobody knows it.
fn number(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

impl FiguresHere {
    /// Whether they are to be kept here. Err: why not, though they are wanted.
    pub fn is_wanted(asks_all: bool, has_live: bool) -> Result<bool, String> {
        if !crate::alone::is_rust("PORTALCAST_FIGURES") {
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
        notices: Arc<NoticesHere>,
        problems: Vec<String>,
    ) -> Arc<FiguresHere> {
        let now = now_ms();
        let health = Arc::new(Health::new(now));
        notices.use_health(health.clone());
        let here = Arc::new(FiguresHere {
            watching: Arc::new(Watching::new(DEFAULT_IDLE_MS)),
            figures: Arc::new(Figures::new(now)),
            health,
            counts: CountsCache::default(),
            provider: provider.clone(),
            security,
            catalog: catalog.clone(),
            live: live.clone(),
            started: Instant::now(),
            problems,
            notices,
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
            provider_notes: self
                .problems
                .iter()
                .cloned()
                .chain(provider_notes(self.provider.now(), pace))
                .collect(),
            portal_pace: match &pace["portals"] {
                Value::Null => json!([]),
                portals => portals.clone(),
            },
            sign_in: pace["signIn"].clone(),
            data_issues: issues,
            notices: self.notices.shown(),
            // What Node's comparison of its answers found is not known here.
            catalog: crate::alone::keeps_catalog(&settings).then(|| CatalogFacts {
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
