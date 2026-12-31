//! The front door: Rust takes every request on the public port (`PORT`, 3000 by default, on
//! all addresses, as the Node server did) and forwards it to the Node server it starts as a
//! child. Node listens on a Unix socket in a private folder (a random loopback port on
//! Windows), so no other local process can reach it. If either process stops, both stop.
//!
//! Node cannot see who connected through a socket, so each forwarded request carries the
//! client's address in `x-portalcast-peer`, vouched for by `x-portalcast-front`: a token made
//! fresh at every start and handed to Node in its environment (src/infra/frontDoor.ts). Those
//! two headers are removed from what clients send, so nobody can choose their own address.
//! WebSocket upgrades are passed through as a byte pipe. The apps' live connection (`/socket.io/`) is
//! answered here, by polling only (live_connection.rs), unless `RUST_LEAVE` names `sockets`.
//!
//! Before forwarding, the request gate (security.rs) decides: bans, request hygiene and rate
//! limits. A refused request still goes to Node, with the decision in `x-portalcast-gate`, and
//! Node answers it exactly as before. Node reports its own security events back over the
//! control socket (control.rs).
//!
//! With `TLS_CERT_PATH` and `TLS_KEY_PATH` set, this program answers over HTTPS (tls_listener.rs) when
//! `PORTALCAST_TLS=rust` says so, and always without Node. Otherwise Node serves HTTPS on the public port
//! itself and this binary only starts it.

use crate::access_log::{AccessLog, logged_query};
use crate::admin_desk::{Desk, FiguresHere};
use crate::api::Stamps;
use crate::body::{self, Body, BoxError};
use crate::catalog_route::Catalog;
use crate::control::{Control, Listener};
use crate::discover_route::Discover;
use crate::live_connection::{Asker, LiveConnection};
use crate::route_gate::{Accounts, Decision};
use crate::secret::Secret;
use crate::security::{Gate, Security};
use crate::settings::Settings;
use crate::tls_listener::{self, Tls};
use crate::web_app::{Asked, WebApp};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
pub use portalcast_base::log;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::Notify;

/// Node's default header limit and header timeout, so clients see the same limits as before.
const MAX_HEADER_BYTES: usize = 16 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the first requests wait for Node's facts.
const FACTS_WAIT: Duration = Duration::from_secs(1);
/// After a stop signal Node gets this long to exit once its stdin pipe closes.
const NODE_STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// When the provider is asked from here, what has to be kept over a restart gets this long, and Node this
/// long after it: eight seconds in all, for Docker ends it after ten.
const LAST_WORDS: Duration = Duration::from_secs(6);
const NODE_STOP_TIMEOUT_THEN: Duration = Duration::from_secs(1);
/// Start-up can run long storage migrations, so there is no deadline; this is how often a
/// line says it is still waiting.
const NODE_WAIT_LOG: Duration = Duration::from_secs(30);

/// How long a request waits for the catalog's first copy, where there is no Node.
const CATALOG_WAIT: Duration = Duration::from_secs(20);

/// How often the front door looks for a newer catalog snapshot file.
const CATALOG_LOOK: Duration = Duration::from_secs(2);

const FRONT: HeaderName = HeaderName::from_static("x-portalcast-front");
const PEER: HeaderName = HeaderName::from_static("x-portalcast-peer");
const GATE: HeaderName = HeaderName::from_static("x-portalcast-gate");
const ACCESS: HeaderName = HeaderName::from_static("x-portalcast-access");
const ROLE: HeaderName = HeaderName::from_static("x-portalcast-role");
/// On a call from here to Node (viewerSync.ts), never on a client's request.
const CALL: HeaderName = HeaderName::from_static("x-portalcast-call");
const HOME_VERSION: HeaderName = HeaderName::from_static("x-home-version");

/// The release's, as in package.json.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where the Node server listens.
#[derive(Clone, Debug)]
pub enum Upstream {
    #[cfg(unix)]
    Socket(PathBuf),
    #[cfg(not(unix))]
    Tcp(std::net::SocketAddr),
}

struct State {
    upstream: Upstream,
    token: HeaderValue,
    security: Arc<Security>,
    web_app: WebApp,
    access_log: Arc<AccessLog>,
    /// Resolved before Node starts; unset only if that failed (then Node decides access).
    secret: Arc<OnceLock<Secret>>,
    accounts: Arc<Accounts>,
    stamps: Arc<Stamps>,
    google: crate::google::GoogleKeys,
    /// The "All Movies" / "All Series" pages (catalog_route.rs).
    catalog: Arc<Catalog>,
    /// Discover, cast pages and My List (discover_route.rs).
    discover: Arc<Discover>,
    /// The online lists Home uses (home_facts.rs), sent by Node.
    online: Arc<crate::home_facts::OnlineSlot>,
    counts: Arc<crate::left_to_node::Counts>,
    /// Progress, watched, "Not interested" and preferences (viewer_writes.rs).
    writer: crate::viewer_writes::Writer,
    /// The TV guide (guide.rs).
    guides: Arc<crate::guide::Guides>,
    sports: Arc<crate::sports::Sports>,
    /// The links streams are played through (stream_tokens.rs).
    tokens: Arc<crate::stream_tokens::StreamTokens>,
    calls: NodeCalls,
    /// What Node is told until it knows (node_news.rs).
    news: Arc<crate::node_news::NodeNews>,
    /// The provider's lists (list_side.rs), when they are kept here; None: Node keeps them.
    lists: Option<Arc<crate::list_side::Lists>>,
    /// The online lists of Home and the leagues of Sports, when they are fetched here.
    fetched: Option<Fetched>,
    /// Posters, logos and other pictures (image_relay.rs).
    images: Arc<crate::image_relay::Images>,
    /// Films, episodes and parts of streams (stream_relay.rs); None: left to Node.
    relays: Option<Arc<crate::stream_relay::Relays>>,
    /// Films and episodes as files to keep (downloads.rs); None: left to Node.
    downloads: Option<crate::downloads::Downloads>,
    /// The provider, when it is asked from here.
    provider: Option<Arc<crate::provider_side::Side>>,
    /// Live channels (live.rs), by way of the relays; None: left to Node.
    live: Option<crate::live::Live>,
    /// The channels of Stalker portals too (live_portal.rs).
    live_portal: bool,
    /// The Live TV list (channel_list.rs); None: left to Node.
    channels: Option<Arc<crate::channel_list::Channels>>,
    /// Links to films and episodes (play_link.rs); None: left to Node.
    links: Option<Arc<crate::play_link::PlayLinks>>,
    /// An opened title: its files, seasons, episodes (title_open.rs); None: left to Node.
    titles: Option<Arc<crate::title_open::Titles>>,
    /// The small routes (small_routes.rs); None: left to Node.
    small: Option<Arc<crate::small_routes::Small>>,
    /// My Library's pictures and files (local_files.rs); None: left to Node.
    library: Option<Arc<crate::local_files::Library>>,
    /// Tracks inside films, subtitle searches (subtitles.rs); None: left to Node.
    subtitles: Option<Arc<crate::subtitles::Subtitles>>,
    built_in_key: Arc<OnceLock<String>>,
    /// The apps' live connection (live_connection.rs); None: left to Node.
    live_connection: Option<Arc<LiveConnection>>,
    /// What the relays report to Node (stream_events.rs).
    events: Arc<crate::stream_events::StreamEvents>,
    /// The Admin routes (admin_desk.rs); None: all left to Node.
    desk: Option<Arc<Desk>>,
}

/// Where Node and the control socket listen.
struct Sockets {
    upstream: Upstream,
    control: Listener,
    /// The environment that tells Node both.
    env: Vec<(&'static str, String)>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn fail(stage: &str, error: &str) -> ExitCode {
    log(serde_json::json!({ "event": "front_failed", "stage": stage, "error": error }));
    ExitCode::FAILURE
}

pub fn run() -> ExitCode {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(4);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(32)
        .enable_all()
        .build();
    match runtime {
        Ok(runtime) => {
            let code = runtime.block_on(serve());
            if crate::provider_wire::Power::at_start().is_on() {
                // A write that waits for a busy database must not hold the end up.
                runtime.shutdown_timeout(Duration::from_secs(1));
            }
            code
        }
        Err(error) => fail("runtime", &error.to_string()),
    }
}

async fn serve() -> ExitCode {
    let port: u16 = match env("PORT").map(|p| p.parse()) {
        None => 3000,
        Some(Ok(port)) if port > 0 => port,
        _ => return fail("config", "invalid PORT"),
    };
    if let Err(why) = crate::tmdb_http::address_is_right() {
        return fail("config", why);
    }
    if crate::alone::is_on()
        && let Err(why) = crate::alone::may_start()
    {
        return fail("alone", &why);
    }
    let (certificate, key) = (env(tls_listener::CERTIFICATE), env(tls_listener::KEY));
    let is_half = certificate.is_some() != key.is_some();
    let files = certificate.zip(key);
    if crate::alone::is_rust("PORTALCAST_TLS") {
        // Whoever asked for HTTPS must not get a server without it.
        let is_wanted = env("PORTALCAST_TLS").as_deref() == Some("rust");
        if is_half || (is_wanted && files.is_none()) {
            return fail("tls", "HTTPS needs both TLS_CERT_PATH and TLS_KEY_PATH");
        }
    } else if files.is_some() {
        return node_alone().await;
    }
    let tls =
        match files.map(|(certificate, key)| Tls::at_start(certificate.as_ref(), key.as_ref())) {
            None => None,
            Some(Ok(tls)) => Some(tls),
            Some(Err(why)) => return fail("tls", &why),
        };
    if tls.is_some() {
        tls_listener::serves_https();
    }
    let token = match new_token() {
        Ok(token) => token,
        Err(error) => return fail("token", &error),
    };
    let token_value = match HeaderValue::from_str(&token) {
        Ok(value) => value,
        Err(error) => return fail("token", &error.to_string()),
    };
    let mut sockets = match sockets().await {
        Ok(sockets) => sockets,
        Err(error) => return fail("sockets", &error),
    };
    if tls.is_some() {
        // Node's own answers and addresses say https then (src/infra/frontDoor.ts).
        sockets.env.push(("PORTALCAST_FRONT_TLS", "1".into()));
    }
    // The gate starts with environment and default settings; the saved ones are read once Node
    // has the database ready. Events Node reports meanwhile wait in memory.
    let security = Arc::new(Security::new(Settings::defaults()));
    let settings_changed = Arc::new(Notify::new());
    let access_log = Arc::new(AccessLog::default());
    let secret = Arc::new(OnceLock::new());
    let accounts = Arc::new(Accounts::default());
    let stamps = Arc::new(Stamps::default());
    let online = Arc::new(crate::home_facts::OnlineSlot::default());
    let sports: Arc<crate::sports::Sports> = Arc::default();
    let tokens: Arc<crate::stream_tokens::StreamTokens> = Arc::default();
    let catalog = Arc::new(Catalog::new(crate::db::database_path()));
    let built_in_key: Arc<OnceLock<String>> = Arc::default();
    if crate::alone::is_on() && !crate::alone::subtitle_key().is_empty() {
        // Else Node sends it (`POST /keys/subtitles`).
        let _ = built_in_key.set(crate::alone::subtitle_key().into());
    }
    // Without Node: all that Node's start did to the database. It holds the data folder's lock until `serve` ends.
    let started = if crate::alone::is_on() {
        let work = tokio::task::spawn_blocking(|| crate::start_up::at_start(VERSION));
        match work.await.unwrap_or_else(|error| Err(error.to_string())) {
            Ok(started) => Some(started),
            Err(why) => return fail("start_up", &why),
        }
    } else {
        None
    };
    // The schema before Node starts (schema.rs); then the gate reads the saved settings.
    open_database(&security, &secret).await;
    // Before Node: it says which profile there is while it starts.
    let asks = match secret.get() {
        Some(_) => crate::provider_side::Asks::at_start(),
        None => crate::provider_side::Asks::default(),
    };
    let [(_, portals), (_, playlists)] = asks.for_node();
    log(
        serde_json::json!({ "event": "provider_asked_by", "side": portals, "playlists": playlists }),
    );
    let provider = secret.get().filter(|_| asks.any());
    let provider = provider.map(|secret| {
        crate::provider_side::Side::new(
            crate::db::database_path(),
            secret.encryption_key(),
            security.clone(),
            asks,
        )
    });
    // What Node would say of itself, when there is none.
    let alone = match (&started, secret.get(), &provider) {
        (None, ..) => None,
        (Some(started), Some(secret), Some(side)) => {
            let alone = crate::alone::Alone::new(crate::alone::Parts {
                database: crate::db::database_path(),
                key: secret.encryption_key(),
                security: security.clone(),
                stamps: stamps.clone(),
                side: side.clone(),
                defaults: started.defaults.clone(),
                settings_changed: settings_changed.clone(),
            });
            match alone {
                Ok(alone) => {
                    alone.take_provider().await;
                    Some(alone)
                }
                Err(why) => return fail("alone", &why),
            }
        }
        _ => return fail("alone", "the server's secret or the provider is missing"),
    };
    // Without a secret nobody could sign in on it here.
    let live_connection = (!left_to_node("sockets") && secret.get().is_some()).then(|| {
        let database = security.clone();
        Arc::new(LiveConnection::new(
            secret.clone(),
            accounts.clone(),
            Box::new(move || database.db()),
            security.settings().list("allowedOrigins").to_vec(),
        ))
    });
    if let Some(live) = &live_connection {
        tokio::spawn(live.clone().keep());
    }
    let images = crate::image_relay::Images::new(Arc::default(), IMAGES_IN_MEMORY);
    let calls = NodeCalls {
        upstream: sockets.upstream.clone(),
        token: token_value.clone(),
        provider: provider.clone(),
        titles: Arc::default(),
        alone: alone.clone(),
    };
    let events: Arc<crate::stream_events::StreamEvents> = Arc::default();
    let titles_here = {
        let secret = secret.get().cloned();
        let given = (&stamps, &catalog, &events, &tokens);
        titles_kept_here(&security, secret, provider.as_ref(), asks, &calls, given)
    };
    let lists = lists_kept_here(&security, provider.as_ref(), asks, &calls);
    let jobs = start_jobs(&security, &stamps, &images, &calls);
    let fetched = start_online(&security, &online, &sports);
    // Asked from here whatever its kind.
    let whole = provider.as_ref();
    let whole = whole.filter(|_| asks.accounts && asks.playlists);
    let problems = started
        .as_ref()
        .map_or_else(Vec::new, |s| s.problems.clone());
    let live = live_connection.as_ref();
    let node: crate::admin_desk::Call = {
        let calls = calls.clone();
        Arc::new(move |path, message, limit| {
            let calls = calls.clone();
            Box::pin(async move { calls.ask(path, message, limit).await })
        })
    };
    // Whoever answers Admin's pages.
    let notices = crate::notices::NoticesHere::new(
        provider.clone(),
        security.clone(),
        jobs.clone(),
        node.clone(),
        crate::db::database_path(),
    );
    let figures = start_figures(&security, whole, live, &catalog, notices.clone(), problems);
    // Compares its own catalog versions with Node's and logs where they differ; it writes nothing.
    let is_shadow = titles_here.is_none() && env("PORTALCAST_KEEPER").as_deref() == Some("shadow");
    let shadow = is_shadow.then(|| {
        let database = crate::db::database_path();
        crate::catalog_keeper::Keeper::shadow(database, stamps.clone(), catalog.clone())
    });
    let kept = titles_here.as_ref().and_then(|titles| titles.keeper());
    let keeper = shadow.clone().or(kept);
    let news = crate::node_news::NodeNews::new(node.clone());
    let overrides = Arc::new(crate::failure_rows::Overrides {
        news: news.clone(),
        keeper: keeper.clone(),
    });
    // Name lookups of their own: logos on dead hosts must not hold up a stream.
    let relays = (!left_to_node("relays")).then(|| {
        Arc::new(crate::stream_relay::Relays::new(
            Arc::default(),
            !left_to_node("playlists"),
        ))
    });
    let failures = whole.filter(|_| security.db().is_some() && !left_to_node("failures"));
    let failures = failures.map(|provider| {
        let database = crate::db::database_path();
        let rows = crate::failure_rows::Rows::start(database, provider.clone(), overrides.clone());
        let _ = events.rows.set(Box::new(move |result| rows.tell(result)));
        crate::admin_desk::FailuresHere {
            provider: provider.clone(),
            stamps: stamps.clone(),
            // A stream is tried the way it is played.
            upstream: relays
                .as_ref()
                .map_or_else(|| images.upstream(), |relays| relays.upstream()),
        }
    });
    let writes_failures = failures.is_some();
    // A change of the provider stops what keeps its lists, and every app hears of it: both must be here.
    let profiles = lists.as_ref().zip(live_connection.as_ref());
    let profiles = profiles.filter(|_| !left_to_node("profiles")).zip(whole);
    let profiles = profiles.map(|((lists, live), side)| {
        let (side, lists, stamps) = (side.clone(), lists.clone(), stamps.clone());
        let here =
            crate::admin_profiles::Here::new(side, lists, stamps, node.clone(), live.clone());
        crate::admin_desk::ProfilesHere {
            outside: here,
            turn: crate::admin_profiles::Turn::default(),
        }
    });
    let guides: Arc<crate::guide::Guides> = Arc::default();
    let desk = security.db().zip(secret.get().cloned());
    let desk = desk.map(|(db, secret)| {
        let given = crate::admin_desk::Given {
            db,
            secret,
            security: security.clone(),
            accounts: accounts.clone(),
            live: live_connection.clone(),
            counters: stamps.counters.clone(),
            jobs: jobs.clone(),
            settings_changed: settings_changed.clone(),
            built_in_key: built_in_key.clone(),
            node,
            news: news.clone(),
            tokens: tokens.clone(),
            figures: figures.clone(),
            overrides,
            guides: guides.clone(),
            lists: lists.clone(),
            failures,
            titles: titles_here.clone(),
            profiles,
        };
        let settings = settings_are_known(&security, &crate::admin_settings::variables());
        Desk::new(given, left_to_node, settings)
    });
    // What this start does itself; Node is told, and does the rest.
    let here = Here {
        figures: figures.is_some(),
        failures: writes_failures,
        live: live_connection.is_some(),
        jobs: jobs.is_some(),
        imdb: jobs.is_some() && !left_to_node("imdb"),
        online: fetched.is_some(),
        lists: lists.is_some(),
        titles: titles_here.is_some(),
        keeper: titles_here
            .as_ref()
            .is_some_and(|titles| titles.has_keeper()),
    };
    if let Some(alone) = &alone {
        let titles = titles_here.as_ref().zip(lists.as_ref());
        let all = titles.zip(figures.as_ref()).zip(fetched.as_ref());
        let all = all.zip(live_connection.as_ref());
        let is_whole = here.jobs && here.failures && desk.is_some();
        let Some((((_, figures), fetched), live)) = all.filter(|_| is_whole) else {
            return fail(
                "alone",
                "a part of the server did not start (the lines before say which)",
            );
        };
        alone.set(crate::alone::Later {
            figures: figures.clone(),
            keeper: keeper.clone(),
            online: fetched.lists.clone(),
            live: live.clone(),
        });
        tokens.go_alone();
        alone.renew().await;
        tokio::spawn(alone.clone().keep());
        tokio::spawn(crate::alone::print_requests(access_log.clone()));
        tokio::spawn(crate::alone::clean_up(crate::db::database_path()));
    }
    let control = Arc::new(Control {
        security: security.clone(),
        token: token_value.clone(),
        settings_changed: settings_changed.clone(),
        access_log: access_log.clone(),
        database: crate::db::database_path(),
        accounts: accounts.clone(),
        stamps: stamps.clone(),
        online: online.clone(),
        sports: sports.clone(),
        tokens: tokens.clone(),
        catalog: catalog.clone(),
        built_in_key: built_in_key.clone(),
        provider: provider.clone(),
        lists: lists.clone(),
        titles: titles_here.clone(),
        live_connection: live_connection.clone(),
        online_lists: fetched.as_ref().map(|fetched| fetched.lists.clone()),
        jobs: jobs.clone(),
        events: events.clone(),
        figures: figures.clone(),
        notices: notices.clone(),
    });
    let upstream = sockets.upstream;
    let mut child = None;
    if alone.is_none() {
        tokio::spawn(sockets.control.serve(control));
        child = match start_node(&token, &sockets.env, asks, here) {
            Ok(child) => Some(child),
            Err(error) => return fail("node_start", &error),
        };
    }
    // Held here: tokio's `wait` closes a child's stdin, and Node stops when this pipe closes.
    let pipe = child.as_mut().and_then(|child| child.stdin.take());
    if let Some(child) = &mut child
        && let Err(error) = wait_healthy(&upstream, child).await
    {
        let _ = child.kill().await;
        return fail("node_health", &error);
    }
    spawn_upkeep(
        security.clone(),
        settings_changed,
        secret.clone(),
        jobs.clone(),
    );
    tokio::spawn(notices.keep());
    let listener = match TcpListener::bind(("0.0.0.0", port)).await {
        Ok(listener) => listener,
        Err(error) => {
            if let Some(child) = &mut child {
                let _ = child.kill().await;
            }
            return fail("listen", &error.to_string());
        }
    };
    log(serde_json::json!({ "event": "front_listening", "port": port, "https": tls.is_some() }));
    if let Some(tls) = &tls {
        tokio::spawn(tls.clone().watch());
    }

    let counts = Arc::new(crate::left_to_node::Counts::default());
    count_hourly(counts.clone());
    tell_node(calls.clone(), &stamps);
    // Before the lists, which ask it to go on.
    if let Some(titles) = &titles_here {
        if let Some(lists) = &lists {
            titles.set_lists(lists.clone());
        }
        titles.start();
    }
    if let Some(lists) = &lists {
        lists.start();
    }
    if let Some(shadow) = shadow {
        tokio::spawn(shadow.run());
    }
    if let Some(fetched) = &fetched {
        tokio::spawn(tell_home_stamps(fetched.lists.clone(), calls.clone()));
    }
    let writer =
        crate::viewer_writes::Writer::new(crate::db::database_path(), stamps.counters.clone());
    if let Some(figures) = &figures {
        let _ = events.watching.set(figures.watching.clone());
    }
    {
        let calls = calls.clone();
        let call = move |message: serde_json::Value| {
            let calls = calls.clone();
            async move {
                let limit = Duration::from_secs(5);
                calls.call("/__front/stream-events", message, limit).await
            }
        };
        tokio::spawn(crate::stream_events::tell_node(events.clone(), call));
    }
    tell_outbound(
        calls.clone(),
        images.clone(),
        relays.clone(),
        provider.clone(),
        figures,
    );
    let small = (!left_to_node("small"))
        .then(|| Arc::new(crate::small_routes::Small::new(crate::db::database_path())));
    if let Some(small) = &small {
        let calls = calls.clone();
        let call = move |message: serde_json::Value| {
            let calls = calls.clone();
            async move {
                let limit = Duration::from_secs(5);
                calls.call("/__front/small-changed", message, limit).await
            }
        };
        tokio::spawn(crate::small_routes::tell_node(small.changes.clone(), call));
    }
    let library = crate::local_files::Library::new(crate::db::database_path(), Arc::default());
    // Off unless asked for (`PORTALCAST_LOCAL_HLS=rust`) until its tests have run on kiln; on without Node.
    if !left_to_node("local-hls") && crate::alone::is_rust("PORTALCAST_LOCAL_HLS") {
        // Without the titles here nobody here may write a row: Node reads and stores keyframes then.
        let store = titles_here
            .clone()
            .map(|titles| -> crate::local_hls::Store {
                Arc::new(move |read| {
                    let titles = titles.clone();
                    tokio::spawn(async move {
                        let stored = titles.answer("/titles/keyframes", &read).await;
                        if let Some(Err(why)) = stored {
                            log(serde_json::json!({ "event": "keyframes_not_stored", "why": why }));
                        }
                    });
                })
            });
        let _ = library.use_tools(crate::local_hls::Tools::new(
            crate::media_probe::Programs::default(),
            store,
        ));
    }
    let titles = (!left_to_node("titles"))
        .then(|| crate::title_open::Titles::new(crate::db::database_path(), catalog.clone()));
    let state = Arc::new(State {
        upstream,
        token: token_value,
        security: security.clone(),
        web_app: WebApp::new(),
        access_log,
        secret,
        accounts,
        stamps,
        google: crate::google::GoogleKeys::default(),
        catalog,
        discover: Arc::new(Discover::default()),
        online,
        counts: counts.clone(),
        writer,
        guides,
        sports,
        tokens: tokens.clone(),
        calls,
        news,
        lists: lists.clone(),
        fetched,
        images,
        live_portal: !left_to_node("portal-live"),
        live: (relays.is_some() && !left_to_node("live")).then(crate::live::Live::default),
        relays,
        downloads: (!left_to_node("downloads")).then(crate::downloads::Downloads::new),
        provider: provider.clone(),
        channels: (!left_to_node("channels")).then(|| {
            Arc::new(crate::channel_list::Channels::new(
                crate::db::database_path(),
            ))
        }),
        titles,
        small,
        subtitles: (!left_to_node("subtitles"))
            .then(|| crate::subtitles::Subtitles::new(crate::db::database_path(), library.clone())),
        built_in_key,
        library: (!left_to_node("library")).then_some(library),
        links: (!left_to_node("links"))
            .then(|| Arc::new(crate::play_link::PlayLinks::new(crate::db::database_path()))),
        events: events.clone(),
        live_connection,
        desk,
    });
    let channels = state.channels.clone();
    tokio::spawn(async move {
        let mut sweeps = 0_u8;
        loop {
            tokio::time::sleep(crate::stream_tokens::SWEEP_EVERY).await;
            tokens.sweep(crate::time::now_ms());
            events.sweep(crate::time::now_ms());
            if let Some(channels) = &channels {
                channels.sweep(crate::time::now_ms());
            }
            // Once an hour.
            sweeps = (sweeps + 1) % 6;
            if sweeps == 0 {
                let links = tokens.counts();
                let list = channels.as_ref().map(|c| c.counts());
                log(serde_json::json!({
                    "event": "held",
                    "links": links.tokens,
                    "ended": links.ended,
                    "reusable": links.stable,
                    "details": links.metas,
                    "channels": list.as_ref().map(|l| l.channels),
                    "channel_bytes": list.as_ref().map(|l| l.list_bytes + l.sent_bytes),
                    "channel_sets": list.as_ref().map(|l| l.sets),
                }));
            }
        }
    });
    keep_guide_ready(
        state.guides.clone(),
        state.catalog.clone(),
        state.sports.clone(),
    );
    tell_where_pictures_are(&state);
    if state.library.is_some() {
        tokio::spawn(copy_library_pictures(state.clone()));
    }
    follow_catalog(
        state.catalog.clone(),
        state.discover.clone(),
        state.stamps.clone(),
        state.online.clone(),
    );
    let answers = async {
        wait_for_facts(&state).await;
        accept_loop(listener, tls, state.clone()).await;
    };
    let code = tokio::select! {
        status = ended(&mut child) => {
            log(serde_json::json!({ "event": "node_exited", "status": status.ok().and_then(|s| s.code()) }));
            if provider.is_none() {
                return ExitCode::FAILURE;
            }
            ExitCode::FAILURE
        }
        () = answers => ExitCode::FAILURE,
        () = shutdown_signal() => ExitCode::SUCCESS,
        () = crate::launch::stop_asked() => ExitCode::SUCCESS,
    };
    let last = security.clone();
    let last = move || last.flush();
    // A playlist has no session that would have to be kept.
    let node_has = if let Some(provider) = provider.as_ref().filter(|_| asks.accounts) {
        // Before Node goes, whose questions to the provider fail from here on: the provider's session and
        // the last events.
        let last = tokio::task::spawn_blocking(last);
        let lists = async {
            if let Some(lists) = &lists {
                lists.stop().await;
            }
        };
        let titles = async {
            if let Some(titles) = &titles_here {
                titles.stop().await;
            }
        };
        let all = async { tokio::join!(titles, lists, provider.stop(), last) };
        let _ = tokio::time::timeout(LAST_WORDS, all).await;
        drop(pipe);
        NODE_STOP_TIMEOUT_THEN
    } else {
        drop(pipe);
        let _ = tokio::task::spawn_blocking(last).await;
        NODE_STOP_TIMEOUT
    };
    if let Some(event) = counts.take() {
        log(event);
    }
    if let Some(child) = &mut child
        && tokio::time::timeout(node_has, child.wait()).await.is_err()
    {
        let _ = child.kill().await;
    }
    #[cfg(unix)]
    {
        let Upstream::Socket(path) = &state.upstream;
        let _ = std::fs::remove_file(path);
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_file(dir.join("control.sock"));
            // Only an empty folder goes: one with a new name each start would stay behind.
            let _ = std::fs::remove_dir(dir);
        }
    }
    // The lock of the data folder goes last.
    drop(started);
    code
}

