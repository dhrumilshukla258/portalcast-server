//! The provider asked from here, by all of the server: Rust's routes, and Node's by the control socket
//! (src/providers/rust.ts). On with the start-up value `PORTALCAST_PROVIDER=rust` alone, which Node gets
//! from here (`Asks`): never both, for one account is one device.
//!
//! - **M3U apart.** A playlist has no session: it has a start-up value of its own, `PORTALCAST_M3U=rust`, and
//!   needs no lock. With a profile of a kind that is not asked from here, or none, Node goes on as it is.
//! - **There is no other way.** What fails here is not asked by Node instead. Without a client (the
//!   profile does not open, another server holds the lock) the provider is "down", and nobody asks it.
//! - Node says when the profile is there (`switch`), at the start and after an admin's action. The first
//!   never lifts a brake. With the second the old client stops before the new profile is read.
//! - A second server on the same data folder finds the lock held, and asks nobody.

use crate::body::Body;
use crate::provider_door::{self, Answer, AskText, Door, Op, ProviderDoor};
use crate::provider_downloads::Files;
use crate::provider_http::Client;
use crate::provider_json::quoted;
use crate::provider_m3u::M3u;
use crate::provider_pace::{Knobs, KnobsNow, SystemClock, Way, locked};
use crate::provider_profile::{Defaults, Kept, Kind, Profile};
use crate::provider_stalker::{Given, LinkAsk, ListAsk, Stalker, door_answer, param_of};
use crate::provider_standing::Standing;
use crate::provider_wire::{HttpWire, Power, Trouble};
use crate::provider_xtream::{Expiry, TitleAsk, Xtream};
use crate::security::Security;
use serde_json::{Value, json};
use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a sign-in under way may take when the server stops, and then what is still to be written.
const LAST_SIGN_IN_MS: u64 = 4000;
const LAST_WRITES: Duration = Duration::from_secs(2);
const LOCK: &str = "provider.lock";
/// Where Node writes a day as text (src/infra/providerDoor.ts).
const DATE: &str = "/__front/date";

/// What is asked from here in this run; Node asks the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Asks {
    /// Stalker and Xtream.
    pub accounts: bool,
    pub playlists: bool,
}

impl Asks {
    /// Decided once. Node is told in its environment, so its own .env file has no say.
    pub fn at_start() -> Asks {
        let wanted = Asks {
            accounts: Power::at_start().is_on(),
            playlists: Power::for_playlists().is_on(),
        };
        let is_direct = crate::upstream::environment_is_direct();
        if is_direct {
            return wanted;
        }
        if wanted.any() {
            crate::log(json!({
                "event": "provider_left_to_node", "why": "an outbound proxy or own certificates are set",
            }));
        }
        Asks::default()
    }

    pub fn any(self) -> bool {
        self.accounts || self.playlists
    }

    /// For Node's environment (src/providers/askedHere.ts).
    pub fn for_node(self) -> [(&'static str, &'static str); 2] {
        let side = |is_here: bool| if is_here { "rust" } else { "node" };
        [
            ("PORTALCAST_PROVIDER", side(self.accounts)),
            ("PORTALCAST_M3U", side(self.playlists)),
        ]
    }

    fn is_ours(self, kind: Kind) -> bool {
        match kind {
            Kind::Stalker | Kind::Xtream => self.accounts,
            Kind::M3u => self.playlists,
        }
    }
}

/// Whom questions go to now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Now {
    /// The profile is not known yet, or no client can be made of it.
    Nobody,
    Stalker,
    Xtream,
    M3u,
    /// A profile of a kind that Node asks, or none.
    Node,
}

/// The profile that is asked now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AskedProfile {
    pub id: i64,
    pub kind: Kind,
    /// Another one after every switch and every edit, with the same `id` too: what began with one turn has
    /// nothing to do with the provider of the next.
    pub turn: u64,
}