/// Node's end; without Node it never comes.
async fn ended(child: &mut Option<Child>) -> std::io::Result<std::process::ExitStatus> {
    match child {
        Some(child) => child.wait().await,
        None => std::future::pending().await,
    }
}

/// The titles of the catalog, when this start keeps them (title_side.rs). None: they are Node's; it is said when
/// they were to be kept here, and what is missing for it.
fn titles_kept_here(
    security: &Arc<Security>,
    secret: Option<Secret>,
    provider: Option<&Arc<crate::provider_side::Side>>,
    asks: crate::provider_side::Asks,
    calls: &NodeCalls,
    (stamps, catalog, events, tokens): (
        &Arc<Stamps>,
        &Arc<Catalog>,
        &Arc<crate::stream_events::StreamEvents>,
        &Arc<crate::stream_tokens::StreamTokens>,
    ),
) -> Option<Arc<crate::title_side::TitleSide>> {
    use crate::title_side::{Given, TitleSide, is_wanted};
    let wanted = is_wanted(asks, left_to_node).and_then(|is_wanted| {
        if is_wanted {
            settings_are_known(security, &crate::list_side::FROM_ENV)?;
            settings_are_known(security, &crate::env_file::ZONE)?;
            settings_are_known(security, &crate::admin_settings::variables())?;
        }
        Ok(is_wanted)
    });
    let made = match (wanted, secret, provider) {
        (Ok(false), ..) => Ok(None),
        (Err(why), ..) => Err(why),
        (Ok(true), Some(secret), Some(side)) => {
            let (events, tokens) = (events.clone(), tokens.clone());
            let titles = TitleSide::new(Given {
                database: crate::db::database_path(),
                security: security.clone(),
                secret,
                stamps: stamps.clone(),
                catalog: catalog.clone(),
                side: side.clone(),
                node: calls.patient(),
                // The streams of this program, and those Node sends.
                is_streaming: Arc::new(move || {
                    let (watching, now) = (events.watching.get(), crate::time::now_ms());
                    watching.is_some_and(|all| all.count(now) > 0) || tokens.are_in_use(now)
                }),
            });
            titles
                .map(Some)
                .ok_or_else(|| "the server's time zone is not known".into())
        }
        (Ok(true), ..) => Err("the server's secret or the provider is missing".into()),
    };
    let (titles, why) = match made {
        Ok(titles) => (titles, None),
        Err(why) => (None, Some(why)),
    };
    let side = if titles.is_some() { "rust" } else { "node" };
    log(serde_json::json!({ "event": "titles_kept_by", "side": side, "why": why }));
    if let Some(titles) = &titles {
        let _ = calls.titles.set(titles.clone());
    }
    titles
}

/// The provider's lists, when this start keeps them (list_side.rs). None: they are Node's; it is said when they were
/// to be kept here.
fn lists_kept_here(
    security: &Arc<Security>,
    provider: Option<&Arc<crate::provider_side::Side>>,
    asks: crate::provider_side::Asks,
    calls: &NodeCalls,
) -> Option<Arc<crate::list_side::Lists>> {
    use crate::list_side::{FROM_ENV, Lists, is_wanted};
    let wanted = is_wanted(asks).and_then(|is_wanted| {
        if is_wanted {
            settings_are_known(security, &FROM_ENV)?;
        }
        Ok(is_wanted)
    });
    let (is_here, why) = match wanted {
        Ok(is_wanted) => (is_wanted, None),
        Err(why) => (false, Some(why)),
    };
    let side = if is_here { "rust" } else { "node" };
    log(serde_json::json!({ "event": "lists_kept_by", "side": side, "why": why }));
    let provider = provider.filter(|_| is_here)?;
    let node = match calls.titles.get() {
        Some(titles) => titles.for_lists(),
        None => calls.patient(),
    };
    let database = crate::db::database_path();
    Some(Lists::new(
        provider.clone(),
        database,
        security.clone(),
        node,
    ))
}

/// Admin's figures kept here (admin_desk.rs). None: they are Node's.
fn start_figures(
    security: &Arc<Security>,
    provider: Option<&Arc<crate::provider_side::Side>>,
    live: Option<&Arc<LiveConnection>>,
    catalog: &Arc<Catalog>,
    notices: Arc<crate::notices::NoticesHere>,
    problems: Vec<String>,
) -> Option<Arc<FiguresHere>> {
    let wanted = FiguresHere::is_wanted(provider.is_some(), live.is_some());
    let wanted = wanted.and_then(|is_wanted| {
        if is_wanted {
            settings_are_known(security, &["STREAM_IDLE_TIMEOUT_MS", "LOG_LEVEL"])?;
        }
        Ok(is_wanted && !left_to_node("figures"))
    });
    match wanted {
        Ok(true) => {}
        Ok(false) => return None,
        Err(why) => {
            log(serde_json::json!({ "event": "figures_left_to_node", "why": why }));
            return None;
        }
    }
    let (security, catalog) = (security.clone(), catalog.clone());
    Some(FiguresHere::start(
        security,
        provider?.clone(),
        catalog,
        live?.clone(),
        notices,
        problems,
    ))
}

/// What is fetched here for Home and Sports, in place of Node.
#[derive(Clone)]
struct Fetched {
    lists: Arc<crate::online_lists::OnlineLists>,
    sports: Arc<crate::sports_fetch::SportsFetch>,
}

/// Starts the fetches of Home's online lists and of Sports' leagues. None: both stay Node's
/// (`RUST_LEAVE=online`, an outbound proxy or own certificates, no settings read, something of it only in
/// Node's `.env` file, or a time zone this cannot read: Home's day begins at the server's midnight, and both
/// sides must mean the same one).
fn start_online(
    security: &Arc<Security>,
    slot: &Arc<crate::home_facts::OnlineSlot>,
    sports: &Arc<crate::sports::Sports>,
) -> Option<Fetched> {
    use crate::{online_lists, sports_fetch};
    if left_to_node("online") {
        return None;
    }
    let zone = settings_are_known(security, &crate::env_file::ONLINE)
        .and_then(|()| crate::local_time::Zone::system());
    let zone = match zone {
        Ok(zone) => zone,
        Err(why) => {
            log(serde_json::json!({ "event": "online_left_to_node", "why": why }));
            return None;
        }
    };
    let database = crate::db::database_path();
    let clock: online_lists::Clock = Arc::new(crate::time::now_ms);
    let upstream = online_lists::outbound();
    let settings = security.clone();
    let config = move || {
        let settings = settings.settings();
        let now_s = i64::try_from(crate::time::now_ms() / 1000).unwrap_or(0);
        online_lists::Config {
            tmdb_key: crate::tmdb_http::Key::new(settings.text("tmdbToken")),
            chart_country: online_lists::chart_country_of(settings.text("chartCountry")),
            tz_offset_min: i32::try_from(-zone.offset(now_s) / 60).unwrap_or(0),
        }
    };
    let lists = online_lists::OnlineLists::new(
        online_lists::Parts {
            upstream: upstream.clone(),
            slot: slot.clone(),
            database: database.clone(),
            config: Arc::new(config),
            clock: clock.clone(),
            keep: database
                .parent()
                .map(|folder| folder.join("online-lists.json")),
        },
        false,
    )?;
    let (settings, names, sports) = (security.clone(), security.clone(), sports.clone());
    let skipped = crate::sports_skip::Skipped::new(database.clone());
    let fetch = sports_fetch::SportsFetch::new(
        sports_fetch::Parts {
            upstream,
            database,
            leagues: Arc::new(move || settings.settings().list("sportsLeagues").to_vec()),
            skip: Arc::new(move || {
                let names = names.settings();
                // It reads the database: not on a thread that others wait for.
                tokio::task::block_in_place(|| skipped.ids(names.list("sportsExcludedChannels")))
            }),
            sink: Arc::new(move |leagues| sports.set(leagues)),
            clock,
            gap: sports_fetch::FETCH_GAP,
        },
        false,
    )?;
    lists.start();
    fetch.start();
    Some(Fetched {
        lists,
        sports: fetch,
    })
}

/// Tells Node which online lists Home is made from: they are part of the Home version, which Node writes
/// (src/content/home.ts). Home has them by then, so the version never moves before the rows do.
async fn tell_home_stamps(lists: Arc<crate::online_lists::OnlineLists>, calls: NodeCalls) {
    let mut told = None;
    loop {
        let now = (lists.trending_stamp(), lists.charts_stamp());
        if told.as_ref() != Some(&now) {
            let message = serde_json::json!({ "trending": now.0, "charts": now.1 });
            let limit = Duration::from_secs(5);
            if calls
                .call("/__front/home-stamps", message, limit)
                .await
                .is_ok()
            {
                told = Some(now);
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Whether this process knows what an area goes by. Not when the database or the saved settings could not
/// be read at the start: the defaults are not what the admin chose (a backup folder, how many to keep). Nor
/// when one of `names` is only in Node's `.env` file. Err: why.
fn settings_are_known(security: &Security, names: &[&'static str]) -> Result<(), String> {
    if security.db().is_none() {
        return Err("the saved settings could not be read".into());
    }
    match crate::env_file::only_node_has(names) {
        Some(name) => Err(format!("{name} is only in the .env file")),
        None => Ok(()),
    }
}

/// Starts the nightly jobs (jobs.rs). None: they stay Node's.
fn start_jobs(
    security: &Arc<Security>,
    stamps: &Arc<Stamps>,
    images: &Arc<crate::image_relay::Images>,
    calls: &NodeCalls,
) -> Option<Arc<crate::jobs::Jobs>> {
    use crate::integrity::{Repair, Repaired};
    use crate::poster_prefill::Fetched;
    if let Err(why) = settings_are_known(security, &crate::env_file::ZONE)
        && !left_to_node("jobs")
    {
        log(serde_json::json!({ "event": "jobs_left_to_node", "why": why }));
        return None;
    }
    // The jobs have a thread of their own, which waits for these.
    let runtime = tokio::runtime::Handle::current();
    let security = security.clone();
    let plan = move || {
        let settings = security.settings();
        crate::jobs::Plan {
            backup_folder: settings.text("backupFolder").into(),
            backup_keep: settings.number("backupKeep"),
            image_gb: settings.number("imageCacheGb"),
            image_folder: settings.text("imageCacheFolder").into(),
            imdb_matching: settings.flag("imdbMatching"),
        }
    };
    let (stamps, images) = (stamps.clone(), images.clone());
    let (node, waits) = (calls.clone(), runtime.clone());
    let fetch = move |file: &str| {
        waits.block_on(async {
            let facts = stamps.get().and_then(|stamp| stamp.upstream.clone());
            let here = match &facts {
                Some(facts) => images.poster(file, facts).await,
                None => Err("no_stamp"),
            };
            match here {
                Ok(Some(bytes)) => Fetched::Image(bytes),
                Ok(None) => Fetched::Nothing,
                Err(_) => {
                    let message = serde_json::json!({ "file": file });
                    let limit = Duration::from_secs(30);
                    match node.ask("/__front/jobs-poster", message, limit).await {
                        Ok(said) if said["result"] != "missing" => Fetched::Saved,
                        _ => Fetched::Nothing,
                    }
                }
            }
        })
    };
    let titles = calls.titles.get().map(|titles| -> crate::jobs::TitleJobs {
        let (titles, runtime) = (titles.clone(), runtime.clone());
        Box::new(move |name| titles.job(name, &runtime))
    });
    let (imdb_node, imdb_waits) = (calls.clone(), runtime.clone());
    let imdb = move |year: i64| -> Result<String, String> {
        let database = crate::db::database_path();
        let dir = database.parent().ok_or("no data folder")?.to_path_buf();
        let program = std::env::current_exe().map_err(|e| e.to_string())?;
        let built = crate::imdb_build::run_child(&program, &dir, year, &mut |text| {
            log(serde_json::json!({ "event": "imdb_build", "progress": text }));
        })?;
        crate::imdb_build::put_in_place(&built.tmp, &dir.join("imdb.db"))
            .map_err(|e| e.to_string())?;
        log(
            serde_json::json!({ "event": "imdb_built", "written": built.written, "peakMb": built.peak_mb, "ms": built.ms }),
        );
        // Node closes its reader and runs imdb-unmatched and imdb-verify. The new index is in place already:
        // a call that fails is logged, and Node's reader opens the file again when it is next closed.
        let message = serde_json::json!({});
        let told = imdb_waits.block_on(imdb_node.ask(
            "/__front/imdb-built",
            message,
            Duration::from_secs(60),
        ));
        if let Err(why) = told {
            log(serde_json::json!({ "event": "imdb_built_not_told", "why": why }));
        }
        Ok(built.summary())
    };
    let node = calls.clone();
    let repair = move |wanted: Repair| -> Result<Repaired, String> {
        if let Some(titles) = node.titles.get() {
            return titles.repair(&wanted, &runtime);
        }
        let message = serde_json::json!({
            "orphanTags": wanted.orphan_tags,
            "nameOnlyDuplicates": wanted.name_only_duplicates,
        });
        // Large tables: this takes as long as it takes.
        let limit = Duration::from_secs(3600);
        let said = runtime.block_on(node.ask("/__front/jobs-repair", message, limit))?;
        let count = |name: &str| said[name].as_i64().unwrap_or(0);
        Ok(Repaired {
            orphan_tags: count("orphanTags"),
            name_only_duplicates: count("nameOnlyDuplicates"),
        })
    };
    crate::jobs::Jobs::start(crate::jobs::Env {
        database: crate::db::database_path(),
        plan: Box::new(plan),
        fetch: Box::new(fetch),
        repair: Box::new(repair),
        imdb: Box::new(imdb),
        imdb_here: !left_to_node("imdb"),
        titles,
    })
}

/// Right after it begins to answer, Node sends the active profile's facts and says that it takes stream
/// links made here. A film or a channel asked for before that would go to Node, which would fetch it
/// itself. Whoever connects meanwhile waits to be accepted; a second at most, for Node may never send them.
async fn wait_for_facts(state: &State) {
    let has_all = || state.stamps.envelope().is_some() && state.tokens.node_takes_part();
    let wait = async {
        while !has_all() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    if tokio::time::timeout(FACTS_WAIT, wait).await.is_err() {
        log(serde_json::json!({ "event": "front_without_facts" }));
    }
}

/// Opens the database (creating its folder, as Node does), brings its schema to Node's
/// (schema.rs) and reads the saved settings into the gate.
async fn open_database(security: &Arc<Security>, secret_slot: &Arc<OnceLock<Secret>>) {
    let security = security.clone();
    let secret_slot = secret_slot.clone();
    let opened = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let path = crate::db::database_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let conn = crate::db::open(&path).map_err(|e| e.to_string())?;
        let report = crate::schema::prepare(&conn);
        for change in &report.changes {
            log(serde_json::json!({ "event": "schema", "change": change }));
        }
        for failure in &report.failures {
            log(serde_json::json!({ "event": "schema_failed", "error": failure }));
        }
        // The server secret: a new install's secret.key is made here, so Node reads the same.
        if let Some(dir) = path.parent() {
            match crate::secret::Secret::resolve(dir) {
                Ok(secret) => {
                    log(serde_json::json!({ "event": "secret", "source": format!("{:?}", secret.source).to_lowercase() }));
                    let _ = secret_slot.set(secret);
                }
                Err(error) => log(serde_json::json!({ "event": "secret_failed", "error": error })),
            }
        }
        let key = secret_slot.get().map(crate::secret::Secret::encryption_key);
        let settings = Settings::load(&conn, key.as_ref()).map_err(|e| e.to_string())?;
        security.set_settings(settings);
        let now = crate::time::sequelize_date(crate::time::now_ms());
        if let Err(error) = crate::sign_in_page::note_set_up(&conn, &now) {
            log(serde_json::json!({ "event": "set_up_not_noted", "error": error.to_string() }));
        }
        security.attach_db(conn);
        Ok(())
    })
    .await;
    match opened {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            log(serde_json::json!({ "event": "database_unavailable", "error": error }))
        }
        Err(error) => {
            log(serde_json::json!({ "event": "database_unavailable", "error": error.to_string() }))
        }
    }
}

/// Background upkeep: events written every 2 s, counters swept every minute, settings read
/// again when Node says they changed (and every 30 s).
fn spawn_upkeep(
    security: Arc<Security>,
    settings_changed: Arc<Notify>,
    secret: Arc<OnceLock<crate::secret::Secret>>,
    jobs: Option<Arc<crate::jobs::Jobs>>,
) {
    let s = security.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tick.tick().await;
            let s = s.clone();
            let _ = tokio::task::spawn_blocking(move || s.flush()).await;
        }
    });
    let s = security.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            s.sweep();
        }
    });
    let s = security;
    tokio::spawn(async move {
        let began = std::time::Instant::now();
        let mut was_matching = s.settings().flag("imdbMatching");
        loop {
            let _ =
                tokio::time::timeout(Duration::from_secs(30), settings_changed.notified()).await;
            let s = s.clone();
            let key = secret.get().map(crate::secret::Secret::encryption_key);
            let _ = tokio::task::spawn_blocking(move || {
                let Some(db) = s.db() else { return };
                let loaded = Settings::load(&db.lock().unwrap_or_else(|e| e.into_inner()), key.as_ref());
                match loaded {
                    Ok(settings) => s.set_settings(settings),
                    Err(error) => log(serde_json::json!({ "event": "settings_unreadable", "error": error.to_string() })),
                }
            })
            .await;
            // No IMDb index and matching on: jobs.rs says when one is built.
            if let Some(jobs) = jobs.clone() {
                let (up, mut seen) = (began.elapsed(), was_matching);
                let looked = tokio::task::spawn_blocking(move || {
                    jobs.imdb_looked_at(&mut seen, up);
                    seen
                });
                was_matching = looked.await.unwrap_or(was_matching);
            }
        }
    });
}

/// Keeps the newest catalog snapshot file open while Node's in-memory catalog is on (its
/// answer stamp then carries a catalog version); without it nothing logs catalog changes.
/// Makes the TV guide ahead of the first viewer, a minute after the start and whenever Node has stored
/// a new one: it takes seconds for a big one (`guide_made`). Then the hour's games of Sports.
fn keep_guide_ready(
    guides: Arc<crate::guide::Guides>,
    catalog: Arc<Catalog>,
    sports: Arc<crate::sports::Sports>,
) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let (guides, catalog) = (guides.clone(), catalog.clone());
            let sports = sports.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(conn) = catalog.open() {
                    let now = crate::time::now_ms();
                    if let crate::guide::Current::Ready(guide) = guides.current(&conn, now) {
                        sports.warm(&*guide, i64::try_from(now).unwrap_or(0));
                    }
                }
            })
            .await;
        }
    });
}

/// How often it is asked whether a library was read. Less than a disk takes to fall asleep.
const SCAN_LOOK: Duration = Duration::from_secs(5 * 60);
/// The first pause before a pass comes again; it doubles, up to a day.
const PICTURES_AGAIN: Duration = Duration::from_secs(3600);

/// Makes the copies of My Library's pictures that are missing, at night, and after a scan what is new. The scan may
/// be Node's or Rust's, by the night or by hand: the library's row says when it ended, for all of them.
async fn copy_library_pictures(state: Arc<State>) {
    use crate::local_images::{Pace, is_night, why_not};
    let zone = crate::local_time::Zone::here();
    let is_night = move || {
        let now = i64::try_from(crate::time::now_ms()).unwrap_or(0);
        is_night(zone.fields(now).hour)
    };
    let pace = Pace {
        is_night: &is_night,
        say: &log,
    };
    let (mut done, mut is_left, mut said) = (None, false, None);
    // When a pass that found a disk or Jellyfin away comes again: seldom, for it may start a disk.
    let (mut again, mut pause) = (None::<std::time::Instant>, PICTURES_AGAIN);
    loop {
        tokio::time::sleep(SCAN_LOOK).await;
        let Some(library) = &state.library else {
            return;
        };
        let Ok(scan) = library.last_scan().await else {
            continue;
        };
        let is_on = state.security.settings().number("imageCacheGb") > 0.0;
        let facts = state.stamps.get().and_then(|stamp| stamp.upstream.clone());
        let secret = state.secret.get();
        let why = why_not(is_on, scan.is_some(), secret.is_some(), facts.is_some());
        if why != said {
            if let Some(why) = why {
                log(serde_json::json!({ "event": "library_pictures_wait", "why": why }));
            }
            said = why;
        }
        let (None, Some(facts), Some(secret)) = (why, facts, secret) else {
            continue;
        };
        let is_new = scan != done;
        let is_time = again.is_none_or(|at| at <= std::time::Instant::now());
        if !is_new && !(is_left && is_time && is_night()) {
            continue;
        }
        let config = library_config(&state);
        match library.make_ahead(&config, &facts, secret, &pace).await {
            Ok(pass) => {
                again = pass.is_away.then(|| std::time::Instant::now() + pause);
                pause = if pass.is_away {
                    (pause * 2).min(24 * PICTURES_AGAIN)
                } else {
                    PICTURES_AGAIN
                };
                (done, is_left) = (scan, pass.left > 0);
            }
            Err(why) => {
                log(serde_json::json!({ "event": "library_pictures_not_made", "why": why }));
            }
        }
    }
}

/// Says once that the picture cache is on another disk than the data folder.
fn tell_where_pictures_are(state: &State) {
    use portalcast_base::disk;
    let database = crate::db::database_path();
    let settings = state.security.settings();
    let pictures = settings.text("imageCacheFolder");
    let pictures = portalcast_media::image_cache::folder(pictures, &database);
    // A sleeping disk may have to start for this: nothing waits for it.
    tokio::task::spawn_blocking(move || {
        let data = database.parent().unwrap_or(std::path::Path::new("."));
        if let Some(line) = disk::pictures_elsewhere(&pictures, data, disk::device) {
            log(line);
        }
    });
}

fn follow_catalog(
    catalog: Arc<Catalog>,
    discover: Arc<Discover>,
    stamps: Arc<Stamps>,
    online: Arc<crate::home_facts::OnlineSlot>,
) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(CATALOG_LOOK);
        loop {
            tick.tick().await;
            let stamp = stamps.get().filter(|s| s.catalog_version.is_some());
            let (catalog, discover) = (catalog.clone(), discover.clone());
            let online = online.get();
            let looked = tokio::task::spawn_blocking(move || {
                let Some(stamp) = stamp else {
                    catalog.close();
                    discover.close();
                    return Ok(None);
                };
                let opened = catalog.refresh();
                // Title words Rust cannot apply exactly: Discover stays with Node.
                match &stamp.title_words {
                    Some(words) => {
                        for (what, bytes) in discover.refresh(&catalog, words.as_ref(), online.as_ref()) {
                            log(serde_json::json!({ "event": "made", "what": what, "bytes": bytes }));
                        }
                    }
                    None => discover.close(),
                }
                opened
            })
            .await;
            match looked {
                Ok(Ok(Some(version))) => {
                    log(serde_json::json!({ "event": "catalog_opened", "version": version }))
                }
                Ok(Err(error)) => {
                    log(serde_json::json!({ "event": "catalog_unusable", "error": error }))
                }
                _ => {}
            }
        }
    });
}

/// Calls from here to Node (`/__front/...`), on its socket.
#[derive(Clone)]
struct NodeCalls {
    upstream: Upstream,
    token: HeaderValue,
    /// The provider, when it is asked from here and not by Node.
    provider: Option<Arc<crate::provider_side::Side>>,
    /// The titles, when they are kept here: what is asked about them is not Node's to answer.
    titles: Arc<OnceLock<Arc<crate::title_side::TitleSide>>>,
    /// There is no Node (alone.rs): what it would have answered.
    alone: Option<Arc<crate::alone::Alone>>,
}

impl NodeCalls {
    /// For what waits for the database in Node.
    fn patient(&self) -> crate::list_side::Call {
        let calls = self.clone();
        Arc::new(move |path, message| {
            let calls = calls.clone();
            Box::pin(async move { calls.ask(path, message, Duration::from_secs(60)).await })
        })
    }

    /// The way to the provider.
    fn door(&self) -> crate::provider_side::Doors<NodeCalls> {
        crate::provider_side::Doors {
            node: crate::provider_door::Door(self.clone()),
            side: self.provider.clone(),
        }
    }

    /// Posts `message` and waits for Node's 200, at most `limit`.
    async fn call(
        &self,
        path: &str,
        message: serde_json::Value,
        limit: Duration,
    ) -> Result<(), String> {
        self.ask(path, message, limit).await.map(|_| ())
    }

    /// The same, with what Node answered.
    async fn ask(
        &self,
        path: &str,
        message: serde_json::Value,
        limit: Duration,
    ) -> Result<serde_json::Value, String> {
        let text = self.text(path, message, limit, 1024 * 1024).await?;
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    /// The answer as Node wrote it, at most `most` bytes.
    async fn text(
        &self,
        path: &str,
        message: serde_json::Value,
        limit: Duration,
        most: usize,
    ) -> Result<String, String> {
        if let Some(alone) = &self.alone {
            let said = alone.answer(path, &message).await;
            if let Some(titles) = self.titles.get()
                && let Some(answer) = titles.without_node(path, &message).await
            {
                return Ok(answer);
            }
            return said.map(|said| said.to_string());
        }
        let text = message.to_string();
        let request = Request::post(path)
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, text.len())
            .header(FRONT, self.token.clone())
            .header(CALL, self.token.clone())
            .body(
                http_body_util::Full::new(bytes::Bytes::from(text))
                    .map_err(|never| match never {})
                    .boxed_unsync(),
            )
            .map_err(|e| e.to_string())?;
        let answered = async {
            let response = send(&self.upstream, request)
                .await
                .map_err(|e| e.to_string())?;
            if response.status() != StatusCode::OK {
                return Err(response.status().to_string());
            }
            let body = http_body_util::Limited::new(response.into_body(), most);
            let bytes = body.collect().await.map_err(|e| e.to_string())?.to_bytes();
            String::from_utf8(bytes.to_vec()).map_err(|e| e.to_string())
        };
        tokio::time::timeout(limit, answered)
            .await
            .map_err(|_| "no answer in time".to_string())?
    }
}

impl crate::live_portal::PortalCalls for NodeCalls {
    async fn ask_node(
        &self,
        path: &'static str,
        message: serde_json::Value,
        limit: Duration,
    ) -> Result<serde_json::Value, String> {
        if let Some(titles) = self.titles.get()
            && path == "/__front/title-gone"
        {
            // As Node takes it: only for an answer that held nothing (src/infra/titleCalls.ts).
            let is_hidden = message["titles"] == 0 && titles.gone(&message, false).await;
            return Ok(serde_json::json!({ "ok": is_hidden }));
        }
        if let Some(provider) = &self.provider {
            let here = tokio::time::timeout(limit, provider.live_call(path, &message)).await;
            if let Some(answer) = here.map_err(|_| "no answer in time".to_string())? {
                return answer;
            }
        }
        self.ask(path, message, limit).await
    }
}

/// A long show's episode list is a few MB.
const PROVIDER_ANSWER: usize = 32 * 1024 * 1024;

impl crate::provider_door::AskText for NodeCalls {
    async fn ask_text(
        &self,
        path: &'static str,
        message: serde_json::Value,
        limit: Duration,
    ) -> Result<String, String> {
        if path == crate::provider_door::PATH
            && let Some(titles) = self.titles.get()
            && let Some(said) = titles.of_tmdb(&message).await
        {
            return said;
        }
        self.text(path, message, limit, PROVIDER_ANSWER).await
    }
}

impl crate::sports::Wanted for NodeCalls {
    async fn wanted(&self, slugs: &[String]) {
        let message = serde_json::json!({ "slugs": slugs });
        let _ = self
            .call("/__front/sports-wanted", message, Duration::from_secs(10))
            .await;
    }

    fn touch(&self, slugs: Vec<String>) {
        let calls = self.clone();
        tokio::spawn(async move { calls.wanted(&slugs).await });
    }
}

/// `RUST_LEAVE=relays,playlists`: the areas this start leaves to Node.
fn left_to_node(area: &str) -> bool {
    std::env::var("RUST_LEAVE").is_ok_and(|list| list.split(',').any(|a| a.trim() == area))
}

/// The images kept in memory and being sent, together.
const IMAGES_IN_MEMORY: usize = 64 * 1024 * 1024;

/// What images and streams asked of the provider and others, for the counts and the portal check: ours, or Node's
/// (services/outboundTraffic.ts).
fn tell_outbound(
    calls: NodeCalls,
    images: Arc<crate::image_relay::Images>,
    relays: Option<Arc<crate::stream_relay::Relays>>,
    provider: Option<Arc<crate::provider_side::Side>>,
    figures: Option<Arc<FiguresHere>>,
) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let streams = relays.as_ref().and_then(|r| r.outbound());
            let asked = provider.iter().flat_map(|provider| provider.outbound());
            let messages: Vec<_> = images
                .outbound()
                .into_iter()
                .chain(streams)
                .chain(asked)
                .collect();
            for message in messages {
                if let Some(figures) = &figures {
                    figures.noted(&message);
                    continue;
                }
                let limit = Duration::from_secs(5);
                let _ = calls.call("/__front/outbound", message, limit).await;
            }
        }
    });
}

/// Tells Node what was written here for viewers, until it answers (home_version.rs).
fn tell_node(calls: NodeCalls, stamps: &Stamps) {
    let call = move |message: serde_json::Value| {
        let calls = calls.clone();
        async move {
            let limit = Duration::from_secs(5);
            calls.call("/__front/viewer-changed", message, limit).await
        }
    };
    tokio::spawn(crate::home_version::tell_node(
        stamps.counters.clone(),
        call,
    ));
}

/// How often Rust answered and what it left to Node (left_to_node.rs), an hour at a time.
fn count_hourly(counts: Arc<crate::left_to_node::Counts>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            if let Some(event) = counts.take() {
                log(event);
            }
        }
    });
}

/// HTTPS installs without `PORTALCAST_TLS=rust`: Node keeps the public port and serves TLS itself, as before the
/// front door.
async fn node_alone() -> ExitCode {
    log(
        serde_json::json!({ "event": "front_skipped", "reason": "TLS_CERT_PATH is set: Node serves HTTPS itself" }),
    );
    let mut child = match Command::new(node_binary())
        .arg(node_entry())
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return fail("node_start", &format!("cannot start Node: {error}")),
    };
    tokio::select! {
        status = child.wait() => match status.ok().and_then(|s| s.code()) {
            Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            None => ExitCode::FAILURE,
        },
        () = shutdown_signal() => {
            let _ = child.kill().await;
            ExitCode::SUCCESS
        }
    }
}

fn new_token() -> Result<String, String> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| e.to_string())?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

async fn accept_loop(listener: TcpListener, tls: Option<Arc<Tls>>, state: Arc<State>) {
    loop {
        let (stream, address) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(_) => {
                // Out of file descriptors or similar: back off instead of spinning.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let peer = address.ip().to_canonical();
        let (state, tls) = (state.clone(), tls.clone());
        tokio::spawn(async move {
            match tls {
                None => answer_on(stream, state, peer).await,
                Some(tls) => {
                    if let Some(stream) = tls.accept(stream, peer).await {
                        answer_on(stream, state, peer).await;
                    }
                }
            }
        });
    }
}

/// Answers the requests of one connection until it ends.
async fn answer_on<T>(stream: T, state: Arc<State>, peer: IpAddr)
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |mut request: Request<Incoming>| {
        let state = state.clone();
        async move {
            if !is_readable(&request) {
                return Ok(unreadable(&request, &state, peer));
            }
            if let Some(uri) = routed(request.uri()) {
                // Its own line has the path as it is read.
                let client = client_of(request.headers(), &state.security, peer);
                let (method, sent) = (request.method(), request.uri().path());
                let line = format!("{client}: {method} {sent} is read as {}", uri.path());
                state.access_log.line(line);
                *request.uri_mut() = uri;
            }
            let link = crate::stream_tokens::RequestLine {
                method: request.method(),
                path: request.uri().path(),
                query: request.uri().query(),
            };
            let link = link.token();
            let mut response = forward(request, &state, peer).await;
            // Whoever answered: what is open on a link ends with its viewer's links.
            if let Some(link) = link {
                response = state.tokens.hold(&link, response);
            }
            Ok::<_, std::convert::Infallible>(response)
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_buf_size(MAX_HEADER_BYTES)
        .keep_alive(true)
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn unavailable() -> Response<Body> {
    let mut response = Response::new(body::empty());
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

/// Headers that describe one connection, not the message, and so are never forwarded.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let listed: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in listed {
        // Who asks, for what: no sender may have these dropped on the way.
        let is_kept = name == header::HOST
            || name == header::AUTHORIZATION
            || name.as_str().starts_with("x-forwarded-");
        if !is_kept {
            headers.remove(name);
        }
    }
    for name in [
        header::CONNECTION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
        header::PROXY_AUTHORIZATION,
        header::PROXY_AUTHENTICATE,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
    headers.remove("proxy-connection");
}

/// The protocol a request asks to switch to (`Connection: upgrade` + `Upgrade: websocket`).
fn upgrade_of(headers: &HeaderMap) -> Option<HeaderValue> {
    let asks = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    if asks {
        headers.get(header::UPGRADE).cloned()
    } else {
        None
    }
}

/// The headers Node receives: the client's, without connection-only ones and without any
/// front-door header the client sent, plus the address we saw and the token that vouches for it.
fn upstream_headers(
    headers: &mut HeaderMap,
    token: &HeaderValue,
    peer: IpAddr,
    upgrade: Option<HeaderValue>,
    gate: Gate,
) {
    strip_hop_by_hop(headers);
    headers.remove(&FRONT);
    headers.remove(&PEER);
    headers.remove(&GATE);
    headers.remove(&ACCESS);
    headers.remove(&ROLE);
    headers.remove(&CALL);
    headers.remove(crate::stream_tokens::STREAM_HEADER);
    if let Some(decision) = gate.header() {
        headers.insert(GATE, HeaderValue::from_static(decision));
    }
    if let Some(protocol) = upgrade {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, protocol);
    }
    headers.insert(FRONT, token.clone());
    if let Ok(value) = HeaderValue::from_str(&peer.to_string()) {
        headers.insert(PEER, value);
    }
}

/// A path that can be read one way only, and a host that is one: nothing behind this has to guess.
fn is_readable<B>(request: &Request<B>) -> bool {
    let path = request.uri().path();
    let mut hosts = request.headers().get_all(header::HOST).iter();
    path.starts_with('/')
        && crate::query::has_whole_codes(path)
        && hosts.all(|host| match host.to_str().map(str::trim) {
            Ok("") => true,
            Ok(host) => url::Url::parse(&format!("http://{}/", without_zone(host))).is_ok(),
            Err(_) => false,
        })
}

/// `[fe80::1%25eth0]:3000` without the interface: a browser sends it with a link-local address, and no URL has one.
fn without_zone(host: &str) -> std::borrow::Cow<'_, str> {
    let zone = host
        .split_once('%')
        .filter(|(address, _)| address.starts_with('[') && !address.contains(']'))
        .and_then(|(address, zone)| Some((address, zone.split_once(']')?.1)));
    zone.map_or(host.into(), |(address, rest)| {
        format!("{address}]{rest}").into()
    })
}

/// The answer to a request that is not `is_readable`, with its line in the access log. A `%` that starts no code
/// counts towards a ban, as in a query (hygiene.rs).
fn unreadable<B>(request: &Request<B>, state: &State, peer: IpAddr) -> Response<Body> {
    let client = client_of(request.headers(), &state.security, peer);
    let (method, sent) = (request.method(), request.uri().path());
    let path = printable(sent);
    let query = logged_query(request.uri().query());
    state
        .access_log
        .line(format!("{client}: {method} {path}{query} --> 400"));
    if !crate::query::has_whole_codes(sent) {
        let agent = request.headers().get(header::USER_AGENT);
        state.security.record(crate::security::Event {
            kind: "suspicious_request".into(),
            ip: client,
            path: Some(path),
            detail: Some("malformed percent-encoding".into()),
            user_agent: agent.and_then(|v| v.to_str().ok()).map(String::from),
            ..crate::security::Event::default()
        });
    }
    let mut response = Response::new(body::empty());
    *response.status_mut() = StatusCode::BAD_REQUEST;
    response
}

/// Text for the logs of a request that nobody can read: whatever is not printable ASCII as `%` and its code.
fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'!'..=b'~' => out.push(char::from(byte)),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Whom a request counts for, in the limits, the bans and the access log: whoever connected, or whom a trusted proxy
/// names (client_ip.rs). From anybody else the header says nothing.
fn client_of(headers: &HeaderMap, security: &Security, peer: IpAddr) -> String {
    let forwarded = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok());
    security.client_ip(&peer.to_string(), forwarded)
}

/// The target with the path as Node's router reads it (`routed_path`), when that is another one.
fn routed(uri: &hyper::Uri) -> Option<hyper::Uri> {
    let path = crate::query::routed_path(uri.path());
    if path == uri.path() {
        return None;
    }
    let target = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.into_owned(),
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(target.parse().ok()?);
    hyper::Uri::from_parts(parts).ok()
}

/// The path hapi finds its route by, and the target as the checks for hostile requests read it (the URL parser's form:
/// dot segments resolved, non-ASCII percent-encoded). None for a target that is no path.
fn parsed_target(target: &str) -> Option<(String, String)> {
    if !target.starts_with('/') {
        return None;
    }
    let sent = target.split_once('?').map_or(target, |(path, _)| path);
    let path = crate::query::routed_path(sent).into_owned();
    // The whole address, not joined to one: `//x` and `/\x` would name another host.
    let raw = match url::Url::parse(&format!("http://localhost{target}")) {
        Ok(url) => match url.query() {
            Some(q) if !q.is_empty() => format!("{}?{q}", url.path()),
            _ => url.path().to_string(),
        },
        Err(_) => target.to_string(),
    };
    Some((path, raw))
}

/// The gate's decision for one request. socket.io's requests never reached hapi's checks
/// (engine.io answers them first), so they pass here too.
/// What the gates read from a request: hapi's path, the client address, the user agent.
struct Seen {
    path: String,
    ip: String,
    agent: Option<String>,
}