pub struct Side {
    asks: Asks,
    stalker: Stalker,
    xtream: Xtream,
    m3u: M3u,
    kept: Arc<Kept>,
    files: Files,
    /// To see whether a playlist's server is there.
    playlist_server: Files,
    knobs: KnobsNow,
    database: PathBuf,
    key: [u8; 32],
    now: Mutex<Now>,
    /// None: nobody is asked, or a switch is under way.
    asked: Mutex<Option<AskedProfile>>,
    turns: AtomicU64,
    /// What Node starts a profile with, as it last said it.
    defaults: Mutex<Value>,
    /// Held as long as there is a client with an account.
    lock: Mutex<Option<File>>,
    /// The file system can't lock: a second server would not be noticed.
    has_no_locks: AtomicBool,
    /// One switch after the other.
    switching: tokio::sync::Mutex<()>,
}

/// The settings as Admin has them at this moment.
fn knobs_of(security: Arc<Security>) -> KnobsNow {
    Arc::new(move || {
        let settings = security.settings();
        let number = |key: &str| settings.number(key).max(0.0) as u64;
        let count = |key: &str| u32::try_from(number(key)).unwrap_or(u32::MAX);
        Knobs {
            provider_timeout_ms: number("providerTimeoutMs"),
            api_retries: count("apiRetries"),
            background_gap_ms: number("portalBackgroundGapMs"),
            breaker_failures: count("cbFailureThreshold"),
            breaker_window_ms: number("cbFailureWindowMs"),
            breaker_cooldown_ms: number("cbCooldownMs"),
            home_network_streams: settings.flag("homeNetworkStreams"),
        }
    })
}

impl Side {
    /// Without a profile: it asks nobody until `switch`. `key`: opens the stored credentials.
    pub fn new(database: PathBuf, key: [u8; 32], security: Arc<Security>, asks: Asks) -> Arc<Side> {
        let knobs = knobs_of(security);
        let client = Client::new(Arc::default());
        let wire = Arc::new(HttpWire::new(client, knobs.clone(), Power::at_start()));
        let kept = Arc::new(Kept::new(database.clone(), key));
        let clock = Arc::new(SystemClock::default());
        let client = Client::fetching(Arc::default());
        let playlists = HttpWire::new(client, knobs.clone(), Power::for_playlists());
        let data = database.parent().map(PathBuf::from).unwrap_or_default();
        Arc::new(Side {
            asks,
            stalker: Stalker::new(wire.clone(), clock.clone(), kept.clone(), knobs.clone()),
            xtream: Xtream::new(wire, clock.clone(), kept.clone(), knobs.clone()),
            m3u: M3u::new(Arc::new(playlists), clock, data),
            kept,
            files: Files::new(Power::at_start()),
            playlist_server: Files::new(Power::for_playlists()),
            knobs,
            database,
            key,
            now: Mutex::new(Now::Nobody),
            asked: Mutex::default(),
            turns: AtomicU64::new(0),
            defaults: Mutex::default(),
            lock: Mutex::default(),
            has_no_locks: AtomicBool::new(false),
            switching: tokio::sync::Mutex::default(),
        })
    }

    pub fn now(&self) -> Now {
        *locked(&self.now)
    }

    /// The profile that is asked now. None: there is none, or it is being switched.
    pub fn asked(&self) -> Option<AskedProfile> {
        *locked(&self.asked)
    }

    /// `providerDefaults()` (src/config/server.ts).
    pub fn defaults(&self) -> Value {
        locked(&self.defaults).clone()
    }

    /// isIdle: whether nothing was asked for `ms`.
    pub async fn is_idle(&self, ms: u64) -> bool {
        let asked = json!({ "op": "idle", "args": { "ms": ms } });
        self.answer(&asked).await.starts_with("{\"ok\":true")
    }

    /// Whether the provider is known to be away, slow or refusing us at this moment, or nobody asks it: what a
    /// stream of it answers now says nothing about the title (failure_rows.rs).
    pub fn is_away(&self) -> bool {
        match self.now() {
            Now::Nobody => true,
            Now::Node => false,
            _ if self.asked().is_none() => true,
            Now::Stalker => self.stalker.is_away(),
            Now::Xtream => self.xtream.is_away(),
            Now::M3u => self.m3u.list().is_none_or(|list| list.waits()[0].is_some()),
        }
    }