fn decide(request: &Request<Incoming>, security: &Security, client: &str) -> (Gate, Option<Seen>) {
    let target = request.uri().path_and_query().map_or("/", |p| p.as_str());
    let Some((path, raw)) = parsed_target(target) else {
        return (Gate::Pass, None);
    };
    if path.starts_with(crate::live_connection::PATH) {
        return (Gate::Pass, None);
    }
    let ip = client.to_string();
    let agent = request
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let gate = security.gate(request.method().as_str(), &path, &raw, agent, &ip);
    let agent = agent.map(String::from);
    (gate, Some(Seen { path, ip, agent }))
}

/// The route gate's decision (route_gate.rs), with its events recorded. None leaves the
/// decision to Node: CORS preflights, no secret or database, an unreadable header.
async fn route_access(request: &Request<Incoming>, seen: &Seen, state: &State) -> Option<Decision> {
    if request.method() == hyper::Method::OPTIONS {
        return None;
    }
    let secret = state.secret.get()?;
    let db = state.security.db()?;
    let authorization = match request.headers().get(header::AUTHORIZATION) {
        Some(value) => Some(value.to_str().ok()?),
        None => None,
    };
    let now = crate::time::now_ms();
    let now_s = now / 1000;
    // The account the token names, from the minute's cache or the database.
    let id = if crate::route_gate::is_open_path(&seen.path) {
        None
    } else {
        secret
            .check_bearer(authorization, now_s)
            .and_then(|user| user.get("userId").and_then(serde_json::Value::as_i64))
    };
    let account = match id {
        None => None,
        Some(id) => match state.accounts.cached(id, now) {
            Some(account) => account,
            None => {
                let (accounts, db) = (state.accounts.clone(), db.clone());
                tokio::task::spawn_blocking(move || {
                    let conn = db.lock().unwrap_or_else(|e| e.into_inner());
                    accounts.load(&conn, id, now)
                })
                .await
                .ok()?
                .ok()?
            }
        },
    };
    let decision = crate::route_gate::decide(
        request.method().as_str(),
        &seen.path,
        authorization,
        secret,
        now_s,
        |_| account.clone(),
    );
    let event = |kind: &str, user_id: Option<i64>, detail: Option<String>| crate::security::Event {
        kind: kind.into(),
        ip: seen.ip.clone(),
        user_id,
        path: Some(seen.path.clone()),
        detail,
        user_agent: seen.agent.clone(),
    };
    match &decision {
        Decision::Unauthorized {
            event: Some((kind, user_id)),
        } => state.security.record(event(kind, *user_id, None)),
        Decision::Forbidden { detail, user_id } => {
            state
                .security
                .record(event("forbidden", *user_id, Some(detail.clone())))
        }
        // The app has the answer its tokens came in.
        Decision::Allowed { user } => state.accounts.note_use(user, db),
        _ => {}
    }
    Some(decision)
}

/// Answers a request of the live connection, upgrades to a WebSocket included. None of them has a line in
/// the access log (live_connection.rs says why).
async fn live_answer(
    request: Request<Incoming>,
    live: &LiveConnection,
    security: &Security,
    peer: IpAddr,
) -> Response<Body> {
    let (parts, incoming) = request.into_parts();
    let client = client_of(&parts.headers, security, peer);
    let from = Asker {
        peer,
        client: &client,
        is_banned: security.is_banned(&client),
    };
    let body: Body = incoming
        .map_err(|e: hyper::Error| -> BoxError { Box::new(e) })
        .boxed_unsync();
    live.answer(&parts, body, from).await
}

/// The provider's lists fetched again (list_routes.rs), for whom the route gate let through. None: the server ends.
async fn lists_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    lists: &Arc<crate::list_side::Lists>,
    peer: IpAddr,
    asked: crate::list_routes::Asked,
) -> Option<Response<Body>> {
    let said = lists.route(asked).await?;
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let asked = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    let status = StatusCode::from_u16(said.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let stamp = state.stamps.get();
    Some(if status.is_redirection() {
        crate::api::moved(&asked, stamp.as_ref(), &said.body)
    } else {
        crate::api::answer(&asked, stamp.as_ref(), status, said.body)
    })
}

/// Who asks an Admin route. The recovery password's token is an admin's that names no user; one that names
/// something else than an account's number is nobody's (None), and never passes for it.
fn admin_of(user: &serde_json::Value, seen: &Seen) -> Option<crate::admin::Admin> {
    let id = match user.get("userId") {
        None if user["role"] == "admin" => None,
        named => Some(named?.as_i64()?),
    };
    Some(crate::admin::Admin {
        user: id,
        ip: seen.ip.clone(),
        agent: seen.agent.clone(),
    })
}

/// Whether the body of a request to an Admin route may be read here, by what its headers declare: none, or JSON
/// of at most `most` bytes. Without a length (chunked, or no body) it is read up to `most` and no further
/// (`whole_body_within`), as Node reads it.
fn admin_body_is_read_here(parts: &hyper::http::request::Parts, most: usize) -> bool {
    let h = &parts.headers;
    let identity = |name| {
        h.get_all(name).iter().all(|v| {
            v.to_str()
                .is_ok_and(|v| v.trim().eq_ignore_ascii_case("identity"))
        })
    };
    let chunked = h.get_all(header::TRANSFER_ENCODING).iter().count() == 1
        && h.get(header::TRANSFER_ENCODING).is_some_and(|v| {
            v.to_str()
                .is_ok_and(|v| v.trim().eq_ignore_ascii_case("chunked"))
        });
    if !identity(header::CONTENT_ENCODING)
        || !(chunked || !h.contains_key(header::TRANSFER_ENCODING))
    {
        return false;
    }
    let Some(length) = h.get(header::CONTENT_LENGTH) else {
        return true;
    };
    let length = length.to_str().ok().and_then(|n| n.parse::<usize>().ok());
    length.is_some_and(|n| n == 0 || (admin_body_is_json(h) && n <= most))
}

fn admin_body_is_json(h: &HeaderMap) -> bool {
    let kind = h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let kind = kind.and_then(|kind| kind.split(';').next());
    kind.is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
}

/// An Admin route (admin_desk.rs), for an admin the route gate let through. None: left to Node, with the body as it
/// was.
async fn admin_answer(
    parts: &hyper::http::request::Parts,
    body: &mut Body,
    state: &State,
    peer: IpAddr,
    (seen, user): (&Seen, &serde_json::Value),
    (desk, area): (&Arc<Desk>, &'static str),
) -> Option<Response<Body>> {
    let route = match area {
        "settings" => "admin settings",
        "users" => "admin users",
        "failures" => "admin broken streams",
        "content" => "admin content",
        "titles-admin" => "admin titles",
        "profiles" => "admin profiles",
        _ => "admin figures",
    };
    let who = admin_of(user, seen);
    let settings = state.security.settings();
    let origin = crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers);
    // Only what is stored about titles shows it.
    if area == "titles-admin" && origin.is_none() {
        let message = "Bad request";
        return Some(sent_away(
            parts,
            state,
            peer,
            StatusCode::BAD_REQUEST,
            message,
        ));
    }
    let origin = origin.unwrap_or_default();
    let started = std::time::Instant::now();
    if crate::admin_titles::is_upload(&parts.method, parts.uri.path()) && area == "titles-admin" {
        let (path, kind) = (
            parts.uri.path().to_string(),
            parts.headers.get(header::CONTENT_TYPE),
        );
        let kind = kind.and_then(|kind| kind.to_str().ok()).map(String::from);
        let body = std::mem::replace(body, body::empty());
        let viewer = who.as_ref().and_then(|who| Some(who.user?.to_string()));
        let made = match who {
            Some(who) => desk.upload(path, kind, body, who, origin).await,
            None => (403, crate::api::error("Forbidden")),
        };
        return Some(admin_response(
            parts, state, peer, route, viewer, started, made,
        ));
    }
    let most = if matches!(area, "content" | "profiles") {
        MAX_CONTENT_BODY
    } else {
        MAX_ANSWERED_BODY
    };
    let is_ours = matches!(area, "users" | "titles-admin" | "profiles");
    let is_ours = is_ours || state.calls.alone.is_some();
    if !admin_body_is_read_here(parts, most) {
        if is_ours {
            // Not Node's: it would let the last admin go, it does not write titles now, and it does not take the
            // provider while it is taken here.
            let message = "Send JSON";
            return Some(sent_away(
                parts,
                state,
                peer,
                StatusCode::BAD_REQUEST,
                message,
            ));
        }
        state.counts.left(route, "shape");
        return None;
    }
    let taken = std::mem::replace(body, body::empty());
    let read = match admin_body_within(taken, most, HASHED_BODY_WITHIN).await {
        Ok(read) => read,
        Err(status) => {
            let message = match status {
                StatusCode::PAYLOAD_TOO_LARGE => "Payload Too Large",
                StatusCode::REQUEST_TIMEOUT => "Request Timeout",
                _ => "Bad request",
            };
            return Some(sent_away(parts, state, peer, status, message));
        }
    };
    // A body that came without a length is judged once it is here, as one with a length is before.
    if !read.is_empty() && !admin_body_is_json(&parts.headers) {
        if is_ours {
            let message = "Send JSON";
            return Some(sent_away(
                parts,
                state,
                peer,
                StatusCode::BAD_REQUEST,
                message,
            ));
        }
        state.counts.left(route, "shape");
        *body = http_body_util::Full::new(read)
            .map_err(|never| match never {})
            .boxed_unsync();
        return None;
    }
    let viewer = who.as_ref().and_then(|who| Some(who.user?.to_string()));
    // Node reads a body of any method as JSON before the route sees it: invalid, and nothing is done.
    if let Err(said) = crate::admin_settings::json_in(&read) {
        let made = (said.status, said.json);
        return Some(admin_response(
            parts, state, peer, route, viewer, started, made,
        ));
    }
    let asked = crate::admin_settings::Asked {
        method: parts.method.clone(),
        path: parts.uri.path().to_string(),
        query: parts.uri.query().map(String::from),
        body: read.clone(),
    };
    let (status, json) = match who {
        Some(who) => desk.answer(area, asked, who, origin).await,
        None => (403, crate::api::error("Forbidden")),
    };
    if status == crate::stream_failures::NOT_HERE {
        state.counts.left(route, "odd_value");
        *body = http_body_util::Full::new(read)
            .map_err(|never| match never {})
            .boxed_unsync();
        return None;
    }
    let made = (status, json);
    Some(admin_response(
        parts, state, peer, route, viewer, started, made,
    ))
}

/// An Admin answer as it goes out, with its line in the access log.
fn admin_response(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    route: &'static str,
    viewer: Option<String>,
    started: std::time::Instant,
    (status, json): (u16, String),
) -> Response<Body> {
    let proto = parts.headers.get("x-forwarded-proto");
    let asked = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state
            .security
            .secure_request(&peer.to_string(), proto.and_then(|v| v.to_str().ok())),
    };
    let stamp = state.stamps.get().map(|s| s.for_viewer(viewer.as_deref()));
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let response = crate::api::answer(&asked, stamp.as_ref(), status, json);
    let took = started.elapsed().as_millis();
    let client = client_of(&parts.headers, &state.security, peer);
    state.access_log.line(format!(
        "{client}: {} {}{} --> {} ({took} ms)",
        parts.method,
        parts.uri.path(),
        logged_query(parts.uri.query()),
        response.status().as_u16(),
    ));
    state.counts.answered(route, took);
    response
}

/// A step of `forward` whose type says that it may change threads: the compiler cannot work that out for
/// the borrows of all steps together ("implementation of Send is not general enough").
type Sendable<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

async fn forward(mut request: Request<Incoming>, state: &State, peer: IpAddr) -> Response<Body> {
    if let Some(live) = &state.live_connection {
        let target = request.uri().path_and_query().map_or("/", |p| p.as_str());
        let is_live = parsed_target(target)
            .is_some_and(|(path, _)| path.starts_with(crate::live_connection::PATH));
        if is_live {
            // Boxed, so that no other request's future has to have room for this one.
            return Box::pin(live_answer(request, live, &state.security, peer)).await;
        }
    }
    let client = client_of(request.headers(), &state.security, peer);
    let (gate, seen) = decide(&request, &state.security, &client);
    if gate == Gate::Pass
        && let Some(response) = web_app(&request, state, peer, &client)
    {
        return response;
    }
    let access = match &seen {
        Some(seen) if gate == Gate::Pass => route_access(&request, seen, state).await,
        _ => None,
    };
    let upgrade = upgrade_of(request.headers());
    let client_side = upgrade.as_ref().map(|_| hyper::upgrade::on(&mut request));
    let (mut parts, incoming) = request.into_parts();
    let mut outgoing_body: Body = incoming
        .map_err(|e: hyper::Error| -> BoxError { Box::new(e) })
        .boxed_unsync();
    // Why an area here left the request: without Node that is the answer (alone.rs `answer_to`).
    let mut why: Option<&'static str> = None;
    if state.calls.alone.is_some()
        && matches!(access, Some(Decision::Allowed { .. } | Decision::Open))
        && comes_in_pieces(&parts)
    {
        // The routes here want to know how long a body is; Node read such a one to its end.
        let body = std::mem::replace(&mut outgoing_body, body::empty());
        let read: Sendable<_> = Box::pin(admin_body_within(
            body,
            MAX_CONTENT_BODY,
            HASHED_BODY_WITHIN,
        ));
        let bytes = match read.await {
            Ok(bytes) => bytes,
            Err(status) => {
                let message = status.canonical_reason().unwrap_or_default();
                return logged_away(&parts, state, peer, status, message);
            }
        };
        parts.headers.remove(header::TRANSFER_ENCODING);
        parts
            .headers
            .insert(header::CONTENT_LENGTH, bytes.len().into());
        outgoing_body = http_body_util::Full::new(bytes)
            .map_err(|never| match never {})
            .boxed_unsync();
    }
    // Routes answered here (auth.rs), for requests they handle exactly as Node would. Approving
    // a pairing code is open to the gate: the handler checks the token itself (authCheck: its
    // signature and expiry), and a caller without a valid one is left to Node.
    let signed_in_as = if parts.uri.path() == "/api/auth/device/authorize" {
        state.secret.get().and_then(|s| {
            let authorization = parts.headers.get(header::AUTHORIZATION)?.to_str().ok();
            s.check_bearer(authorization, crate::time::now_ms() / 1000)?
                .get("userId")?
                .as_i64()
        })
    } else if let Some(Decision::Allowed { user }) = &access {
        // The gate checked the token and that the account is live.
        user.get("userId").and_then(serde_json::Value::as_i64)
    } else {
        None
    };
    let gate_ok = if ANSWERED_GET.contains(&parts.uri.path()) || discover_asked(&parts).is_some() {
        matches!(access, Some(Decision::Allowed { .. })) && signed_in_as.is_some()
    } else {
        matches!(access, Some(Decision::Open))
            && (parts.uri.path() != "/api/auth/device/authorize" || signed_in_as.is_some())
    };
    if let (Some(subtitles), Some(Decision::Allowed { user }), Some(seen)) =
        (&state.subtitles, &access, &seen)
        && gate == Gate::Pass
        && let Some(asked) = crate::subtitles::Asked::read(&parts.method, parts.uri.path())
    {
        if asked.is_read_here(&parts.headers) {
            let started = std::time::Instant::now();
            let bytes = match outgoing_body.collect().await {
                Ok(collected) => collected.to_bytes(),
                Err(_) => {
                    let mut response = Response::new(body::empty());
                    *response.status_mut() = StatusCode::BAD_REQUEST;
                    return response;
                }
            };
            match subtitle_answer(&parts, state, subtitles, peer, seen, user, asked, &bytes).await {
                Ok(response) => {
                    let took = started.elapsed().as_millis();
                    state.access_log.line(format!(
                        "{client}: {} {}{} --> {} ({took} ms)",
                        parts.method,
                        parts.uri.path(),
                        logged_query(parts.uri.query()),
                        response.status().as_u16(),
                    ));
                    state.counts.answered("subtitles", took);
                    return response;
                }
                Err(reason) => {
                    why = Some(reason);
                    state.counts.left("subtitles", reason);
                }
            }
            outgoing_body = http_body_util::Full::new(bytes)
                .map_err(|never| match never {})
                .boxed_unsync();
        } else {
            why = Some("shape");
            state.counts.left("subtitles", "shape");
        }
    }
    if let (Some(small), Some(Decision::Allowed { .. }), Some(user)) =
        (&state.small, &access, signed_in_as)
        && gate == Gate::Pass
        && let Some(asked) =
            crate::small_routes::Asked::read(&parts.method, parts.uri.path(), parts.uri.query())
    {
        let route = asked.route();
        let stamp = state.stamps.get();
        let facts = stamp.and_then(|s| Some((s.iptv, s.small?)));
        let secret = state.secret.get().cloned();
        if !asked.is_read_here(&parts.headers) {
            why = Some("shape");
            state.counts.left(route, "shape");
        } else if let (Some((iptv, facts)), Some(secret)) = (facts, secret) {
            let started = std::time::Instant::now();
            let bytes = match outgoing_body.collect().await {
                Ok(collected) => collected.to_bytes(),
                Err(_) => {
                    let mut response = Response::new(body::empty());
                    *response.status_mut() = StatusCode::BAD_REQUEST;
                    return response;
                }
            };
            let ctx = crate::small_routes::Ctx {
                user,
                secret,
                iptv,
                facts,
            };
            let door = state.calls.door();
            match small.answer(asked, &bytes, ctx, &door).await {
                Ok(outcome) => {
                    let response = written(&parts, state, peer, user, outcome, false);
                    let took = started.elapsed().as_millis();
                    state.access_log.line(format!(
                        "{client}: {} {}{} --> {} ({took} ms)",
                        parts.method,
                        parts.uri.path(),
                        logged_query(parts.uri.query()),
                        response.status().as_u16(),
                    ));
                    state.counts.answered(route, took);
                    return response;
                }
                Err(reason) => {
                    why = Some(reason);
                    state.counts.left(route, reason);
                }
            }
            outgoing_body = http_body_util::Full::new(bytes)
                .map_err(|never| match never {})
                .boxed_unsync();
        } else {
            why = Some("no_stamp");
            state.counts.left(route, "no_stamp");
        }
    }
    let writes =
        crate::viewer_writes::Asked::read(&parts.method, parts.uri.path(), parts.uri.query())
            .filter(|_| matches!(access, Some(Decision::Allowed { .. })) && signed_in_as.is_some());
    if let (Some(asked), Some(user)) = (writes, signed_in_as) {
        let route = "viewer writes";
        let secret = state.secret.get().cloned();
        let known = state.stamps.get().is_some_and(|s| s.home_parts.is_some());
        if let (true, Some(secret)) = (known && write_is_read_here(&parts.headers, &asked), secret)
        {
            let started = std::time::Instant::now();
            let bytes = match outgoing_body.collect().await {
                Ok(collected) => collected.to_bytes(),
                Err(_) => {
                    let mut response = Response::new(body::empty());
                    *response.status_mut() = StatusCode::BAD_REQUEST;
                    return response;
                }
            };
            let no_store = asked.no_store();
            match state
                .writer
                .answer(asked, bytes.clone(), user, secret)
                .await
            {
                Ok(outcome) => {
                    let response = written(&parts, state, peer, user, outcome, no_store);
                    let took = started.elapsed().as_millis();
                    state.access_log.line(format!(
                        "{client}: {} {}{} --> {} ({took} ms)",
                        parts.method,
                        parts.uri.path(),
                        logged_query(parts.uri.query()),
                        response.status().as_u16(),
                    ));
                    state.counts.answered(route, took);
                    return response;
                }
                Err(reason) => {
                    why = Some(reason);
                    state.counts.left(route, reason);
                }
            }
            outgoing_body = http_body_util::Full::new(bytes)
                .map_err(|never| match never {})
                .boxed_unsync();
        } else {
            why = Some("shape");
            state.counts.left(route, "shape");
        }
    }
    let sports =
        SportsAsked::read(&parts).filter(|_| matches!(access, Some(Decision::Allowed { .. })));
    if let (Some(asked), Some(user)) = (sports, signed_in_as) {
        let started = std::time::Instant::now();
        if let Some(response) = sports_answer(&parts, state, peer, user, asked).await {
            let took = started.elapsed().as_millis();
            state.access_log.line(format!(
                "{client}: {} {}{} --> {} ({took} ms)",
                parts.method,
                parts.uri.path(),
                logged_query(parts.uri.query()),
                response.status().as_u16(),
            ));
            state.counts.answered("sports", took);
            return response;
        }
        why = Some("odd_value");
        state.counts.left("sports", "odd_value");
    }
    let image = crate::image_relay::Asked::read(&parts.method, parts.uri.path(), parts.uri.query())
        .filter(|_| gate == Gate::Pass && matches!(access, Some(Decision::Open)));
    if let (Some(asked), Some(seen)) = (image, &seen) {
        let started = std::time::Instant::now();
        match image_answer(&parts, state, peer, seen, &asked).await {
            Ok(response) => {
                let took = started.elapsed().as_millis();
                state.access_log.line(format!(
                    "{client}: {} {}{} --> {} ({took} ms)",
                    parts.method,
                    parts.uri.path(),
                    logged_query(parts.uri.query()),
                    response.status().as_u16(),
                ));
                state.counts.answered("images", took);
                return response;
            }
            Err(reason) => {
                why = Some(reason);
                state.counts.left("images", reason);
            }
        }
    }
    if let (Some(subtitles), Some(seen)) = (&state.subtitles, &seen)
        && gate == Gate::Pass
        && matches!(access, Some(Decision::Open))
        && crate::subtitles::is_media(&parts.method, parts.uri.path())
    {
        let started = std::time::Instant::now();
        // It writes its own access line.
        match media_answer(&parts, state, subtitles, peer, seen).await {
            Ok(response) => {
                let took = started.elapsed().as_millis();
                state.counts.answered("media info", took);
                return response;
            }
            Err(reason) => {
                why = Some(reason);
                state.counts.left("media info", reason);
            }
        }
    }
    if let (Some(library), Some(seen)) = (&state.library, &seen)
        && gate == Gate::Pass
        && matches!(access, Some(Decision::Open))
        && crate::local_files::is_asked(&parts.method, parts.uri.path())
    {
        let started = std::time::Instant::now();
        // It writes its own access line, when the file has been sent.
        match library_answer(&parts, state, library, peer, seen).await {
            Ok(response) => {
                let took = started.elapsed().as_millis();
                state.counts.answered("library", took);
                return response;
            }
            Err(reason) => {
                why = Some(reason);
                state.counts.left("library", reason);
            }
        }
    }
    let (method, path) = (&parts.method, parts.uri.path());
    let live = state
        .live
        .as_ref()
        .filter(|_| crate::live::is_asked(method, path));
    if let (Some(relays), Some(seen)) = (&state.relays, &seen)
        && gate == Gate::Pass
        && matches!(access, Some(Decision::Open))
        && (live.is_some() || crate::stream_relay::is_asked(method, path))
    {
        let route = if live.is_some() { "live" } else { "relays" };
        let started = std::time::Instant::now();
        // They write their own access line, when the stream ends.
        let from = match live {
            Some(live) => FromProvider::Live(relays, live),
            None => FromProvider::Relays(relays),
        };
        match relay_answer(&parts, state, from, peer, seen).await {
            Ok(response) => {
                let took = started.elapsed().as_millis();
                state.counts.answered(route, took);
                return response;
            }
            Err(reason) => {
                why = Some(reason);
                state.counts.left(route, reason);
            }
        }
    }
    // The link is all it needs: a browser opens it as a page, without a header.
    if let (Some(downloads), Some(seen)) = (&state.downloads, &seen)
        && gate == Gate::Pass
        && matches!(access, Some(Decision::Open))
        && crate::downloads::is_asked(method, path)
    {
        let started = std::time::Instant::now();
        let from = FromProvider::Download(downloads);
        let answer: Sendable<_> = Box::pin(relay_answer(&parts, state, from, peer, seen));
        match answer.await {
            Ok(response) => {
                let took = started.elapsed().as_millis();
                state.counts.answered("downloads", took);
                return response;
            }
            Err(reason) => {
                why = Some(reason);
                state.counts.left("downloads", reason);
            }
        }
    }
    if let (Some(desk), Some(Decision::Allowed { user }), Some(seen)) =
        (&state.desk, &access, &seen)
        && gate == Gate::Pass
        && let Some(area) = desk.takes(&parts.method, parts.uri.path())
    {
        let body = &mut outgoing_body;
        let answer: Sendable<_> = Box::pin(admin_answer(
            &parts,
            body,
            state,
            peer,
            (seen, user),
            (desk, area),
        ));
        if let Some(response) = answer.await {
            return response;
        }
        why = Some("odd_value");
    }
    if let (Some(lists), Some(Decision::Allowed { .. })) = (&state.lists, &access)
        && gate == Gate::Pass
        && let Some(asked) =
            crate::list_routes::read(&parts.method, parts.uri.path(), parts.uri.query())
    {
        let started = std::time::Instant::now();
        let answered: Sendable<_> = Box::pin(lists_answer(&parts, state, lists, peer, asked));
        if let Some(response) = answered.await {
            let took = started.elapsed().as_millis();
            state.access_log.line(format!(
                "{client}: {} {}{} --> {} ({took} ms)",
                parts.method,
                parts.uri.path(),
                logged_query(parts.uri.query()),
                response.status().as_u16(),
            ));
            state.counts.answered("lists", took);
            return response;
        }
    }
    if let (Some(channels), Some(Decision::Allowed { user }), Some(seen)) =
        (&state.channels, &access, &seen)
        && gate == Gate::Pass
        && crate::channel_list::is_asked(&parts.method, parts.uri.path())
    {
        let started = std::time::Instant::now();
        match channels_answer(&parts, state, channels, peer, user, seen).await {
            Ok(response) => {
                let took = started.elapsed().as_millis();
                state.access_log.line(format!(
                    "{client}: {} {}{} --> {} ({took} ms)",
                    parts.method,
                    parts.uri.path(),
                    logged_query(parts.uri.query()),
                    response.status().as_u16(),
                ));
                state.counts.answered("channels", took);
                return response;
            }
            Err(reason) => {
                why = Some(reason);
                state.counts.left("channels", reason);
            }
        }
    }
    if let (Some(links), Some(Decision::Allowed { user })) = (&state.links, &access)
        && gate == Gate::Pass
        && crate::play_link::is_asked(&parts.method, parts.uri.path())
    {
        let started = std::time::Instant::now();
        match link_answer(&parts, state, links, peer, user).await {
            Ok(response) => {
                let took = started.elapsed().as_millis();
                state.access_log.line(format!(
                    "{client}: {} {}{} --> {} ({took} ms)",
                    parts.method,
                    parts.uri.path(),
                    logged_query(parts.uri.query()),
                    response.status().as_u16(),
                ));
                state.counts.answered("links", took);
                return response;
            }
            Err(reason) => {
                why = Some(reason);
                state.counts.left("links", reason);
            }
        }
    }
    let guide = crate::guide::Asked::read(&parts.method, parts.uri.path(), parts.uri.query())
        .filter(|_| matches!(access, Some(Decision::Allowed { .. })));
    if let (Some(asked), Some(user)) = (guide, signed_in_as) {
        let started = std::time::Instant::now();
        if let Some(response) = guide_answer(&parts, state, peer, user, asked).await {
            let took = started.elapsed().as_millis();
            state.access_log.line(format!(
                "{client}: {} {}{} --> {} ({took} ms)",
                parts.method,
                parts.uri.path(),
                logged_query(parts.uri.query()),
                response.status().as_u16(),
            ));
            state.counts.answered("guide", took);
            return response;
        }
        why = Some("odd_value");
        state.counts.left("guide", "odd_value");
    }
    let mut title_left = false;
    if let (Some(titles), Some(Decision::Allowed { .. })) = (&state.titles, &access)
        && gate == Gate::Pass
        && let Some(asked) = title_asked(&parts)
    {
        let route = crate::left_to_node::route(parts.uri.path(), parts.uri.query());
        let route = route.unwrap_or("titles");
        let started = std::time::Instant::now();
        match title_answer(&parts, state, titles, peer, signed_in_as, &asked).await {
            Ok(response) => {
                let took = started.elapsed().as_millis();
                state.access_log.line(format!(
                    "{client}: {} {}{} --> {} ({took} ms)",
                    parts.method,
                    parts.uri.path(),
                    logged_query(parts.uri.query()),
                    response.status().as_u16(),
                ));
                state.counts.answered(route, took);
                return response;
            }
            Err(reason) => {
                why = Some(reason);
                state.counts.left(route, reason);
                title_left = true;
                // With what Node cannot know of it: the season's number.
                let told = titles.for_node(&asked, parts.uri.query().unwrap_or(""));
                if let Some(uri) =
                    told.and_then(|query| format!("{}?{query}", parts.uri.path()).parse().ok())
                {
                    parts.uri = uri;
                }
            }
        }
    }
    let route = Some(())
        .filter(|()| parts.method == hyper::Method::GET || discover_asked(&parts).is_some())
        .and_then(|()| crate::left_to_node::route(parts.uri.path(), parts.uri.query()));
    let here = answers_here(&parts, state);
    // Asked by a viewer the gate let through, in a form this does not read.
    if let (false, false, Some(route), Some(Decision::Allowed { .. })) =
        (here, title_left, route, &access)
    {
        why = Some("shape");
        state.counts.left(route, "shape");
    }
    if let (true, Some(seen)) = (gate_ok, &seen)
        && here
    {
        let started = std::time::Instant::now();
        // Its declared length is at most MAX_ANSWERED_BODY, and hyper holds the body to it.
        let bytes = match outgoing_body.collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(_) => {
                let mut response = Response::new(body::empty());
                *response.status_mut() = StatusCode::BAD_REQUEST;
                return response;
            }
        };
        let mut no_page = None;
        if state.calls.alone.is_some() {
            if parts.method == hyper::Method::POST && !bytes.is_empty() && !is_json_object(&bytes) {
                let message = "Invalid request payload JSON format";
                return logged_away(&parts, state, peer, StatusCode::BAD_REQUEST, message);
            }
            if is_of_catalog(&parts) {
                wait_for_catalog(state).await;
            }
            let read: Sendable<_> = Box::pin(read_category(&parts, state));
            no_page = read.await.err();
        }
        let (path, query) = (parts.uri.path(), parts.uri.query());
        let season: Sendable<_> = Box::pin(crate::local_season::ask(
            path,
            query,
            &state.catalog,
            &state.calls,
        ));
        season.await;
        let wanted = Wanted::default();
        let answer = || answer_here(&parts, &bytes, seen, state, peer, signed_in_as, &wanted);
        let mut answered = match no_page {
            None => answer().await,
            Some(_) => None,
        };
        let held = || wanted.countries.lock().unwrap_or_else(|e| e.into_inner());
        let countries = held().take();
        if answered.is_none()
            && let Some(countries) = countries
        {
            // The lists Home misses are fetched, here or by Node; then once more.
            let is_ready = match &state.fetched {
                Some(fetched) => {
                    // Without Node nobody else makes this Home: a slow answer is waited for longer.
                    let times = if state.calls.alone.is_some() { 3 } else { 1 };
                    let mut is_ready = false;
                    for _ in 0..times {
                        is_ready = is_ready || fetched.lists.want(&countries).await;
                    }
                    is_ready
                }
                None => {
                    let message = serde_json::json!({ "countries": countries });
                    let limit = Duration::from_secs(10);
                    let sent = state
                        .calls
                        .ask("/__front/home-wanted", message, limit)
                        .await;
                    sent.is_ok_and(|a| a["ok"] == true)
                }
            };
            if is_ready {
                answered = answer().await;
            }
            if answered.is_none() {
                state.counts.left("home", "online_expired");
                why = Some("online_expired");
            }
        }
        if let Some(response) = answered {
            state.access_log.line(format!(
                "{client}: {} {}{} --> {} ({} ms)",
                parts.method,
                parts.uri.path(),
                logged_query(parts.uri.query()),
                response.status().as_u16(),
                started.elapsed().as_millis()
            ));
            if let Some(route) = route {
                state.counts.answered(route, started.elapsed().as_millis());
            }
            return response;
        }
        let said = *wanted.why.lock().unwrap_or_else(|e| e.into_inner());
        why = why.or(no_page).or(said).or(Some("odd_value"));
        outgoing_body = http_body_util::Full::new(bytes)
            .map_err(|never| match never {})
            .boxed_unsync();
    }
    if gate == Gate::Pass
        && parts.method == hyper::Method::OPTIONS
        && parts.uri.path().starts_with("/api/")
        && let Some(stamp) = state.stamps.envelope()
    {
        let proto = parts.headers.get("x-forwarded-proto");
        let proto = proto.and_then(|v| v.to_str().ok());
        let asked = crate::api::Asked {
            method: &parts.method,
            headers: &parts.headers,
            secure: state.security.secure_request(&peer.to_string(), proto),
        };
        let started = std::time::Instant::now();
        let response = crate::api::preflight(&asked, Some(&stamp.for_viewer(None)));
        state.access_log.line(format!(
            "{client}: OPTIONS {}{} --> {}",
            parts.uri.path(),
            logged_query(parts.uri.query()),
            response.status().as_u16(),
        ));
        let took = started.elapsed().as_millis();
        state.counts.answered("preflight", took);
        return response;
    }
    if let Some(alone) = &state.calls.alone {
        let access = (access.as_ref(), why);
        let answer: Sendable<_> = Box::pin(without_node(
            &parts, state, alone, peer, gate, &seen, access,
        ));
        return answer.await;
    }
    let mut turn = None;
    if let Some(seen) = &seen
        && gate == Gate::Pass
        && parts.method == hyper::Method::POST
        && crate::accounts_write::hashes(&seen.path)
    {
        let taken: Sendable<_> = Box::pin(turn_in_node(&parts, outgoing_body, state, peer, seen));
        match taken.await {
            Ok((body, its)) => (outgoing_body, turn) = (body, Some(its)),
            Err(response) => return response,
        }
    }
    upstream_headers(&mut parts.headers, &state.token, peer, upgrade, gate);
    let refused = matches!(
        access,
        Some(Decision::Unauthorized { .. } | Decision::Forbidden { .. })
    );
    if let Some(decision) = access {
        parts
            .headers
            .insert(ACCESS, HeaderValue::from_static(decision.access()));
        if let Some(role) = decision
            .role_header()
            .and_then(|r| HeaderValue::from_str(&r).ok())
        {
            parts.headers.insert(ROLE, role);
        }
    }
    // What its stream link is, for a request the gates let through (looking it up counts as a use).
    if gate == Gate::Pass
        && !refused
        && let Some(seen) = &seen
    {
        let asked = crate::stream_tokens::RequestLine {
            method: &parts.method,
            path: parts.uri.path(),
            query: parts.uri.query(),
        };
        let taken = parts
            .headers
            .iter()
            .map(|(name, value)| name.as_str().len() + value.len() + 4)
            .sum();
        let now = crate::time::now_ms();
        if let Some(value) =
            state
                .tokens
                .header_for_node(&asked, &state.token, &seen.ip, taken, now)
        {
            parts
                .headers
                .insert(crate::stream_tokens::STREAM_HEADER, value);
        }
    }
    let target = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    parts.uri = match target.parse() {
        Ok(uri) => uri,
        Err(_) => {
            let mut response = Response::new(body::empty());
            *response.status_mut() = StatusCode::BAD_REQUEST;
            return response;
        }
    };
    parts.version = hyper::Version::HTTP_11;
    let outgoing = Request::from_parts(parts, outgoing_body);
    let sent = if let Some(turn) = turn {
        // On its own: Node goes on hashing when the caller hangs up, and the turn is held until it is done.
        let upstream = state.upstream.clone();
        let work = tokio::spawn(async move {
            let sent = send(&upstream, outgoing).await.map_err(|e| e.to_string());
            drop(turn);
            sent
        });
        work.await.unwrap_or_else(|e| Err(e.to_string()))
    } else {
        send(&state.upstream, outgoing)
            .await
            .map_err(|e| e.to_string())
    };
    let mut response = match sent {
        Ok(response) => response,
        Err(error) => {
            log(serde_json::json!({ "event": "forward_failed", "error": error }));
            return unavailable();
        }
    };
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        // Node accepted the upgrade: once both sides have switched, pipe bytes both ways.
        if let Some(client_side) = client_side {
            let node_side = hyper::upgrade::on(&mut response);
            tokio::spawn(async move {
                if let (Ok(client), Ok(node)) = tokio::join!(client_side, node_side) {
                    let mut client = TokioIo::new(client);
                    let mut node = TokioIo::new(node);
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut node).await;
                }
            });
        }
        let (parts, _) = response.into_parts();
        return Response::from_parts(parts, body::empty());
    }
    let (mut parts, incoming) = response.into_parts();
    strip_hop_by_hop(&mut parts.headers);
    // Made before Node heard of a write here: its Home version would send an app back to the
    // one before. The apps read a missing one as "nothing new".
    if state.stamps.counters.node_is_behind() {
        parts.headers.remove(&HOME_VERSION);
    }
    Response::from_parts(parts, incoming.map_err(BoxError::from).boxed_unsync())
}

/// What Node would have answered, where there is none: what the gates decided, a stream link that is none, /api/health,
/// and an error for the rest (`alone::answer_to`). `why`: what the area said that left the request.
async fn without_node(
    parts: &hyper::http::request::Parts,
    state: &State,
    alone: &crate::alone::Alone,
    peer: IpAddr,
    gate: Gate,
    seen: &Option<Seen>,
    (access, why): (Option<&Decision>, Option<&'static str>),
) -> Response<Body> {
    let (path, query) = (parts.uri.path(), parts.uri.query());
    let say = |status, message: &str| sent_away(parts, state, peer, status, message);
    let refused = match (gate, access) {
        (Gate::Suspicious, _) => Some((StatusCode::BAD_REQUEST, "Bad Request")),
        (Gate::Banned | Gate::Throttled, _) => {
            Some((StatusCode::TOO_MANY_REQUESTS, "Too Many Requests"))
        }
        (_, Some(Decision::Unauthorized { .. })) => {
            Some((StatusCode::UNAUTHORIZED, "Unauthorized"))
        }
        (_, Some(Decision::Forbidden { .. })) => Some((StatusCode::FORBIDDEN, "Forbidden")),
        _ => None,
    };
    let is_read = matches!(parts.method, hyper::Method::GET | hyper::Method::HEAD);
    let bad_link = crate::alone::refusal_of(path).filter(|_| {
        let line = crate::stream_tokens::RequestLine {
            method: &parts.method,
            path,
            query,
        };
        let ip = seen.as_ref().map_or("", |seen| &seen.ip);
        let now = crate::time::now_ms();
        let found = line
            .token()
            .map(|token| state.tokens.resolve(&token, ip, now));
        is_read && matches!(found, None | Some(crate::stream_tokens::Found::Unknown))
    });
    let proto = parts.headers.get("x-forwarded-proto");
    let proto = proto.and_then(|v| v.to_str().ok());
    let asked = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    let stamp = state.stamps.envelope().map(|s| s.for_viewer(None));
    let response = if let Some((status, message)) = refused {
        say(status, message)
    } else if let Some(refusal) = bad_link {
        if refusal.is_noted && crate::alone::names_a_link(query) {
            let (ip, agent) = seen
                .as_ref()
                .map_or(("", None), |s| (&*s.ip, s.agent.as_deref()));
            let unknown = crate::stream_tokens::Found::Unknown;
            if let Some(event) = crate::stream_events::refusal(&unknown, path, ip, agent) {
                state.security.record(event);
            }
        }
        // The live routes are no /api routes.
        let stamp = stamp.as_ref().filter(|_| path.starts_with("/api/"));
        let status = StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::UNAUTHORIZED);
        if refusal.is_json {
            let json = crate::api::error(refusal.message);
            crate::api::answer(&asked, stamp, status, json)
        } else {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
            let text = bytes::Bytes::from_static(refusal.message.as_bytes());
            let made = crate::hapi_bytes::Made {
                status,
                fixed: true,
                headers,
                payload: crate::hapi_bytes::Payload::Bytes(text),
            };
            let sent = crate::hapi_bytes::send(&asked, stamp, made).await;
            sent.unwrap_or_else(|_| say(status, refusal.message))
        }
    } else if is_read && path == "/api/health" {
        let authorization = parts.headers.get(header::AUTHORIZATION);
        let authorization = authorization.and_then(|v| v.to_str().ok());
        let now = crate::time::now_ms() / 1000;
        let secret = state.secret.get();
        let user = secret.and_then(|secret| secret.check_bearer(authorization, now));
        let json = alone.health(user.is_some());
        crate::api::answer(&asked, stamp.as_ref(), StatusCode::OK, json)
    } else if path == "/api/auth/device/authorize" && parts.method == hyper::Method::POST {
        // Open to the gate; answered above for whoever is signed in.
        say(StatusCode::UNAUTHORIZED, "Unauthorized")
    } else {
        let (status, message) = crate::alone::answer_to(why, &parts.method, path);
        if status == StatusCode::NOT_IMPLEMENTED {
            state.counts.left("others", "no_node");
        }
        if status != StatusCode::NOT_FOUND {
            alone.missing(parts.method.as_str(), path);
        }
        say(status, message)
    };
    let client = client_of(&parts.headers, &state.security, peer);
    state.access_log.line(format!(
        "{client}: {} {path}{} --> {}",
        parts.method,
        logged_query(query),
        response.status().as_u16(),
    ));
    response
}

/// The answer stamp for a route open to everyone: a signed-in caller's carries their Home version.
fn open_stamp(
    parts: &hyper::http::request::Parts,
    state: &State,
) -> Result<crate::api::Stamp, &'static str> {
    let stamp = state.stamps.envelope().ok_or("no_stamp")?;
    let secret = state.secret.get().ok_or("no_secret")?;
    let user = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|a| secret.check_bearer(Some(a), crate::time::now_ms() / 1000))
        .and_then(|user| user.get("userId")?.as_i64());
    Ok(stamp.for_viewer(user.map(|id| id.to_string()).as_deref()))
}

/// What of the provider a request is for.
enum FromProvider<'a> {
    /// A stream passed on (stream_relay.rs).
    Relays(&'a Arc<crate::stream_relay::Relays>),
    /// A channel (live.rs).
    Live(&'a Arc<crate::stream_relay::Relays>, &'a crate::live::Live),
    /// A file to keep (downloads.rs).
    Download(&'a crate::downloads::Downloads),
}

/// A film, a channel or a file from the provider. Err: why it is left to Node.
async fn relay_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    from: FromProvider<'_>,
    peer: IpAddr,
    seen: &Seen,
) -> Result<Response<Body>, &'static str> {
    let stamp = open_stamp(parts, state)?;
    let facts = stamp.upstream.clone().ok_or("no_stamp")?;
    let is_portal = stamp.is_portal.ok_or("no_stamp")?;
    let settings = state.security.settings();
    let peer = peer.to_string();
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let ctx = crate::stream_relay::Ctx {
        request: crate::api::Asked {
            method: &parts.method,
            headers: &parts.headers,
            secure: state.security.secure_request(&peer, proto),
        },
        path: parts.uri.path(),
        query: parts.uri.query(),
        ip: &seen.ip,
        agent: seen.agent.as_deref(),
        // The live routes are no /api routes.
        stamp: (!matches!(from, FromProvider::Live(..))).then_some(&stamp),
        facts: &facts,
        direct_links: !is_portal,
        home_network: settings.flag("homeNetworkStreams"),
        retries: settings.number("apiRetries") as u32,
        timeout: Duration::from_millis(settings.number("apiTimeoutMs") as u64),
        tokens: &state.tokens,
        events: &state.events,
        access_log: &state.access_log,
    };
    let answered = match from {
        FromProvider::Relays(relays) => relays.answer(&ctx).await?,
        FromProvider::Download(downloads) => {
            downloads.answer(&ctx, state.provider.as_deref()).await?
        }
        FromProvider::Live(relays, live) => {
            // Without Node nobody sends an app to the provider: its streams go through the server, as without the
            // setting.
            let direct = settings.flag("allowDirectStreams") && state.calls.alone.is_none();
            if !is_portal {
                let answer: Sendable<_> = Box::pin(live.answer(relays, &ctx, direct));
                answer.await?
            } else if state.live_portal {
                let answer: Sendable<_> =
                    Box::pin(live.answer_portal(relays, &ctx, direct, &state.calls));
                answer.await?
            } else {
                return Err("portal");
            }
        }
    };
    if let Some(event) = answered.event {
        state.security.record(event);
    }
    Ok(answered.response)
}