    /// What the provider said of the account so far.
    pub fn standing(&self) -> Standing {
        match self.now() {
            Now::Stalker => self.stalker.standing(),
            Now::Xtream => self.xtream.standing(),
            Now::M3u => Standing {
                ends: None,
                refused: self.m3u.list().and_then(|list| list.refused()),
            },
            Now::Nobody | Now::Node => Standing::default(),
        }
    }

    /// Has an Xtream provider say when the account ends. False: it was not asked, for a portal says it by itself, a
    /// playlist never, and one that is away or refuses the account is left alone.
    pub async fn ask_standing(&self) -> bool {
        if self.now() != Now::Xtream || self.is_away() {
            return false;
        }
        match self.xtream.account() {
            Some(account) => account.expiry().await.is_ok(),
            None => false,
        }
    }

    /// The slot of the profile that is asked now. None: nobody is, or by Node.
    pub fn slot(&self) -> Option<u64> {
        match self.now() {
            Now::Stalker => self.stalker.session().map(|s| s.slot()),
            Now::Xtream => self.xtream.account().map(|a| a.slot()),
            Now::M3u => self.m3u.list().map(|l| l.slot()),
            Now::Nobody | Now::Node => None,
        }
    }

    /// Makes sure that this server alone asks. A file system without locks can't tell: then it does, and
    /// Admin's overview says so.
    fn take_lock(&self) -> Result<(), String> {
        let mut lock = locked(&self.lock);
        if lock.is_some() {
            return Ok(());
        }
        let path = self.database.with_file_name(LOCK);
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path);
        // On a disk that became read-only the one of before can still be locked, and films go on.
        let is_read_only = file.as_ref().is_err_and(|error| {
            let kind = error.kind();
            matches!(
                kind,
                ErrorKind::ReadOnlyFilesystem | ErrorKind::PermissionDenied
            )
        });
        let file = match file {
            Err(error) if is_read_only => File::open(&path).map_err(|_| error),
            file => file,
        };
        let file = file.map_err(|error| format!("{LOCK} in the data folder: {error}"))?;
        let has_lock = is_locked(file.try_lock(), is_read_only)?;
        self.has_no_locks.store(!has_lock, Ordering::Release);
        *lock = Some(file);
        Ok(())
    }

    /// Takes the active profile from the database. `by_hand`: an admin saved or switched it, so what
    /// failed before counts no more; else the server starts, and saying it twice changes nothing.
    pub async fn switch(
        self: &Arc<Self>,
        by_hand: bool,
        defaults: Value,
        is_direct: bool,
    ) -> Result<Now, String> {
        let always = || true;
        let made = self.switch_if(by_hand, defaults, is_direct, &always);
        made.await.unwrap_or(Err("the switch was given up".into()))
    }

    /// The same if `is_wanted` still says so once it is this one's turn. None: it does not, and nothing was done.
    pub async fn switch_if(
        self: &Arc<Self>,
        by_hand: bool,
        defaults: Value,
        is_direct: bool,
        is_wanted: &(dyn Fn() -> bool + Sync),
    ) -> Option<Result<Now, String>> {
        let _one = self.switching.lock().await;
        if !is_wanted() {
            return None;
        }
        if by_hand {
            *locked(&self.asked) = None;
            self.stalker.hold();
            self.xtream.hold();
        }
        *locked(&self.defaults) = defaults.clone();
        let me = self.clone();
        let taken = tokio::task::spawn_blocking(move || {
            me.take(by_hand, &Defaults::from_json(defaults), is_direct)
        });
        let taken = taken.await.unwrap_or(Err("the switch was given up".into()));
        if taken.is_err() && (by_hand || self.now() == Now::Nobody) {
            // Never the old one.
            *locked(&self.asked) = None;
            self.stalker.start(None);
            self.xtream.start(None);
            self.m3u.start(None);
            *locked(&self.now) = Now::Nobody;
        }
        let why = taken.as_ref().err();
        crate::log(json!({
            "event": "provider_profile", "asked_by": "rust", "by_hand": by_hand,
            "now": format!("{:?}", self.now()).to_lowercase(), "error": why,
        }));
        Some(taken)
    }

    fn take(&self, by_hand: bool, defaults: &Defaults, is_direct: bool) -> Result<Now, String> {
        let conn = crate::db::open(&self.database).map_err(|e| e.to_string())?;
        let is_direct = is_direct && crate::upstream::environment_is_direct();
        let is_ours = |kind| self.asks.is_ours(kind);
        let profile = Profile::active(&conn, &self.key, defaults, is_direct, is_ours)?;
        drop(conn);
        let now = match profile.as_ref().map(|profile| profile.kind) {
            Some(Kind::Stalker) => Now::Stalker,
            Some(Kind::Xtream) => Now::Xtream,
            Some(Kind::M3u) => Now::M3u,
            None => Now::Node,
        };
        if matches!(now, Now::Node | Now::M3u) {
            // No account is asked from here.
            *locked(&self.lock) = None;
            self.has_no_locks.store(false, Ordering::Release);
        } else {
            self.take_lock()?;
        }
        let asked = profile.as_ref().map(|profile| (profile.id, profile.kind));
        // Each takes only its own kind, and lets the other go.
        if by_hand {
            no_error(self.stalker.switch(profile.clone()))?;
            self.xtream.switch(profile.clone());
            self.m3u.switch(profile);
        } else {
            no_error(self.stalker.start(profile.clone()))?;
            self.xtream.start(profile.clone());
            self.m3u.start(profile);
        }
        *locked(&self.now) = now;
        let mut before = locked(&self.asked);
        let is_same = before.map(|before| (before.id, before.kind)) == asked;
        if by_hand || !is_same {
            *before = asked.map(|(id, kind)| AskedProfile {
                id,
                kind,
                turn: self.turns.fetch_add(1, Ordering::Relaxed),
            });
        }
        Ok(now)
    }

    /// The end, about six seconds at most: nothing new is asked, a sign-in under way may end, and what
    /// is to be kept is on the disk.
    pub async fn stop(&self) {
        self.xtream.hold();
        self.m3u.start(None);
        self.stalker.stop(LAST_SIGN_IN_MS).await;
        self.kept.written(LAST_WRITES).await;
    }

    /// For Node's counts (`POST /__front/outbound`).
    pub fn outbound(&self) -> impl Iterator<Item = Value> {
        let all = [
            self.stalker.counts(),
            self.xtream.counts(),
            self.m3u.counts(),
        ];
        let all = all.map(|counts| counts.take());
        all.into_iter().flatten()
    }

    // ---- Node's questions ---------------------------------------------------------------------------

    /// `{op, args, background}` from src/providers/rust.ts, answered as text:
    /// `{"ok":…,"slot":n}`, `{"down":true}` or `{"failed":status|null,"paused":bool}`.
    pub async fn answer(&self, asked: &Value) -> String {
        let op = asked["op"].as_str().unwrap_or_default();
        let way = match asked["background"] == true {
            true => Way::Background,
            false => Way::Person,
        };
        if op == "alive" {
            let json = self.is_alive().await.to_string();
            return format!("{{\"ok\":{json},\"slot\":0}}");
        }
        let got = match self.now() {
            Now::Stalker => self.ask_stalker(op, &asked["args"], way).await,
            Now::Xtream => self.ask_xtream(op, &asked["args"], way).await,
            Now::M3u => self.ask_m3u(op, &asked["args"]).await,
            Now::Nobody | Now::Node => Err(Trouble::Away),
        };
        match got {
            Ok(given) => format!("{{\"ok\":{},\"slot\":{}}}", given.json, given.slot),
            Err(trouble) if trouble.is_down() => r#"{"down":true}"#.into(),
            Err(trouble) => {
                let is_paused = matches!(trouble, Trouble::Paused { .. });
                json!({ "failed": trouble.status(), "paused": is_paused }).to_string()
            }
        }
    }

    /// For the health check (src/services/portalHealth.ts), when nothing was asked for a while.
    async fn is_alive(&self) -> bool {
        const NAME: &str = "portal health";
        match self.now() {
            Now::Stalker => {
                let Some(session) = self.stalker.session() else {
                    return false;
                };
                self.stalker.counts().asked(NAME);
                let home_network = session.may_reach_home();
                self.files.knock(session.facts(), home_network).await
            }
            Now::Xtream => {
                let Some(account) = self.xtream.account() else {
                    return false;
                };
                self.xtream.counts().asked(NAME);
                let home_network = account.may_reach_home();
                self.files.knock(account.facts(), home_network).await
            }
            Now::M3u => {
                let Some(list) = self.m3u.list() else {
                    return false;
                };
                let Some((url, facts)) = list.server() else {
                    return false;
                };
                self.m3u.counts().asked(NAME);
                let home_network = (self.knobs)().home_network_streams;
                let server = &self.playlist_server;
                server.knock_at(&url, facts, home_network).await
            }
            Now::Nobody | Now::Node => false,
        }
    }

    async fn ask_stalker(&self, op: &str, args: &Value, way: Way) -> Result<Given, Trouble> {
        let session = self.stalker.session().ok_or(Trouble::Switched)?;
        let text = |name: &str| args[name].as_str().unwrap_or_default();
        match op {
            "movies" => session.movies(ListAsk::from_args(args), way).await,
            "series" => session.series(ListAsk::from_args(args), way).await,
            "movie_link" => session.movie_link(LinkAsk::from_args(args)).await,
            "series_link" => session.series_link(LinkAsk::from_args(args)).await,
            "channel_groups" => session.channel_groups(way).await,
            "channels" => session.channels(way).await,
            "movie_groups" => session.movie_groups(way).await,
            "series_groups" => session.series_groups(way).await,
            "epg" => session.guide(text("id"), args["date"].as_str(), way).await,
            "channel_link" => session.channel_link(text("cmd"), times_of(args)).await,
            "vod_link" => {
                let series = param_of(args.get("series"));
                session.command_link(text("cmd"), series).await
            }
            "live_address" => {
                let address = session.live_address(text("cmd"), times_of(args)).await;
                Ok(plain(address.map_or("null".into(), |a| quoted(&a))))
            }
            "expiry" => Ok(session.expiry().await),
            "token" => {
                let token = session.token(args["refresh"] == true).await?;
                Ok(plain(quoted(&token)))
            }
            "new_token" => Ok(plain(quoted(&session.new_token().await?))),
            "forget" => {
                session.forget();
                Ok(plain("null".into()))
            }
            "idle" => Ok(plain(session.is_idle(ms_of(args)).to_string())),
            "pace" => {
                let waits = self.stalker.sign_in_waits();
                Ok(plain(self.pace_of(self.stalker.pace(), waits, None)))
            }
            _ => Err(Trouble::Unreadable("no such question")),
        }
    }

    async fn ask_xtream(&self, op: &str, args: &Value, way: Way) -> Result<Given, Trouble> {
        let account = self.xtream.account().ok_or(Trouble::Switched)?;
        let text = |name: &str| args[name].as_str().unwrap_or_default();
        match op {
            "movies" => account.movies(TitleAsk::from_args(args), way).await,
            "series" => account.series(TitleAsk::from_args(args), way).await,
            "movie_link" => account.movie_link(LinkAsk::from_args(args)).await,
            "series_link" => account.series_link(LinkAsk::from_args(args)).await,
            "channel_groups" => account.channel_groups(way).await,
            "channels" => account.channels(way).await,
            "movie_groups" => account.movie_groups(way).await,
            "series_groups" => account.series_groups(way).await,
            "epg" => account.guide(text("id"), way).await,
            "channel_link" => Ok(account.channel_link(text("cmd"))),
            "vod_link" => Ok(account.command_link(text("cmd"))),
            // Node writes the day (`{"at": milliseconds}`); a text is the provider's own.
            "expiry" => Ok(plain(match account.expiry().await? {
                Expiry::Text(json) => json,
                Expiry::At(ms) => json!({ "at": ms }).to_string(),
            })),
            "token" => account.token().await,
            "forget" => {
                account.forget();
                Ok(plain("null".into()))
            }
            "idle" => Ok(plain(account.is_idle(ms_of(args)).to_string())),
            "pace" => {
                let waits = self.xtream.account_waits();
                Ok(plain(self.pace_of(self.xtream.pace(), waits, None)))
            }
            _ => Err(Trouble::Unreadable("no such question")),
        }
    }

    async fn ask_m3u(&self, op: &str, args: &Value) -> Result<Given, Trouble> {
        let list = self.m3u.list().ok_or(Trouble::Switched)?;
        let text = |name: &str| args[name].as_str().unwrap_or_default();
        match op {
            "movies" => list.movies(TitleAsk::from_args(args)).await,
            "series" => list.series(TitleAsk::from_args(args)).await,
            "movie_link" => list.movie_link(LinkAsk::from_args(args)).await,
            "series_link" => list.series_link(LinkAsk::from_args(args)).await,
            "channel_groups" => list.channel_groups().await,
            "channels" => list.channels().await,
            "movie_groups" => list.movie_groups().await,
            "series_groups" => list.series_groups().await,
            "epg" => list.guide(text("id")).await,
            "channel_link" => Ok(list.channel_link(text("cmd"))),
            "vod_link" => Ok(list.command_link(text("cmd"))),
            "expiry" => Ok(list.expiry()),
            "token" => Ok(list.token()),
            "forget" => {
                list.forget();
                Ok(plain("null".into()))
            }
            "idle" => Ok(plain(list.is_idle(ms_of(args)).to_string())),
            "pace" => {
                let [playlist, guide] = list.waits();
                Ok(plain(self.pace_of(Vec::new(), playlist, guide)))
            }
            _ => Err(Trouble::Unreadable("no such question")),
        }
    }

    /// A file of a Stalker portal, for Node to hand on: `{id, series, isSeries, cmd}` or `{path}`. None:
    /// there is no such file.
    pub async fn download(&self, asked: &Value) -> Result<Option<hyper::Response<Body>>, String> {
        let session = match self.now() {
            Now::Stalker => self.stalker.session(),
            _ => None,
        };
        let session = session.ok_or("the provider is no portal now")?;
        self.files.file(&session, asked).await
    }

    /// For Admin's overview: `{portals, signIn, guide, hasNoLocks}`. `portals` as portalPaceState gives it;
    /// `signIn`: `{forMs, why}` while a failed sign-in is waited out, for then nobody should go back to
    /// Node, which knows nothing of it. For a playlist: its download, and `guide` that of the guide.
    fn pace_of(&self, portals: Vec<(u64, u64, u32)>, sign_in: Waits, guide: Waits) -> String {
        let waits = |waits: Waits| waits.map(|(ms, why)| json!({ "forMs": ms, "why": why }));
        let portals = portals.iter().map(|(gap, paused, strikes)| {
            json!({ "gapMs": gap, "pausedForMs": paused, "strikes": strikes })
        });
        json!({
            "portals": portals.collect::<Vec<_>>(),
            "signIn": waits(sign_in),
            "guide": waits(guide),
            "hasNoLocks": self.has_no_locks.load(Ordering::Acquire),
        })
        .to_string()
    }

    // ---- Rust's own ---------------------------------------------------------------------------------

    /// What live_portal.rs asks Node (src/infra/liveCalls.ts), answered here. None: it is Node's, as is every other
    /// question (a title that is gone, title_open.rs).
    pub async fn live_call(&self, path: &str, message: &Value) -> Option<Result<Value, String>> {
        match (self.now(), path) {
            (Now::Node, _) => None,
            // For the watchdog, which never runs.
            (_, "/__front/active-channel") => Some(Ok(json!({ "ok": true }))),
            (Now::Stalker, "/__front/channel-link") => {
                let Some(session) = self.stalker.session() else {
                    return Some(Err("the provider is not asked now".into()));
                };
                let cmd = message["cmd"].as_str().unwrap_or_default();
                let url = session.live_address(cmd, times_of(message)).await;
                Some(Ok(json!({ "url": url })))
            }
            // As liveCalls.ts: the live route knows what to do.
            (Now::Xtream | Now::M3u, "/__front/channel-link") => {
                Some(Err("409 the provider is no portal".into()))
            }
            (Now::Nobody, "/__front/channel-link") => {
                Some(Err("the provider is not asked now".into()))
            }
            _ => None,
        }
    }
}