/// What the routes to files open to everyone read: owned here, borrowed by their Ctx.
struct FilesCtx {
    stamp: crate::api::Stamp,
    facts: Arc<crate::upstream::Facts>,
    config: crate::local_files::Config,
    secure: bool,
}

impl FilesCtx {
    fn of(
        parts: &hyper::http::request::Parts,
        state: &State,
        peer: IpAddr,
    ) -> Result<FilesCtx, &'static str> {
        let stamp = open_stamp(parts, state)?;
        let peer = peer.to_string();
        let proto = parts
            .headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok());
        Ok(FilesCtx {
            facts: stamp.upstream.clone().ok_or("no_stamp")?,
            config: library_config(state),
            secure: state.security.secure_request(&peer, proto),
            stamp,
        })
    }

    fn ctx<'a>(
        &'a self,
        parts: &'a hyper::http::request::Parts,
        state: &'a State,
        seen: &'a Seen,
    ) -> Result<crate::local_files::Ctx<'a>, &'static str> {
        Ok(crate::local_files::Ctx {
            request: crate::api::Asked {
                method: &parts.method,
                headers: &parts.headers,
                secure: self.secure,
            },
            path: parts.uri.path(),
            query: parts.uri.query(),
            ip: &seen.ip,
            agent: seen.agent.as_deref(),
            stamp: Some(&self.stamp),
            facts: &self.facts,
            config: &self.config,
            secret: state.secret.get().ok_or("no_secret")?,
            tokens: &state.tokens,
            events: &state.events,
            access_log: &state.access_log,
        })
    }
}

/// A picture or a file of My Library (local_files.rs). Err: why it is left to Node.
async fn library_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    library: &Arc<crate::local_files::Library>,
    peer: IpAddr,
    seen: &Seen,
) -> Result<Response<Body>, &'static str> {
    let files = FilesCtx::of(parts, state, peer)?;
    let answered = library.answer(&files.ctx(parts, state, seen)?).await?;
    if let Some(event) = answered.event {
        state.security.record(event);
    }
    Ok(answered.response)
}

/// The tracks inside a film, or one of them (subtitles.rs). Err: why it is left to Node.
async fn media_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    subtitles: &Arc<crate::subtitles::Subtitles>,
    peer: IpAddr,
    seen: &Seen,
) -> Result<Response<Body>, &'static str> {
    let files = FilesCtx::of(parts, state, peer)?;
    let ctx = crate::subtitles::MediaCtx {
        files: files.ctx(parts, state, seen)?,
        home_network: state.security.settings().flag("homeNetworkStreams"),
    };
    let answered = subtitles.media(&ctx).await?;
    if let Some(event) = answered.event {
        state.security.record(event);
    }
    Ok(answered.response)
}

/// A search for subtitles, one of its files, or one that was kept on (subtitles.rs). Err: why it is
/// left to Node.
#[allow(clippy::too_many_arguments)]
async fn subtitle_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    subtitles: &Arc<crate::subtitles::Subtitles>,
    peer: IpAddr,
    seen: &Seen,
    user: &serde_json::Value,
    asked: crate::subtitles::Asked,
    body: &bytes::Bytes,
) -> Result<Response<Body>, &'static str> {
    use crate::subtitle_search::{ServerKey, ServerKeys};
    let id = user.get("userId").and_then(serde_json::Value::as_i64);
    let id = id.ok_or("odd_value")?;
    let viewer = crate::channel_list::viewer_label(user).ok_or("odd_value")?;
    let stamp = state.stamps.get().ok_or("no_stamp")?;
    let stamp = stamp.for_viewer(Some(&id.to_string()));
    let settings = state.security.settings();
    let in_node = stamp.small.as_ref().ok_or("no_stamp")?.server_keys;
    let own = settings.text("openSubtitlesKey");
    let built_in = state.built_in_key.get().map_or("", String::as_str);
    let keys = ServerKeys {
        open_subtitles: ServerKey::of(
            if own.is_empty() { built_in } else { own },
            in_node.open_subtitles,
        ),
        subdl: ServerKey::of(settings.text("subdlKey"), in_node.subdl),
    };
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let ctx = crate::subtitles::Ctx {
        request: crate::api::Asked {
            method: &parts.method,
            headers: &parts.headers,
            secure: state.security.secure_request(&peer.to_string(), proto),
        },
        path: parts.uri.path(),
        query: parts.uri.query(),
        ip: &seen.ip,
        agent: seen.agent.as_deref(),
        facts: stamp.upstream.as_deref().ok_or("no_stamp")?,
        stamp: &stamp,
        config: &library_config(state),
        home_network: settings.flag("homeNetworkStreams"),
        secret: state.secret.get().ok_or("no_secret")?,
        tokens: &state.tokens,
        server_keys: keys,
        user: id,
        viewer: &viewer,
    };
    let answered = subtitles.answer(asked, body, &ctx).await?;
    if let Some(event) = answered.event {
        state.security.record(event);
    }
    Ok(answered.response)
}

fn library_config(state: &State) -> crate::local_files::Config {
    let settings = state.security.settings();
    crate::local_files::Config::read(&settings, &crate::db::database_path())
}

/// A picture, from the cache or fetched (image_relay.rs). Err: why it is left to Node.
async fn image_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    seen: &Seen,
    asked: &crate::image_relay::Asked,
) -> Result<Response<Body>, &'static str> {
    let stamp = open_stamp(parts, state)?;
    let facts = stamp.upstream.clone().ok_or("no_stamp")?;
    let secret = state.secret.get().ok_or("no_secret")?;
    let settings = state.security.settings();
    let database = crate::db::database_path();
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let ctx = crate::image_relay::Ctx {
        request: crate::api::Asked {
            method: &parts.method,
            headers: &parts.headers,
            secure: state.security.secure_request(&peer.to_string(), proto),
        },
        stamp: Some(&stamp),
        facts,
        secret,
        cache_on: settings.number("imageCacheGb") > 0.0,
        folder: settings.text("imageCacheFolder"),
        database: &database,
    };
    let answered = state.images.answer(asked, &ctx).await?;
    if let Some((kind, detail)) = answered.event {
        state.security.record(crate::security::Event {
            kind: kind.into(),
            ip: seen.ip.clone(),
            user_id: None,
            path: Some(seen.path.clone()),
            detail: Some(detail.into()),
            user_agent: seen.agent.clone(),
        });
    }
    Ok(answered.response)
}

/// What a Sports request asks.
enum SportsAsked {
    Games(i64),
    Leagues,
}

impl SportsAsked {
    fn read(parts: &hyper::http::request::Parts) -> Option<SportsAsked> {
        if parts.method != hyper::Method::GET {
            return None;
        }
        let (path, query) = (parts.uri.path(), parts.uri.query());
        if path == "/api/v2/sports/leagues" {
            return query.is_none().then_some(SportsAsked::Leagues);
        }
        crate::sports::Asked::read(path, query).map(|a| SportsAsked::Games(a.days))
    }
}

/// Sports, from the leagues Node sent and the guide here. The first answer of an hour matches games
/// to the whole guide, so it runs on a blocking thread. None: left to Node.
async fn sports_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    user: i64,
    asked: SportsAsked,
) -> Option<Response<Body>> {
    let stamp = state.stamps.get()?.for_viewer(Some(&user.to_string()));
    let (guides, catalog) = (state.guides.clone(), state.catalog.clone());
    let (sports, calls) = (state.sports.clone(), state.calls.clone());
    let fetched = state.fetched.clone();
    let runtime = tokio::runtime::Handle::current();
    let (json, cache_control) = tokio::task::spawn_blocking(move || {
        let conn = catalog.open().ok()?;
        let preferences: Option<String> = conn
            .query_row("SELECT preferences FROM users WHERE id = ?1", [user], |r| {
                r.get(0)
            })
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .ok()?;
        let chosen = crate::sports_leagues::viewer_choice(preferences.as_deref())?;
        let SportsAsked::Games(days) = asked else {
            return Some((sports.leagues_answer(chosen.as_deref())?, None));
        };
        let now_ms = crate::time::now_ms();
        let guide = match guides.current(&conn, now_ms) {
            crate::guide::Current::Ready(guide) => Some(guide),
            crate::guide::Current::Absent => None,
            crate::guide::Current::Left => return None,
        };
        let (chosen, guide) = (chosen.as_deref(), guide.as_deref());
        let now_ms = i64::try_from(now_ms).ok()?;
        let outcome = match &fetched {
            Some(here) => {
                runtime.block_on(sports.answer(days, chosen, guide, &here.sports, now_ms))
            }
            None => runtime.block_on(sports.answer(days, chosen, guide, &calls, now_ms)),
        }?;
        Some((outcome.json, Some(outcome.cache_control)))
    })
    .await
    .ok()??;
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let request = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    let mut response = crate::api::answer(&request, Some(&stamp), StatusCode::OK, json);
    if let Some(value) = cache_control {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
    Some(response)
}

/// An opened title's request, when it is not one of My Library's (catalog_route.rs reads those).
fn title_asked(parts: &hyper::http::request::Parts) -> Option<crate::title_open::Asked> {
    let (path, query) = (parts.uri.path(), parts.uri.query());
    if parts.method != hyper::Method::GET
        // hapi cuts ranges itself.
        || parts.headers.contains_key(header::RANGE)
        || crate::catalog_route::Asked::read(path, query).is_some()
    {
        return None;
    }
    crate::title_open::Asked::read(path, query)
}

/// A title's files, seasons or episodes (title_open.rs). Err: why it is left to Node.
async fn title_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    titles: &Arc<crate::title_open::Titles>,
    peer: IpAddr,
    user: Option<i64>,
    asked: &crate::title_open::Asked,
) -> Result<Response<Body>, &'static str> {
    let stamp = state.stamps.get().ok_or("no_stamp")?;
    let settings = state.security.settings();
    let origin = crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)
        .ok_or("odd_header")?;
    let ctx = crate::title_open::Ctx {
        origin,
        secret: state.secret.get().ok_or("no_secret")?.clone(),
        image_cache: settings.number("imageCacheGb") > 0.0,
        title_words: stamp.title_words.clone().ok_or("no_stamp")?,
        is_portal: stamp.is_portal.ok_or("no_stamp")?,
    };
    let door = Arc::new(state.calls.door());
    let outcome = titles
        .answer(asked.clone(), ctx, door, state.calls.clone())
        .await?;
    // Read after the answer: it carries the versions as they are now.
    let user = user.map(|id| id.to_string());
    let stamp = state.stamps.get().map(|s| s.for_viewer(user.as_deref()));
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let request = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    if outcome.status != StatusCode::OK {
        return Ok(crate::api::answer(
            &request,
            stamp.as_ref(),
            outcome.status,
            outcome.json,
        ));
    }
    let seconds = CACHED.iter().find(|(path, _)| *path == parts.uri.path());
    let keep = crate::api::Keep::Seconds(seconds.map_or(60, |(_, n)| *n));
    Ok(crate::api::cached(
        &request,
        stamp.as_ref(),
        outcome.json,
        keep,
    ))
}

/// The link to a film or an episode (play_link.rs). Err: why it is left to Node.
async fn link_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    links: &Arc<crate::play_link::PlayLinks>,
    peer: IpAddr,
    user: &serde_json::Value,
) -> Result<Response<Body>, &'static str> {
    let asked = crate::play_link::Asked::read(parts.uri.path(), parts.uri.query())?;
    let id = user.get("userId").and_then(serde_json::Value::as_i64);
    let id = id.ok_or("odd_value")?;
    let viewer = crate::channel_list::viewer_label(user).ok_or("odd_value")?;
    let stamp = state.stamps.get().ok_or("no_stamp")?;
    let stamp = stamp.for_viewer(Some(&id.to_string()));
    let secret = state.secret.get().ok_or("no_secret")?;
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let request = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    if let (Some(file), Some(library)) = (asked.local_file(), &state.library) {
        let settings = state.security.settings();
        let origin = crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)
            .ok_or("odd_header")?;
        let ctx = crate::local_files::LinkCtx {
            request,
            stamp: Some(&stamp),
            facts: stamp.upstream.as_deref().ok_or("no_stamp")?,
            config: &library_config(state),
            secret,
            tokens: &state.tokens,
            links_work: state.tokens.node_takes_part(),
            viewer: &viewer,
            user: id,
            origin: &origin,
        };
        return library.play_link(&file, &ctx).await;
    }
    let ctx = crate::play_link::Ctx {
        viewer: &viewer,
        secret,
        links_work: state.tokens.node_takes_part(),
    };
    let door = state.calls.door();
    links
        .answer(asked, &request, &stamp, &ctx, &state.tokens, &door)
        .await
}

/// The Live TV list, made on a blocking thread. Err: why it is left to Node.
async fn channels_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    channels: &Arc<crate::channel_list::Channels>,
    peer: IpAddr,
    user: &serde_json::Value,
    seen: &Seen,
) -> Result<Response<Body>, &'static str> {
    let id = user.get("userId").and_then(serde_json::Value::as_i64);
    let id = id.ok_or("odd_value")?.to_string();
    let viewer = crate::channel_list::viewer_label(user).ok_or("odd_value")?;
    let stamp = state.stamps.get().ok_or("no_stamp")?.for_viewer(Some(&id));
    let secret = state.secret.get().ok_or("no_secret")?.clone();
    let settings = state.security.settings();
    let origin = crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)
        .ok_or("odd_header")?;
    let image_cache = settings.number("imageCacheGb") > 0.0;
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let secure = state.security.secure_request(&peer.to_string(), proto);
    let (method, headers) = (parts.method.clone(), parts.headers.clone());
    let (channels, tokens, ip) = (channels.clone(), state.tokens.clone(), seen.ip.clone());
    tokio::task::spawn_blocking(move || {
        let ctx = crate::channel_list::Ctx {
            viewer: &viewer,
            ip: &ip,
            origin: &origin,
            secret: &secret,
            image_cache,
            is_portal: stamp.is_portal.ok_or("no_stamp")?,
            context_path: stamp.context_path.as_deref().ok_or("no_stamp")?,
            groups: stamp.channel_groups.as_deref().ok_or("no_stamp")?,
            upstream: stamp.upstream.as_deref().ok_or("no_stamp")?,
            links_work: tokens.node_takes_part(),
            now_ms: crate::time::now_ms(),
        };
        let request = crate::api::Asked {
            method: &method,
            headers: &headers,
            secure,
        };
        match channels.answer(&request, Some(&stamp), &ctx, &tokens) {
            // An install without channels, as channels.ts: to the refresh.
            Err("no_channels") => {
                let place = "/api/v2/refresh-channels";
                Ok(crate::api::moved(&request, Some(&stamp), place))
            }
            made => made,
        }
    })
    .await
    .map_err(|_| "failed")?
}

/// The TV guide's answer, made on a blocking thread and a connection of its own: a new guide takes
/// a while to read. None: left to Node.
async fn guide_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    user: i64,
    asked: crate::guide::Asked,
) -> Option<Response<Body>> {
    let stamp = state.stamps.get()?.for_viewer(Some(&user.to_string()));
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let secure = state.security.secure_request(&peer.to_string(), proto);
    let (method, headers) = (parts.method.clone(), parts.headers.clone());
    let (guides, catalog) = (state.guides.clone(), state.catalog.clone());
    tokio::task::spawn_blocking(move || {
        let conn = catalog.open().ok()?;
        let request = crate::api::Asked {
            method: &method,
            headers: &headers,
            secure,
        };
        guides.answer(&conn, &asked, &request, Some(&stamp), crate::time::now_ms())
    })
    .await
    .ok()?
}

/// Whether a viewer's write comes in a form read here: JSON of a known length, or no body.
fn write_is_read_here(h: &HeaderMap, asked: &crate::viewer_writes::Asked) -> bool {
    if h.contains_key(header::TRANSFER_ENCODING) || h.contains_key(header::CONTENT_ENCODING) {
        return false;
    }
    let text = |name| h.get(name).and_then(|v: &HeaderValue| v.to_str().ok());
    let length = text(header::CONTENT_LENGTH);
    if !asked.takes_body() {
        return h
            .get(header::CONTENT_LENGTH)
            .is_none_or(|v| v.as_bytes() == b"0");
    }
    let json = text(header::CONTENT_TYPE).is_some_and(|t| {
        t.split(';')
            .next()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
    });
    json && length
        .and_then(|n| n.parse::<usize>().ok())
        .is_some_and(|n| n > 0 && n <= crate::viewer_writes::MAX_BODY)
}

/// The answer to a viewer's write. The stamp is read now, after the write: it carries their new
/// Home version.
fn written(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    user: i64,
    outcome: crate::auth::Outcome,
    no_store: bool,
) -> Response<Body> {
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let asked = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    let stamp = state
        .stamps
        .get()
        .map(|s| s.for_viewer(Some(&user.to_string())));
    let mut response = crate::api::answer(&asked, stamp.as_ref(), outcome.status, outcome.json);
    if no_store {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    response
}

/// The largest body a route answered here reads (the sign-in routes' bodies are small); a
/// bigger one goes to Node untouched.
const MAX_ANSWERED_BODY: usize = 64 * 1024;
/// A new order of a category's titles: hapi's own limit.
const MAX_CONTENT_BODY: usize = 1024 * 1024;
const ANSWERED: [&str; 8] = [
    "/api/auth/login",
    "/api/auth/device/authorize",
    "/api/auth/refresh",
    "/api/auth/logout",
    "/api/auth/device/poll",
    "/api/auth/device/code",
    "/api/auth/google",
    "/api/auth/jellyfin",
];
/// Sign-up, passwords, the first set-up (accounts_write.rs), unless `RUST_LEAVE` names `accounts`.
fn is_account_route(path: &str) -> bool {
    crate::accounts_write::ROUTES.contains(&path) && !left_to_node("accounts")
}

/// What an answer to a sign-in or an account route leaves to do.
#[derive(Default)]
struct Follows {
    letters: Vec<crate::mail::Letter>,
    is_setting_saved: bool,
    /// This account is another than the route gate remembers.
    changed: Option<i64>,
    /// These names of a viewer lose their stream links.
    streams_end: Vec<String>,
}

impl Follows {
    fn of(made: crate::accounts_write::Made) -> (crate::auth::Outcome, Follows) {
        let follows = Follows {
            letters: made.letters,
            is_setting_saved: made.is_setting_saved,
            changed: made.changed,
            streams_end: made.streams_end,
        };
        (made.outcome, follows)
    }
}

/// What is left to do once a route answered here is done. It runs on the thread that did the work: whoever
/// asked may have hung up by then, and with that the request's own future is gone.
struct Afterwards {
    security: Arc<Security>,
    accounts: Arc<Accounts>,
    live: Option<Arc<LiveConnection>>,
    calls: NodeCalls,
    tokens: Arc<crate::stream_tokens::StreamTokens>,
    news: Arc<crate::node_news::NodeNews>,
    /// For letters.
    settings: Option<Settings>,
    ip: String,
    path: String,
    agent: Option<String>,
}

impl Afterwards {
    fn record(&self, (kind, detail, user_id): crate::auth::Event) {
        self.security.record(crate::security::Event {
            kind: kind.into(),
            ip: self.ip.clone(),
            user_id,
            path: Some(self.path.clone()),
            detail,
            user_agent: self.agent.clone(),
        });
    }

    fn account(&self, follows: Follows) {
        if let Some(id) = follows.changed {
            self.accounts.forget(id);
            if let Some(live) = self.live.clone() {
                tokio::spawn(async move { live.recheck().await });
            }
        }
        if !follows.streams_end.is_empty() {
            let (tokens, news) = (self.tokens.clone(), self.news.clone());
            let told = crate::admin_desk::end_streams(tokens, news, follows.streams_end);
            tokio::spawn(told);
        }
        for letter in follows.letters {
            if let Some(settings) = &self.settings {
                crate::mail::send_later(settings, letter);
            }
        }
        if follows.is_setting_saved {
            // Node reads it again and then says so (`POST /settings/changed`).
            let calls = self.calls.clone();
            tokio::spawn(async move {
                let limit = Duration::from_secs(5);
                let saved = serde_json::json!({ "key": "adminEmail" });
                if let Err(error) = calls.call("/__front/setting-saved", saved, limit).await {
                    log(serde_json::json!({ "event": "setting_not_passed_on", "error": error }));
                }
            });
        }
    }
}

/// An answer of our own to a request that is neither answered nor forwarded.
fn sent_away(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    status: StatusCode,
    message: &str,
) -> Response<Body> {
    let proto = parts.headers.get("x-forwarded-proto");
    let proto = proto.and_then(|v| v.to_str().ok());
    let asked = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    let stamp = state.stamps.get().map(|s| s.for_viewer(None));
    let json = crate::api::error(message);
    let mut response = crate::api::answer(&asked, stamp.as_ref(), status, json);
    if status == StatusCode::SERVICE_UNAVAILABLE {
        let headers = response.headers_mut();
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    }
    response
}

/// `sent_away` with its line in the access log, for a step that nothing comes after.
fn logged_away(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    status: StatusCode,
    message: &str,
) -> Response<Body> {
    let client = client_of(&parts.headers, &state.security, peer);
    state.access_log.line(format!(
        "{client}: {} {}{} --> {}",
        parts.method,
        parts.uri.path(),
        logged_query(parts.uri.query()),
        status.as_u16(),
    ));
    sent_away(parts, state, peer, status, message)
}

/// Too many passwords are being hashed.
fn busy(parts: &hyper::http::request::Parts, state: &State, peer: IpAddr) -> Response<Body> {
    let message = "The server is busy. Please try again in a moment.";
    sent_away(parts, state, peer, StatusCode::SERVICE_UNAVAILABLE, message)
}

/// The turn to hash a password (accounts_write.rs hash_turn). None: too many are waiting.
async fn hash_turn(
    state: &State,
    path: &str,
    ip: &str,
) -> Option<tokio::sync::SemaphorePermit<'static>> {
    let (db, ip) = (state.security.db(), ip.to_string());
    let is_known: Sendable<bool> = Box::pin(async move {
        let Some(db) = db else {
            return false;
        };
        let asked = tokio::task::spawn_blocking(move || {
            let conn = db.lock().unwrap_or_else(|e| e.into_inner());
            crate::accounts_write::is_known(&conn, &ip, crate::time::now_ms())
        });
        asked.await.unwrap_or(false)
    });
    crate::accounts_write::hash_turn(path, is_known).await
}

/// How long the body of a request that will hash a password may take: it has no turn before it is here.
const HASHED_BODY_WITHIN: Duration = Duration::from_secs(10);

/// The whole body, at most MAX_ANSWERED_BODY of it. Err: what to answer.
async fn whole_body(body: Body) -> Result<bytes::Bytes, StatusCode> {
    whole_body_within(body, MAX_ANSWERED_BODY).await
}

/// `whole_body_within`, and 408 when it is not all here within `within` (Node gives up on a body after 10 s).
async fn admin_body_within(
    body: Body,
    most: usize,
    within: Duration,
) -> Result<bytes::Bytes, StatusCode> {
    let read = tokio::time::timeout(within, whole_body_within(body, most)).await;
    read.unwrap_or(Err(StatusCode::REQUEST_TIMEOUT))
}

/// The whole body, at most `most` bytes of it: 413 beyond, whether or not it declared its length.
async fn whole_body_within(mut body: Body, most: usize) -> Result<bytes::Bytes, StatusCode> {
    // No `Limited` and no `collect`: with them the compiler cannot tell that this may change threads.
    let mut whole = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| StatusCode::BAD_REQUEST)?;
        if let Ok(data) = frame.into_data() {
            if whole.len() + data.len() > most {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            whole.extend_from_slice(&data);
        }
    }
    Ok(whole.into())
}

/// A request that makes Node hash a password, on the thread it does everything on: it needs a turn like
/// those answered here. Its whole body comes first, so that nobody holds a turn by sending slowly. Err: the
/// answer to it. No app sends a query to these routes.
async fn turn_in_node(
    parts: &hyper::http::request::Parts,
    body: Body,
    state: &State,
    peer: IpAddr,
    seen: &Seen,
) -> Result<(Body, tokio::sync::SemaphorePermit<'static>), Response<Body>> {
    let read = if parts.uri.query().is_some() {
        Err(StatusCode::BAD_REQUEST)
    } else {
        let read = tokio::time::timeout(HASHED_BODY_WITHIN, whole_body(body)).await;
        read.unwrap_or(Err(StatusCode::REQUEST_TIMEOUT))
    };
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(status) => {
            let message = status.canonical_reason().unwrap_or_default();
            return Err(sent_away(parts, state, peer, status, message));
        }
    };
    let Some(turn) = hash_turn(state, &seen.path, &seen.ip).await else {
        return Err(busy(parts, state, peer));
    };
    let body = http_body_util::Full::new(bytes)
        .map_err(|never| match never {})
        .boxed_unsync();
    Ok((body, turn))
}

/// GET routes answered here for a signed-in viewer the gate let through (a live account).
const ANSWERED_GET: [&str; 7] = [
    "/api/user/profile",
    // A title's details (title_details.rs Asked::read).
    "/api/v2/discover/details",
    // Only the "All" pages (catalog_route.rs Asked::read).
    "/api/v2/movies",
    "/api/v2/series",
    "/api/v2/movie-groups",
    "/api/v2/series-groups",
    "/api/v2/groups",
];
/// Routes Node caches (src/infra/httpCaching.ts RULES): seconds an app may keep the answer.
const CACHED: [(&str, u32); 6] = [
    ("/api/v2/discover/details", 600),
    ("/api/v2/movies", 60),
    ("/api/v2/series", 60),
    ("/api/v2/movie-groups", 600),
    ("/api/v2/series-groups", 600),
    ("/api/v2/groups", 600),
];
/// GET routes answered here for anyone the gate lets through, signed in or not: what the
/// sign-in page asks (sign_in_page.rs).
const ANSWERED_OPEN_GET: [&str; 3] = [
    "/api/auth/google/client-id",
    "/api/auth/jellyfin/enabled",
    "/api/auth/setup/status",
];
/// Routes that take no body: the TV's apps post them empty.
const ANSWERED_EMPTY: [&str; 1] = ["/api/auth/device/code"];

/// A request for one of Discover's routes, a cast page or My List.
fn discover_asked(parts: &hyper::http::request::Parts) -> Option<crate::discover_route::Asked> {
    crate::discover_route::Asked::read(&parts.method, parts.uri.path(), parts.uri.query())
}

/// Whether this request goes to a route answered here: a POST to one of them with a JSON body
/// of known, small length, from a caller without a valid token (whose Home version only Node
/// knows), once Node has sent its answer stamp and the database and secret are open.
/// The catalog version an app adds to a list of categories it may keep: `?v=<version>`, and nothing else.
fn groups_version<'a>(path: &str, query: Option<&'a str>) -> Option<&'a str> {
    let is_plain = |v: &&str| {
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
        !v.is_empty() && v.bytes().all(plain)
    };
    matches!(
        path,
        "/api/v2/groups" | "/api/v2/movie-groups" | "/api/v2/series-groups"
    )
    .then_some(query?.strip_prefix("v=")?)
    .filter(is_plain)
}

/// Whether the answer comes from the catalog's packed copy.
fn is_of_catalog(parts: &hyper::http::request::Parts) -> bool {
    let (path, query) = (parts.uri.path(), parts.uri.query());
    discover_asked(parts).is_some()
        || crate::catalog_route::Asked::read(path, query).is_some()
        || crate::title_details::Asked::read(path, query).is_some()
}

/// A body whose length is not known (`Transfer-Encoding: chunked`), for a route here. An uploaded picture is read as it
/// comes.
fn comes_in_pieces(parts: &hyper::http::request::Parts) -> bool {
    let path = parts.uri.path();
    path.starts_with("/api/")
        && parts.headers.contains_key(header::TRANSFER_ENCODING)
        && !crate::admin_titles::is_upload(&parts.method, path)
}

fn is_json_object(bytes: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(bytes).is_ok_and(|body| body.is_object())
}

/// How long an app waits for a category that is read from the provider for the first time. It is read on after that.
const CATEGORY_WAIT: Duration = Duration::from_secs(25);

/// Without Node, before a category's page: its list is read from the provider when there is none, and again, while the
/// page is answered from the old one, when that is over a day old (xtreamCache.ts getOrRefreshVodStreams). Err: there
/// is no list, and why.
async fn read_category(
    parts: &hyper::http::request::Parts,
    state: &State,
) -> Result<(), &'static str> {
    use crate::catalog_category::Needs;
    let asked = crate::catalog_route::Asked::read(parts.uri.path(), parts.uri.query());
    let (Some(asked), Some(lists)) = (asked, state.lists.clone()) else {
        return Ok(());
    };
    let (catalog, page) = (state.catalog.clone(), asked.clone());
    let look = tokio::task::spawn_blocking(move || {
        catalog.read(|conn, _| Some(page.needs(conn, crate::time::now_ms())))
    });
    let needs = look.await.ok().flatten().unwrap_or(Needs::Nothing);
    let (is_series, id) = asked.list();
    let message = serde_json::json!({ "id": id, "series": is_series });
    match needs {
        Needs::Nothing => Ok(()),
        Needs::Refresh => {
            tokio::spawn(async move {
                let _ = lists.answer("/lists/refresh", &message).await;
            });
            Ok(())
        }
        Needs::List => {
            let read = lists.answer("/lists/category", &message);
            match tokio::time::timeout(CATEGORY_WAIT, read).await {
                Err(_) | Ok(None) => Err("not_ready"),
                Ok(Some(Ok(said))) if said.starts_with(r#"{"ok":"#) => Ok(()),
                Ok(Some(_)) => Err("provider"),
            }
        }
    }
}

/// Without Node nobody else answers while the copy is made: after the first start, or for another profile.
async fn wait_for_catalog(state: &State) {
    let is_ready = || {
        let words = state.stamps.get().and_then(|stamp| stamp.title_words);
        let (catalog, discover) = (state.catalog.clone(), state.discover.clone());
        tokio::task::spawn_blocking(move || {
            words.is_some_and(|words| discover.is_ready(&catalog, words.as_ref()))
        })
    };
    let wait = async {
        while !is_ready().await.unwrap_or(true) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let _ = tokio::time::timeout(CATALOG_WAIT, wait).await;
}

/// Every Live TV group, as Admin asks for them.
fn is_every_group(path: &str, query: Option<&str>) -> bool {
    path == "/api/v2/groups" && query == Some("all=true")
}

fn answers_here(parts: &hyper::http::request::Parts, state: &State) -> bool {
    if discover_asked(parts).is_some() {
        let h = &parts.headers;
        return h
            .get(header::AUTHORIZATION)
            .is_some_and(|v| v.to_str().is_ok())
            && h.get(header::CONTENT_LENGTH)
                .is_none_or(|v| v.as_bytes() == b"0")
            && !h.contains_key(header::TRANSFER_ENCODING)
            && state.secret.get().is_some()
            && state.stamps.get().is_some()
            && state.security.db().is_some();
    }
    if parts.method == hyper::Method::GET {
        let h = &parts.headers;
        let path = parts.uri.path();
        // A signed-in route needs the token; an open one takes any readable one, or none.
        let authorization = h.get(header::AUTHORIZATION);
        let caller = if ANSWERED_GET.contains(&path) {
            authorization.is_some_and(|v| v.to_str().is_ok())
        } else {
            ANSWERED_OPEN_GET.contains(&path) && authorization.is_none_or(|v| v.to_str().is_ok())
        };
        // The "All" pages and a title's details are told apart by their query; every other
        // route takes none.
        let query = parts.uri.query();
        let asks = match path {
            "/api/v2/movies" | "/api/v2/series" => {
                crate::catalog_route::Asked::read(path, query).is_some()
            }
            "/api/v2/discover/details" => crate::title_details::Asked::read(path, query).is_some(),
            _ => {
                query.is_none()
                    || groups_version(path, query).is_some()
                    || is_every_group(path, query)
            }
        };
        return caller
            && asks
            && h.get(header::CONTENT_LENGTH)
                .is_none_or(|v| v.as_bytes() == b"0")
            && !h.contains_key(header::TRANSFER_ENCODING)
            && state.secret.get().is_some()
            && state.stamps.get().is_some()
            && state.security.db().is_some();
    }
    if parts.method != hyper::Method::POST
        || !(ANSWERED.contains(&parts.uri.path()) || is_account_route(parts.uri.path()))
        || parts.uri.query().is_some()
    {
        return false;
    }
    let h = &parts.headers;
    let json = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| {
            t.split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
        });
    let length = h
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > 0 && n <= MAX_ANSWERED_BODY);
    // A signed-in caller is answered too: the stamp gives their own Home version.
    if state.secret.get().is_none()
        || h.get(header::AUTHORIZATION)
            .is_some_and(|v| v.to_str().is_err())
    {
        return false;
    }
    // No body at all (no length, or 0), and nothing saying it is anything but JSON.
    let empty = ANSWERED_EMPTY.contains(&parts.uri.path())
        && h.get(header::CONTENT_LENGTH)
            .is_none_or(|v| v.as_bytes() == b"0")
        && (json || !h.contains_key(header::CONTENT_TYPE));
    ((json && length) || empty)
        && !h.contains_key(header::CONTENT_ENCODING)
        && !h.contains_key(header::TRANSFER_ENCODING)
        && state.stamps.get().is_some()
        && state.security.db().is_some()
}

/// What an answer here lacks.
#[derive(Default)]
struct Missing {
    /// The countries whose online lists Home misses (home.rs Made::Wanted).
    countries: std::sync::Mutex<Option<Vec<String>>>,
    /// Why there is none (left_to_node.rs).
    why: std::sync::Mutex<Option<&'static str>>,
}
type Wanted = Arc<Missing>;

/// The answer of a route answered here, or None to leave the request to Node (a body hapi
/// would read differently: not a JSON object, prototype keys).
async fn answer_here(
    parts: &hyper::http::request::Parts,
    bytes: &bytes::Bytes,
    seen: &Seen,
    state: &State,
    peer: IpAddr,
    signed_in_as: Option<i64>,
    wanted: &Wanted,
) -> Option<Response<Body>> {
    let text = std::str::from_utf8(bytes).ok()?;
    // Words hapi may refuse; they mean nothing here (a password can hold one of them).
    let is_odd = ["__proto__", "constructor", "prototype"]
        .iter()
        .any(|word| text.contains(word));
    if is_odd && !crate::alone::is_on() {
        return None;
    }
    let body: serde_json::Value = if text.is_empty() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_str(text).ok()?
    };
    if !body.is_object() {
        return None;
    }
    let secret = state.secret.get()?.clone();
    let db = state.security.db()?;
    let path = parts.uri.path().to_string();
    let ip = seen.ip.clone();
    let now_ms = crate::time::now_ms();
    let settings = state.security.settings();
    let login_config = crate::auth::LoginConfig::from(&settings);
    let mut origin = crate::auth::public_origin(settings.text("publicBaseUrl"));
    if path == "/api/auth/device/code" && origin.is_none() {
        // The address comes from the request then: Node works it out, where there is one.
        if !crate::alone::is_on() {
            return None;
        }
        origin = Some(crate::catalog_route::origin("", &parts.headers)?);
    }
    // Jellyfin is asked first (its answer can take seconds); the database part follows.
    let jellyfin_config = crate::auth::JellyfinConfig::from(&settings);
    let admin_password_set = login_config.admin_password.is_some();
    let made_at = state.stamps.get()?;
    let is_portal = made_at.is_portal;
    let channel_groups = made_at.channel_groups.clone();
    let is_every_group = is_every_group(&path, parts.uri.query());
    let all_page = match crate::catalog_route::Asked::read(&path, parts.uri.query()) {
        None => None,
        Some(asked) => {
            let origin =
                crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)?;
            Some((asked, origin, made_at.title_words.clone()?))
        }
    };
    let details = match crate::title_details::Asked::read(&path, parts.uri.query()) {
        None => None,
        Some(asked) => {
            let origin =
                crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)?;
            Some((asked, origin))
        }
    };
    let discover_page = match discover_asked(parts) {
        None => None,
        Some(asked) => {
            let origin =
                crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)?;
            Some((
                asked,
                origin,
                made_at.title_words.clone()?,
                made_at.channel_logos.clone()?,
                made_at.live_channels.clone()?,
            ))
        }
    };
    // TMDB's details of a person are stored first, when it is time for them.
    let titles_here = state.calls.titles.get();
    let person = discover_page
        .as_ref()
        .and_then(|(asked, ..)| asked.person());
    if let (Some(titles), Some(id)) = (titles_here, person) {
        // Without TMDB's answer the page shows what is stored.
        let _ = titles.refresh_person(id).await;
    }
    let is_person_asked = titles_here.is_some() || crate::alone::is_on();
    let kept = discover_page
        .as_ref()
        .map(|(asked, ..)| (asked.kept(), asked.personal()));
    let discover = state.discover.clone();
    let online = state.online.get();
    let home_version = made_at
        .for_viewer(signed_in_as.map(|id| id.to_string()).as_deref())
        .home_version;
    // The version that would make the answer permanent (None when it cannot be).
    let pinned_at = all_page
        .as_ref()
        .and_then(|(asked, ..)| asked.pins_at())
        .or_else(|| details.as_ref().and_then(|(asked, _)| asked.pins_at()))
        .or_else(|| {
            discover_page
                .as_ref()
                .and_then(|(asked, ..)| asked.pins_at())
        })
        .or_else(|| groups_version(&path, parts.uri.query()))
        .map(str::to_string);
    let catalog = state.catalog.clone();
    let open_get = match path.as_str() {
        "/api/auth/google/client-id" => Some(crate::sign_in_page::google_client_id(&settings)),
        "/api/auth/jellyfin/enabled" => Some(crate::sign_in_page::jellyfin_enabled(&settings)),
        _ => None,
    };
    let jellyfin = if path == "/api/auth/jellyfin" {
        Some(
            match crate::auth::jellyfin_start(&jellyfin_config, &body)? {
                Err(outcome) => Err(outcome),
                Ok(start) => {
                    let answer = crate::jellyfin::authenticate(
                        &start.base,
                        &start.username,
                        &start.password,
                        start.client_type,
                    )
                    .await;
                    Ok((start, answer))
                }
            },
        )
    } else {
        None
    };
    // Google's keys (fetched over HTTPS when stale); without them Node answers.
    let google_keys = if path == "/api/auth/google" {
        let keys = if crate::alone::is_on() {
            let token = body.get("idToken").and_then(serde_json::Value::as_str);
            state.google.for_token(token.unwrap_or("")).await
        } else {
            state.google.get().await
        };
        match keys {
            Some(keys) => Some(keys),
            None if crate::alone::is_on() => {
                // No event: it may be a good token, and events count toward a ban.
                let message = "The sign-in with Google cannot be checked right now. Please try again in a few minutes.";
                let status = StatusCode::SERVICE_UNAVAILABLE;
                return Some(sent_away(parts, state, peer, status, message));
            }
            None => return None,
        }
    } else {
        None
    };
    let account = is_account_route(&path).then(|| crate::accounts_write::Config::from(&settings));
    // Without Node the first sign-in of somebody new sends letters too.
    let has_letters = account.is_some() || crate::alone::is_on();
    let mail_settings = has_letters.then(|| settings.clone());
    let size = bytes.len();
    let afterwards = Afterwards {
        security: state.security.clone(),
        accounts: state.accounts.clone(),
        live: state.live_connection.clone(),
        calls: state.calls.clone(),
        tokens: state.tokens.clone(),
        news: state.news.clone(),
        settings: mail_settings,
        ip: seen.ip.clone(),
        path: seen.path.clone(),
        agent: seen.agent.clone(),
    };
    // Who approves a pairing code: their token once more, for when it was made.
    let approver = if path == "/api/auth/device/authorize" {
        let authorization = parts.headers.get(header::AUTHORIZATION)?.to_str().ok();
        Some(secret.check_bearer(authorization, now_ms / 1000)?)
    } else {
        None
    };
    let hashes = crate::accounts_write::hashes(&path)
        && !(path == "/api/auth/login" && crate::auth::is_admin_sign_in(&login_config, &body));
    let turn = if hashes {
        match hash_turn(state, &path, &seen.ip).await {
            Some(turn) => Some(turn),
            None => return Some(busy(parts, state, peer)),
        }
    } else {
        None
    };
    let current = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let is_current = current.clone();
    let wants = wanted.clone();
    let (outcome, reason) = tokio::task::spawn_blocking(move || {
        // Until the hash is made, also when nobody waits for it any more.
        let _turn = turn;
        let mut after = None;
        let (mut outcome, reason) = crate::left_to_node::watched(|| {
            let ctx = crate::auth::Context {
                secret: &secret,
                now_ms,
                ip: &ip,
            };
            if let Some((asked, origin, title_words, logos, live)) = &discover_page {
                if asked.writes() {
                    let mut conn = db.lock().unwrap_or_else(|e| e.into_inner());
                    return crate::discover_route::write(&mut conn, asked, signed_in_as?, now_ms);
                }
                let ctx = crate::discover_route::Ctx {
                    images: crate::catalog_page::ImageCtx {
                        origin,
                        secret: &secret,
                        image_cache: settings.number("imageCacheGb") > 0.0,
                    },
                    title_words: title_words.as_ref(),
                    logos,
                    live,
                    user: signed_in_as?,
                    home_version: home_version.as_deref(),
                    online,
                    now_ms,
                    is_person_asked,
                    wanted: std::cell::RefCell::default(),
                };
                let made = discover.answer(&catalog, asked, &ctx);
                if made.is_none() {
                    let mut countries = wants.countries.lock().unwrap_or_else(|e| e.into_inner());
                    *countries = ctx.wanted.take();
                }
                let (outcome, current) = made?;
                is_current.store(current, std::sync::atomic::Ordering::Relaxed);
                return Some(outcome);
            }
            if let Some((asked, origin, title_words)) = &all_page {
                let ctx = crate::catalog_route::Ctx {
                    origin,
                    secret: &secret,
                    image_cache: settings.number("imageCacheGb") > 0.0,
                    series_flag: settings.text("seriesFlag"),
                    title_words: title_words.as_ref(),
                    is_portal: is_portal?,
                    now_ms,
                };
                return catalog.answer(asked, &ctx);
            }
            if let Some((asked, origin)) = &details {
                let images = crate::catalog_page::ImageCtx {
                    origin,
                    secret: &secret,
                    image_cache: settings.number("imageCacheGb") > 0.0,
                };
                return catalog.details(asked, &images);
            }
            if let Some(config) = &account {
                // It locks the database itself, and not while a password is hashed.
                let made = crate::accounts_write::answer(&path, &db, &ctx, config, &body, size)?;
                let (outcome, follows) = Follows::of(made);
                after = Some(follows);
                return Some(outcome);
            }
            if path == "/api/auth/login" {
                // It locks the database itself, and not while the password is checked.
                let made = crate::auth::login(&db, &ctx, &login_config, &body)?;
                let (outcome, follows) = Follows::of(made);
                after = Some(follows);
                return Some(outcome);
            }
            if let Some(jellyfin) = jellyfin {
                let (start, answer) = match jellyfin {
                    Err(outcome) => return Some(outcome),
                    Ok(asked) => asked,
                };
                let known = answer.as_ref().ok().cloned().flatten();
                let config = &jellyfin_config;
                let made = crate::auth::jellyfin_finish(&db, &ctx, config, &start, answer);
                if made.is_some() || !crate::alone::is_on() {
                    return made;
                }
                let admins = &login_config.admin_email;
                let first = crate::first_sign_in::jellyfin(&db, &ctx, config, admins, &known?)?;
                after = Some(Follows {
                    letters: first.letters,
                    ..Follows::default()
                });
                return Some(first.outcome);
            }
            if let Some(keys) = &google_keys {
                let audience = login_config.google_client_id.clone();
                let verify = |token: &str| crate::google::verify(token, keys, &audience, now_ms);
                if let Some(made) = crate::auth::google(&db, &ctx, &login_config, &body, &verify) {
                    let (outcome, follows) = Follows::of(made);
                    after = Some(follows);
                    return Some(outcome);
                }
                if !crate::alone::is_on() {
                    return None;
                }
                let first = crate::first_sign_in::google(&db, &ctx, &login_config, &body, &verify)?;
                after = Some(Follows {
                    letters: first.letters,
                    ..Follows::default()
                });
                return Some(first.outcome);
            }
            if open_get.is_some() {
                return open_get;
            }
            let mut conn = db.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(kind) = match path.as_str() {
                "/api/v2/movie-groups" => Some("movie"),
                "/api/v2/series-groups" => Some("series"),
                _ => None,
            } {
                crate::catalog_groups::groups(&conn, kind, is_portal?)
            } else if path == "/api/v2/groups" {
                let shown = channel_groups.as_deref()?;
                let shown = (!is_every_group).then_some(shown);
                crate::catalog_groups::channel_groups(&conn, shown)
            } else if path == "/api/auth/setup/status" {
                crate::sign_in_page::setup_status(&conn, admin_password_set)
            } else if path == "/api/user/profile" {
                crate::account::profile(&conn, signed_in_as?)
            } else if path == "/api/auth/device/authorize" {
                crate::auth::authorize(&conn, &ctx, signed_in_as?, approver.as_ref()?, &body)
            } else if path == "/api/auth/refresh" {
                crate::auth::refresh(&mut conn, &ctx, &body)
            } else if path == "/api/auth/device/poll" {
                crate::auth::poll(&mut conn, &ctx, &body)
            } else if let (true, Some(origin)) = (path == "/api/auth/device/code", &origin) {
                crate::auth::device_code(&conn, &ctx, origin)
            } else {
                Some(crate::auth::logout(&conn, &ctx, &body))
            }
        });
        if let Some(event) = outcome.as_mut().and_then(|outcome| outcome.event.take()) {
            afterwards.record(event);
        }
        if let Some(follows) = after {
            afterwards.account(follows);
        }
        (outcome, reason)
    })
    .await
    .ok()?;
    let Some(outcome) = outcome else {
        *wanted.why.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
        let held = || wanted.countries.lock().unwrap_or_else(|e| e.into_inner());
        let asks_node = held().is_some();
        if !asks_node
            && let Some(route) = crate::left_to_node::route(parts.uri.path(), parts.uri.query())
        {
            state.counts.left(route, reason);
        }
        return None;
    };
    let peer_text = peer.to_string();
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let asked = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer_text, proto),
    };
    // jwt.ts authCheck's userId, as `${userId}` writes it; none without a valid token.
    let viewer = state
        .secret
        .get()
        .and_then(|s| {
            let authorization = parts.headers.get(header::AUTHORIZATION)?.to_str().ok();
            s.check_bearer(authorization, crate::time::now_ms() / 1000)
        })
        .and_then(|payload| payload.get("userId").map(crate::settings::js_string));
    let stamp = state.stamps.get().map(|s| s.for_viewer(viewer.as_deref()));
    let max_age = match kept {
        Some((crate::discover_route::Kept::Seconds(n), _)) => Some(n),
        Some(_) => None,
        None => CACHED
            .iter()
            .find(|(p, _)| *p == parts.uri.path())
            .map(|(_, n)| *n),
    };
    // For a year only when the version did not move while the answer was made. The viewer's own
    // rows are kept by their Home version.
    let personal = matches!(kept, Some((_, true)));
    let before = made_at.for_viewer(viewer.as_deref());
    let version = |s: &crate::api::Stamp| {
        if personal {
            s.home_version.clone()
        } else {
            s.catalog_version.clone()
        }
    };
    let now = stamp.as_ref().and_then(version);
    let year = now.is_some()
        && now == version(&before)
        && now == pinned_at
        && current.load(std::sync::atomic::Ordering::Relaxed);
    if outcome.status == StatusCode::OK
        && matches!(kept, Some((crate::discover_route::Kept::Tagged, _)))
    {
        return Some(crate::api::tagged(
            &asked,
            stamp.as_ref(),
            outcome.json,
            year,
        ));
    }
    // An install without categories: to the refresh.
    if outcome.status.is_redirection() {
        return Some(crate::api::moved(&asked, stamp.as_ref(), &outcome.json));
    }
    Some(match max_age {
        Some(max_age) if outcome.status == StatusCode::OK => {
            let keep = if year {
                crate::api::Keep::Year
            } else {
                crate::api::Keep::Seconds(max_age)
            };
            crate::api::cached(&asked, stamp.as_ref(), outcome.json, keep)
        }
        _ => {
            let mut response =
                crate::api::answer(&asked, stamp.as_ref(), outcome.status, outcome.json);
            if matches!(kept, Some((crate::discover_route::Kept::Never, _))) {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
            }
            response
        }
    })
}