/// Whether the lock holds. False: the file system has none, and a second server would not be noticed. Err: nobody asks
/// the provider from here. A file that could only be opened to read must give a lock: a share (NFS) refuses one
/// there and may well have one for a server that can write.
fn is_locked(locked: Result<(), TryLockError>, is_read_only: bool) -> Result<bool, String> {
    match locked {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => {
            Err("another server on this data folder asks the provider".into())
        }
        Err(TryLockError::Error(error)) if is_read_only => Err(format!(
            "{LOCK} in the data folder can only be read, and gives no lock: {error}"
        )),
        Err(TryLockError::Error(error)) => {
            crate::log(json!({
                "event": "provider_lock_unknown", "error": error.to_string(),
            }));
            Ok(false)
        }
    }
}

/// For how long something that failed is not tried again, and why.
type Waits = Option<(u64, &'static str)>;

fn no_error(why: Option<String>) -> Result<(), String> {
    why.map_or(Ok(()), Err)
}

/// An answer without ids in it.
fn plain(json: String) -> Given {
    let json = json.into();
    Given { json, slot: 0 }
}

fn times_of(args: &Value) -> Option<(u64, u64)> {
    let time = |name: &str| args[name].as_u64().filter(|time| *time > 0);
    time("start").zip(time("end"))
}

fn ms_of(args: &Value) -> u64 {
    args["ms"].as_u64().unwrap_or(30_000)
}

/// The door of Rust's routes: to here, or to Node.
#[derive(Clone)]
pub struct Doors<C> {
    pub node: Door<C>,
    pub side: Option<Arc<Side>>,
}

impl<C: AskText> ProviderDoor for Doors<C> {
    async fn ask_provider(&self, op: Op, args: Value) -> Answer {
        let Some(side) = &self.side else {
            return self.node.ask_provider(op, args).await;
        };
        match (side.now(), op) {
            // TMDB is asked, not the provider.
            (_, Op::TmdbSeason | Op::TmdbSeasonCount) | (Now::Node, _) => {
                self.node.ask_provider(op, args).await
            }
            (Now::Nobody, _) => Answer::Down,
            (Now::Stalker, _) => side.stalker.ask_provider(op, args).await,
            (Now::Xtream, Op::Expiry) => {
                let Some(account) = side.xtream.account() else {
                    return Answer::Failed(None);
                };
                let json = match account.expiry().await {
                    Ok(Expiry::Text(json)) => json,
                    Ok(Expiry::At(ms)) => {
                        let message = json!({ "at": ms });
                        let limit = Duration::from_secs(10);
                        match self.node.0.ask_text(DATE, message, limit).await {
                            Ok(text) => text,
                            Err(_) => return Answer::Failed(None),
                        }
                    }
                    Err(trouble) => return door_answer(Err(trouble)),
                };
                Answer::Ok(provider_door::Given { json, slot: None })
            }
            (Now::Xtream, _) => side.xtream.ask_provider(op, args).await,
            (Now::M3u, _) => side.m3u.ask_provider(op, args).await,
        }
    }
}

#[cfg(test)]
#[path = "provider_side_tests.rs"]
mod tests;