/// The web app's page and files, answered here (web_app.rs), and logged as Node logs requests.
fn web_app(
    request: &Request<Incoming>,
    state: &State,
    peer: IpAddr,
    client: &str,
) -> Option<Response<Body>> {
    let started = std::time::Instant::now();
    let headers = request.headers();
    let peer_text = peer.to_string();
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let asked = Asked {
        method: request.method(),
        path: request.uri().path(),
        headers,
        secure: state.security.secure_request(&peer_text, proto),
    };
    let response = state.web_app.serve(&asked)?;
    state.access_log.line(format!(
        "{client}: {} {}{} --> {} ({} ms)",
        request.method(),
        request.uri().path(),
        logged_query(request.uri().query()),
        response.status().as_u16(),
        started.elapsed().as_millis()
    ));
    Some(response)
}

/// Sends one request to Node on a fresh connection; the socket is local, so setup is cheap.
async fn send(upstream: &Upstream, request: Request<Body>) -> Result<Response<Incoming>, BoxError> {
    macro_rules! exchange {
        ($stream:expr) => {{
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new($stream)).await?;
            tokio::spawn(async move {
                let _ = connection.with_upgrades().await;
            });
            Ok(sender.send_request(request).await?)
        }};
    }
    match upstream {
        #[cfg(unix)]
        Upstream::Socket(path) => exchange!(tokio::net::UnixStream::connect(path).await?),
        #[cfg(not(unix))]
        Upstream::Tcp(address) => {
            let stream = tokio::net::TcpStream::connect(address).await?;
            let _ = stream.set_nodelay(true);
            exchange!(stream)
        }
    }
}

/// The Node binary: `PORTALCAST_NODE`, else a `node` shipped beside this binary, else `node` on PATH.
fn node_binary() -> PathBuf {
    if let Some(node) = env("PORTALCAST_NODE") {
        return node.into();
    }
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| name.into())
}

/// Less memory for what lives shortly (measured: 17 MB at rest, 63 MB at the start's peak). An option on the command
/// line would win over NODE_OPTIONS, so it is left out when the owner set it there.
fn young_space(node_options: Option<&str>) -> Option<&'static str> {
    let is_set =
        node_options.is_some_and(|o| o.replace('_', "-").contains("--max-semi-space-size"));
    (!is_set).then_some("--max-semi-space-size=4")
}

fn node_entry() -> String {
    env("PORTALCAST_NODE_ENTRY").unwrap_or_else(|| "dist/server.js".into())
}

/// A folder only this user can open, for Node's socket, in `base` (/tmp, where others may write too).
#[cfg(unix)]
fn private_dir_in(base: &std::path::Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let make = |dir: &std::path::Path| std::fs::DirBuilder::new().mode(0o700).create(dir);
    let name = format!("portalcast-front-{}", std::process::id());
    let dir = base.join(&name);
    match make(&dir) {
        Ok(()) => return Ok(dir),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.to_string()),
    }
    // A name nobody can guess, short: a socket's path has about 100 bytes.
    let token = new_token()?;
    let fresh = base.join(format!("{name}-{}", &token[..16]));
    make(&fresh).map_err(|e| e.to_string())?;
    // A restarted container keeps /tmp and its PID: the folder from before serves again, but only a folder
    // (no link) of this user's, which the new one tells. Who else made it would get what Node is sent.
    let owner =
        |dir: &std::path::Path| std::fs::symlink_metadata(dir).map(|m| (m.is_dir(), m.uid()));
    let (_, own) = owner(&fresh).map_err(|e| e.to_string())?;
    if !owner(&dir).is_ok_and(|(is_dir, of)| is_dir && of == own) {
        return Ok(fresh);
    }
    let _ = std::fs::remove_dir(&fresh);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Node's socket and the control socket, in the private folder (loopback ports on Windows).
#[cfg(unix)]
async fn sockets() -> Result<Sockets, String> {
    let dir = private_dir_in(&std::env::temp_dir())?;
    let node = dir.join("node.sock");
    let control = dir.join("control.sock");
    let _ = std::fs::remove_file(&node);
    let _ = std::fs::remove_file(&control);
    let listener = tokio::net::UnixListener::bind(&control).map_err(|e| e.to_string())?;
    Ok(Sockets {
        env: vec![
            (
                "PORTALCAST_LISTEN_SOCKET",
                node.to_string_lossy().into_owned(),
            ),
            (
                "PORTALCAST_CONTROL_SOCKET",
                control.to_string_lossy().into_owned(),
            ),
        ],
        upstream: Upstream::Socket(node),
        control: Listener::Unix(listener),
    })
}

#[cfg(not(unix))]
async fn sockets() -> Result<Sockets, String> {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let address = probe.local_addr().map_err(|e| e.to_string())?;
    drop(probe);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let control_port = listener.local_addr().map_err(|e| e.to_string())?.port();
    Ok(Sockets {
        env: vec![
            ("PORT", address.port().to_string()),
            ("PORTALCAST_CONTROL_PORT", control_port.to_string()),
        ],
        upstream: Upstream::Tcp(address),
        control: Listener::Tcp(listener),
    })
}

/// Which areas this start holds itself, that Node must know of before its first request.
#[derive(Clone, Copy)]
struct Here {
    live: bool,
    jobs: bool,
    imdb: bool,
    online: bool,
    lists: bool,
    titles: bool,
    keeper: bool,
    figures: bool,
    failures: bool,
}

fn start_node(
    token: &str,
    env: &[(&'static str, String)],
    asks: crate::provider_side::Asks,
    here: Here,
) -> Result<Child, String> {
    let side = |is_here: bool| if is_here { "rust" } else { "node" };
    let mut command = Command::new(node_binary());
    command
        .args(young_space(self::env("NODE_OPTIONS").as_deref()))
        .arg(node_entry())
        .env("PORTALCAST_FRONT_TOKEN", token)
        // Always spelled out: Node's .env file adds what is missing, and must not decide this.
        .envs(asks.for_node())
        // Who holds the live connection (src/services/SocketService.ts).
        .env("PORTALCAST_LIVE", side(here.live))
        // Who runs the nightly jobs (src/services/jobsRust.ts).
        .env("PORTALCAST_JOBS", side(here.jobs))
        // Who builds the IMDb index (src/services/jobsRust.ts imdbFromRust).
        .env("PORTALCAST_IMDB", side(here.imdb))
        // Who fetches the online lists of Home and Sports (src/content/onlineFromRust.ts).
        .env("PORTALCAST_ONLINE", side(here.online))
        // Who keeps the provider's lists (src/content/listsFromRust.ts).
        .env("PORTALCAST_LISTS", side(here.lists))
        // Who keeps the titles, and the catalog's version and file (src/content/titlesFromRust.ts).
        .env("PORTALCAST_TITLES", side(here.titles))
        .env("PORTALCAST_KEEPER", side(here.keeper))
        // Who keeps Admin's figures (src/services/figuresFromRust.ts).
        .env("PORTALCAST_FIGURES", side(here.figures))
        // Who writes the broken streams' rows (src/services/StreamFailures.ts).
        .env("PORTALCAST_FAILURES", side(here.failures))
        // The program Node may start for a catalog build (setting catalogBuild = rust).
        .envs(
            std::env::current_exe()
                .ok()
                .filter(|path| path.is_absolute())
                .map(|path| ("PORTALCAST_FRONT_PROGRAM", path)),
        )
        // Node stops when this pipe closes, so it never outlives the front door, even after a crash.
        .env("PORTALCAST_PARENT_STDIN", "1")
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    command
        .spawn()
        .map_err(|e| format!("cannot start Node: {e}"))
}

async fn wait_healthy(upstream: &Upstream, child: &mut Child) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    let mut next_log = started + NODE_WAIT_LOG;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("Node exited during start-up ({status})"));
        }
        let request = Request::get("/api/health")
            .header(header::HOST, "localhost")
            .body(body::empty())
            .map_err(|e| e.to_string())?;
        if let Ok(response) = send(upstream, request).await
            && response.status() == StatusCode::OK
        {
            return Ok(());
        }
        let now = tokio::time::Instant::now();
        if now >= next_log {
            log(
                serde_json::json!({ "event": "front_waiting_for_node", "seconds": (now - started).as_secs() }),
            );
            next_log = now + NODE_WAIT_LOG;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_folder_of_the_sockets_is_taken_again_but_no_link() {
        let base = crate::db::test_folder().join(format!("pc-front-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let usual = base.join(format!("portalcast-front-{}", std::process::id()));
        std::os::unix::fs::symlink(&elsewhere, &usual).unwrap();
        let made = private_dir_in(&base).unwrap();
        assert_ne!(made, usual);
        assert!(std::fs::symlink_metadata(&made).unwrap().is_dir());
        std::fs::remove_file(&usual).unwrap();
        assert_eq!(private_dir_in(&base).unwrap(), usual);
        assert_eq!(private_dir_in(&base).unwrap(), usual, "after a restart");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_owners_young_space_wins() {
        let ours = Some("--max-semi-space-size=4");
        assert_eq!(young_space(None), ours);
        assert_eq!(young_space(Some("--max-old-space-size=768")), ours);
        for owners in [
            "--max-semi-space-size=16",
            "--expose-gc --max_semi_space_size=8",
        ] {
            assert_eq!(young_space(Some(owners)), None, "{owners}");
        }
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        map
    }

    fn admin_parts(method: &str, pairs: &[(&str, &str)]) -> hyper::http::request::Parts {
        let mut request = Request::builder().method(method).uri("/api/admin/users/7");
        for (name, value) in pairs {
            request = request.header(*name, *value);
        }
        request.body(()).unwrap().into_parts().0
    }

    #[test]
    fn an_admin_body_without_a_length_is_read_here() {
        let most = MAX_ANSWERED_BODY;
        let json = ("content-type", "application/json");
        // Chunked, as Node reads it.
        let chunked = [("transfer-encoding", "chunked"), json];
        assert!(admin_body_is_read_here(&admin_parts("PUT", &chunked), most));
        assert!(admin_body_is_read_here(
            &admin_parts("DELETE", &chunked),
            most
        ));
        // No body at all, or a delete that declares one.
        assert!(admin_body_is_read_here(&admin_parts("DELETE", &[]), most));
        assert!(admin_body_is_read_here(
            &admin_parts("DELETE", &[("content-length", "2"), json]),
            most
        ));
        // Not read here: a coding, a length beside chunked, a length over the limit.
        let coded = [("content-encoding", "gzip"), ("content-length", "2"), json];
        assert!(!admin_body_is_read_here(&admin_parts("PUT", &coded), most));
        let long = [("content-length", "70000"), json];
        assert!(!admin_body_is_read_here(&admin_parts("PUT", &long), most));
    }

    /// A body whose sender went quiet.
    struct Stalled;

    impl hyper::body::Body for Stalled {
        type Data = bytes::Bytes;
        type Error = BoxError;
        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<bytes::Bytes>, BoxError>>> {
            std::task::Poll::Pending
        }
    }

    #[tokio::test]
    async fn a_body_that_stalls_is_given_up_on() {
        let body = Stalled.boxed_unsync();
        let read = admin_body_within(body, MAX_ANSWERED_BODY, Duration::from_millis(50)).await;
        assert_eq!(read.unwrap_err(), StatusCode::REQUEST_TIMEOUT);
    }

    #[test]
    fn a_body_that_is_not_json_is_refused_whatever_the_method() {
        let said = crate::admin_settings::json_in(&bytes::Bytes::from_static(b"{nope"));
        assert_eq!(said.unwrap_err().status, 400);
    }

    #[tokio::test]
    async fn a_body_without_a_length_is_held_to_the_limit() {
        let body = |n: usize| {
            http_body_util::Full::new(bytes::Bytes::from(vec![b'a'; n]))
                .map_err(|never| match never {})
                .boxed_unsync()
        };
        let read = whole_body_within(body(MAX_ANSWERED_BODY), MAX_ANSWERED_BODY).await;
        assert_eq!(read.unwrap().len(), MAX_ANSWERED_BODY);
        let over = whole_body_within(body(MAX_ANSWERED_BODY + 1), MAX_ANSWERED_BODY).await;
        assert_eq!(over.unwrap_err(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn a_log_line_holds_printable_text_only() {
        assert_eq!(printable("/%zz~"), "/%zz~");
        assert_eq!(
            printable("/a \u{1b}[2J\u{7f}\u{202e}é"),
            "/a%20%1B[2J%7F%E2%80%AE%C3%A9"
        );
    }

    #[test]
    fn hop_by_hop_headers_are_not_forwarded() {
        let mut map = headers(&[
            ("connection", "keep-alive, x-private-hop"),
            ("keep-alive", "timeout=5"),
            ("x-private-hop", "1"),
            ("transfer-encoding", "chunked"),
            ("authorization", "Bearer abc"),
            ("x-forwarded-for", "203.0.113.9"),
        ]);
        strip_hop_by_hop(&mut map);
        let mut left: Vec<&str> = map.keys().map(|k| k.as_str()).collect();
        left.sort_unstable();
        assert_eq!(left, ["authorization", "x-forwarded-for"]);
    }

    #[test]
    fn a_client_cannot_choose_its_address() {
        let mut map = headers(&[
            ("x-portalcast-front", "guess"),
            ("x-portalcast-peer", "10.0.0.1"),
        ]);
        let token = HeaderValue::from_static("t0ken");
        upstream_headers(
            &mut map,
            &token,
            "203.0.113.9".parse().unwrap(),
            None,
            Gate::Pass,
        );
        assert_eq!(map.get_all("x-portalcast-front").iter().count(), 1);
        assert_eq!(map["x-portalcast-front"], "t0ken");
        assert_eq!(map.get_all("x-portalcast-peer").iter().count(), 1);
        assert_eq!(map["x-portalcast-peer"], "203.0.113.9");
    }

    #[test]
    fn websocket_upgrades_are_kept() {
        let mut map = headers(&[
            ("connection", "keep-alive, Upgrade"),
            ("upgrade", "websocket"),
        ]);
        let upgrade = upgrade_of(&map);
        assert_eq!(
            upgrade.as_ref().map(|v| v.as_bytes()),
            Some(&b"websocket"[..])
        );
        upstream_headers(
            &mut map,
            &HeaderValue::from_static("t"),
            "::1".parse().unwrap(),
            upgrade,
            Gate::Pass,
        );
        assert_eq!(map["connection"], "upgrade");
        assert_eq!(map["upgrade"], "websocket");
    }

    #[test]
    fn the_gate_decision_reaches_node_and_a_client_cannot_send_one() {
        let mut map = headers(&[("x-portalcast-gate", "banned")]);
        upstream_headers(
            &mut map,
            &HeaderValue::from_static("t"),
            "203.0.113.9".parse().unwrap(),
            None,
            Gate::Pass,
        );
        assert!(map.get("x-portalcast-gate").is_none());
        upstream_headers(
            &mut map,
            &HeaderValue::from_static("t"),
            "203.0.113.9".parse().unwrap(),
            None,
            Gate::Suspicious,
        );
        assert_eq!(map["x-portalcast-gate"], "suspicious");
    }

    #[test]
    fn requests_nobody_can_read_are_told_apart() {
        let said = |target: &str, host: &[u8]| {
            let request = Request::builder().uri(target);
            let request = request.header(header::HOST, HeaderValue::from_bytes(host).unwrap());
            is_readable(&request.body(()).unwrap())
        };
        for host in [
            "localhost",
            "a_b.example:8080",
            "192.168.1.5:3010",
            "[::1]:3000",
            "",
        ] {
            assert!(said("/a%20b?x=%", host.as_bytes()), "{host}");
        }
        for host in ["[fe80::1%25eth0]", "[fe80::1%eth0]:3000"] {
            assert!(said("/", host.as_bytes()), "{host}");
        }
        for host in [
            "[",
            "a b",
            "a:99999",
            "[fe80::1%eth0",
            "[x%eth0]",
            "[::1]%a]",
            "a%zz",
        ] {
            assert!(!said("/", host.as_bytes()), "{host}");
        }
        assert!(!said("/", b"caf\xe9"));
        assert!(!said("*", b"a") && !said("/%%32e/x", b"a"));
    }

    #[test]
    fn a_target_is_routed_by_its_plain_path() {
        let said = |target: &str| routed(&target.parse().unwrap()).map(|uri| uri.to_string());
        assert_eq!(said("/api/v2/movies?a=%61"), None);
        assert_eq!(said("/%61pi/x?a=%61"), Some("/api/x?a=%61".into()));
        assert_eq!(said("/a%20b/%41"), Some("/a%20b/A".into()));
        assert_eq!(said("/a%20b"), None);
        assert_eq!(said("/a/../%61pi"), Some("/api".into()));
    }

    #[test]
    fn targets_read_as_hapi_reads_them() {
        let said = |target: &str| parsed_target(target).map(|(path, _)| path);
        let raw = |target: &str| parsed_target(target).map(|(_, raw)| raw);
        assert_eq!(
            parsed_target("/api/v2/movies?page=2"),
            Some(("/api/v2/movies".into(), "/api/v2/movies?page=2".into()))
        );
        assert_eq!(parsed_target("/a/../b?"), Some(("/b".into(), "/b".into())));
        assert_eq!(raw("/caf\u{e9}"), Some("/caf%C3%A9".into()));
        assert_eq!(said("/%61pi/%2e%2E/b%2fc"), Some("/b%2Fc".into()));
        // No other host, and no way round the checks.
        assert_eq!(said("//evil.example/x"), Some("//evil.example/x".into()));
        assert_eq!(said("//../api/auth/login"), Some("/api/auth/login".into()));
        assert_eq!(raw("//evil.example/x"), Some("//evil.example/x".into()));
        assert_eq!(
            said("/\\[/%2e%2e/api/auth/login"),
            Some("/api/auth/login".into())
        );
        // A `\` leads nowhere.
        assert_eq!(
            said("/api/admin/users/5\\..\\..\\x"),
            Some("/api/admin/users/5\\..\\..\\x".into())
        );
        assert_eq!(parsed_target("http://x/y"), None);
    }

    #[test]
    fn mapped_ipv4_peers_read_as_ipv4() {
        let ip: IpAddr = "::ffff:192.168.1.20".parse().unwrap();
        assert_eq!(ip.to_canonical().to_string(), "192.168.1.20");
    }
}
