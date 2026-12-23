//! The provider's lists kept from here (`PORTALCAST_LISTS=rust`): the day's work on them (list_day.rs), the guide's
//! download (guide_download.rs), the routes that fetch them again (list_routes.rs), and what Node asks for on the
//! control socket (src/content/listsFromRust.ts). Rust is then the only writer of the tables and keys
//! named in `LIST_KEYS` and `forget_profile`; Node refuses to write them.
//!
//! - **On only when the provider is asked from here whatever its kind** (`PORTALCAST_PROVIDER` and
//!   `PORTALCAST_M3U`): else a switch of the profile would change the writer in the middle of a day. Decided once,
//!   at the start; Node is told (`PORTALCAST_LISTS`). Back: without the value, and a restart. The rows are the same.
//! - **What is begun for one profile ends with it**: every question and every write goes through `ForProfile`,
//!   which has no profile any more once an admin has switched or edited it.
//! - **Order:** Node drops its copies (`/__front/lists-changed`) after every category that is written, and before it
//!   is asked for anything that reads them. What it could not be told is said again until it answers.
//!   What is gone Node hides (`/__front/list-gone`); without its yes the title stays in the list.
//! - The end: work under way is dropped where it waits. What is being written is one transaction each, so
//!   it is there or it is not.

use crate::guide_download::{self, Clocks, End, IDLE_MS, Knobs, STALE_MS, Waits, is_due};
use crate::list_catchup::{Gone, NobodyIsTold, Swept, catch_up, clean_genres};
use crate::list_day::{self, Carry, Day, Node, Stage, Step};
use crate::list_routes::{self, Changed, ProfileFacts, Said, Then};
use crate::list_source::{ListSource, NO_SLOT, RealPace, Reply};
use crate::list_store::CategoryLocks;
use crate::list_warm::{
    Ctx, Missed, Ran, Turns, broken, category, log_missed, on_db, refresh, series_info, take_out,
    warm_films, warm_info, warm_series,
};
use crate::local_time::Zone;
use crate::provider_lists::ProviderLists;
use crate::provider_pace::locked;
use crate::provider_profile::Kind;
use crate::provider_side::Side;
use crate::security::Security;
use crate::settings::js_string;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, oneshot, watch};
use tokio::task::JoinSet;

/// The start-up value.
const SWITCH: &str = "PORTALCAST_LISTS";
/// Settings that this reads and Node may have in its .env file alone.
pub const FROM_ENV: [&str; 3] = [
    "SERIES_FLAG",
    "EPG_FETCH_BATCH_DELAY_MS",
    "EPG_EMPTY_RECHECK_HOURS",
];
/// BackgroundJobService.ts CHECK_INTERVAL_MS.
const GUIDE_CHECK: Duration = Duration::from_secs(30 * 60);
/// How long until Node is told again.
const TELL_AGAIN: Duration = Duration::from_secs(10);
/// For the rehearsal alone (rust/tests/both/lists.test.mjs): how long a day is, in milliseconds.
const TEST_DAY: &str = "PORTALCAST_TEST_LISTS_DAY_MS";
/// How long the end waits for work that is told to stop.
const LAST_WORK: Duration = Duration::from_secs(1);
/// The keys of `xtream_cache` that are kept here, as GLOB patterns.
const LIST_KEYS: [&str; 6] = [
    "vod_streams_*",
    "series_list_*",
    "series_info_*",
    "portal_series_source*",
    "vod_cats",
    "series_cats",
];

/// A call to Node: `path` and message; its answer.
pub type Call = Arc<
    dyn Fn(&'static str, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

/// Whether this start is to keep the lists, by its environment. Err: why it is not, though it was asked for.
pub fn is_wanted(asks: crate::provider_side::Asks) -> Result<bool, String> {
    if !crate::rust_switch::is_rust(SWITCH) {
        return Ok(false);
    }
    if !(asks.accounts && asks.playlists) {
        return Err("PORTALCAST_PROVIDER and PORTALCAST_M3U must both be on here".into());
    }
    Ok(true)
}

pub struct Lists {
    side: Arc<Side>,
    database: PathBuf,
    security: Arc<Security>,
    zone: Option<Zone>,
    locks: CategoryLocks,
    turns: Turns,
    waits: Waits,
    node: Call,
    /// What Node does not know yet.
    untold: Mutex<Untold>,
    /// One message after the other.
    telling: tokio::sync::Mutex<()>,
    news: Notify,
    began: Instant,
    began_at_ms: u64,
    is_ending: watch::Sender<bool>,
    work: Mutex<JoinSet<()>>,
    /// An admin chose a guide while the last ones that were due were looked at.
    is_guide_chosen: AtomicBool,
}

#[derive(Default)]
struct Untold {
    keys: BTreeSet<String>,
    genres: bool,
    channels: bool,
    guide: bool,
}

/// The provider as long as it is this profile's.
struct ForProfile {
    lists: ProviderLists,
    side: Arc<Side>,
    /// None: there was no profile when this began.
    turn: Option<u64>,
}

impl ListSource for ForProfile {
    async fn ask(&self, op: &'static str, args: Value) -> Reply {
        self.lists.ask(op, args).await
    }

    fn slot(&self) -> u64 {
        let turn = self.side.asked().map(|asked| asked.turn);
        if turn.is_some() && turn == self.turn {
            self.lists.slot()
        } else {
            NO_SLOT
        }
    }
}

/// What a piece of work begins with: the provider and what the profile and the settings say.
struct Begun {
    source: ForProfile,
    facts: ProfileFacts,
    config: Config,
    series_flag: String,
}

/// What of a profile's config the lists need; Node has it in `initialConfig`.
#[derive(Debug, Default, PartialEq)]
struct Config {
    play_censored: bool,
    /// The titles of the channel groups that are shown; empty: all.
    groups: Vec<String>,
    icon_base: String,
}

fn is_true(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

impl Config {
    /// `defaults`: what a field that is left out is (src/config/server.ts providerDefaults).
    fn of(config: &Value, defaults: &Value) -> Config {
        let of = |name: &str| config.get(name).unwrap_or(&defaults[name]);
        let groups = of("groups").as_array();
        let groups = groups.into_iter().flatten().filter_map(Value::as_str);
        let scheme = if is_true(of("https")) {
            "https"
        } else {
            "http"
        };
        let (host, port) = (js_string(of("hostname")), js_string(of("port")));
        Config {
            play_censored: is_true(of("playCensored")),
            groups: groups.map(String::from).collect(),
            icon_base: format!("{scheme}://{host}:{port}"),
        }
    }

    fn read(c: &Connection, profile: i64, defaults: &Value) -> Result<Config, Missed> {
        let sql = "SELECT config FROM config_profiles WHERE id = ?1";
        let text: Option<Option<String>> = c.query_row(sql, [profile], |r| r.get(0)).optional()?;
        let text = text.flatten().ok_or(Missed::Switched)?;
        let unreadable = |_| broken("the profile's config cannot be read");
        let mut config: Value = serde_json::from_str(&text).map_err(unreadable)?;
        // Some rows hold the JSON as a text in JSON.
        if let Value::String(text) = &config {
            config = serde_json::from_str(text).map_err(unreadable)?;
        }
        Ok(Config::of(&config, defaults))
    }
}

/// What Node is asked, for the profile of `slot`.
struct InNode<'a> {
    lists: &'a Lists,
    slot: u64,
}

impl Gone for InNode<'_> {
    async fn gone(&self, id: String, category: String) -> Result<(), String> {
        let message = json!({ "id": id, "category": category, "slot": self.slot });
        let said = (self.lists.node)("/__front/list-gone", message).await?;
        if said["ok"] == true {
            Ok(())
        } else {
            Err("Node did not hide it".into())
        }
    }
}

impl Node for InNode<'_> {
    async fn changed(&self, keys: Vec<String>, genres: bool) -> Result<(), String> {
        let changed = Changed {
            keys,
            genres,
            channels: false,
        };
        self.lists.tell(&changed, false).await
    }

    async fn enrich(&self) -> Result<(), String> {
        (self.lists.node)("/__front/lists-enrich", json!({})).await?;
        Ok(())
    }

    async fn swept(&self, swept: &Swept) -> Result<(), String> {
        let message = json!({
            "compared": swept.compared, "categories": swept.categories, "slot": self.slot,
        });
        (self.lists.node)("/__front/lists-swept", message).await?;
        Ok(())
    }
}

/// What Node gets for a question that has no result (src/providers/rust.ts failure).
fn missed_text(missed: &Missed) -> String {
    let (status, is_paused) = match missed {
        Missed::Down => return r#"{"down":true}"#.into(),
        Missed::Failed(status) => (*status, false),
        Missed::Paused => (None, true),
        Missed::Switched | Missed::Edited | Missed::Broken(_) => (None, false),
    };
    json!({ "failed": status, "paused": is_paused }).to_string()
}

fn ok(json: impl std::fmt::Display) -> String {
    format!("{{\"ok\":{json}}}")
}

impl Lists {
    pub fn new(
        side: Arc<Side>,
        database: PathBuf,
        security: Arc<Security>,
        node: Call,
    ) -> Arc<Lists> {
        let zone = Zone::system().map_err(|why| {
            crate::log(json!({ "event": "lists_zone_unknown", "why": why }));
        });
        let lists = Arc::new(Lists {
            side,
            database,
            security,
            zone: zone.ok(),
            locks: CategoryLocks::default(),
            turns: Turns::default(),
            waits: Waits::default(),
            node,
            untold: Mutex::default(),
            telling: tokio::sync::Mutex::default(),
            news: Notify::new(),
            began: Instant::now(),
            began_at_ms: crate::time::now_ms(),
            is_ending: watch::Sender::new(false),
            work: Mutex::default(),
            is_guide_chosen: AtomicBool::new(false),
        });
        let me = Arc::downgrade(&lists);
        lists.turns.listen(move |ran| {
            if let Some(lists) = me.upgrade() {
                lists.note(ran.changed.iter().cloned(), (ran.genres, false, false));
                lists.news.notify_one();
            }
        });
        lists
    }

    /// The day's work and the guide, from now on. Node must be there.
    pub fn start(self: &Arc<Self>) {
        self.go(self.clone().tells());
        self.go(self.clone().days());
        self.go(self.clone().guides());
    }

    /// Nothing new begins, and what waits is dropped. A second at most.
    pub async fn stop(&self) {
        self.is_ending.send_replace(true);
        let mut work = std::mem::take(&mut *locked(&self.work));
        let all = async { while work.join_next().await.is_some() {} };
        let _ = tokio::time::timeout(LAST_WORK, all).await;
    }

    /// Goes on when whoever asked for it has gone, until the server ends.
    fn go(&self, work: impl Future<Output = ()> + Send + 'static) {
        let mut is_ending = self.is_ending.subscribe();
        let mut all = locked(&self.work);
        while all.try_join_next().is_some() {}
        all.spawn(async move {
            let ends = async move {
                let _ = is_ending.wait_for(|is_ending| *is_ending).await;
            };
            tokio::select! {
                biased;
                () = ends => {}
                () = work => {}
            }
        });
    }

    /// The same, waiting for its result. None: the server ends.
    async fn finish<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        let (done, result) = oneshot::channel();
        self.go(async move {
            let _ = done.send(work.await);
        });
        result.await.ok()
    }

    /// Milliseconds that only go on, whatever happens to the clock on the wall.
    fn mono(&self) -> u64 {
        u64::try_from(self.began.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    async fn begin(&self, is_background: bool) -> Begun {
        let asked = self.side.asked();
        let config = match asked {
            None => Err(Missed::Switched),
            Some(asked) => {
                let defaults = self.side.defaults();
                on_db(&self.database, move |c| {
                    Config::read(c, asked.id, &defaults)
                })
                .await
            }
        };
        // Without its config nothing is done for a profile.
        let asked = asked.filter(|_| config.is_ok());
        if let Err(missed @ Missed::Broken(_)) = &config {
            log_missed("profile", None, missed);
        }
        let config = config.unwrap_or_default();
        let lists = if is_background {
            ProviderLists::in_background(self.side.clone())
        } else {
            ProviderLists::for_a_person(self.side.clone())
        };
        Begun {
            source: ForProfile {
                lists,
                side: self.side.clone(),
                turn: asked.map(|asked| asked.turn),
            },
            facts: ProfileFacts {
                profile: asked.map(|asked| asked.id),
                play_censored: config.play_censored,
            },
            config,
            series_flag: self.security.settings().text("seriesFlag").to_string(),
        }
    }

    fn ctx<'a>(&'a self, begun: &'a Begun) -> Ctx<'a, ForProfile, RealPace> {
        Ctx {
            source: &begun.source,
            pace: &RealPace,
            db: &self.database,
            locks: &self.locks,
            turns: &self.turns,
            series_flag: &begun.series_flag,
            icon_base: &begun.config.icon_base,
            zone: self.zone.as_ref(),
        }
    }

    fn node_for(&self, begun: &Begun) -> InNode<'_> {
        InNode {
            lists: self,
            slot: begun.source.slot(),
        }
    }

    /// Node drops what it holds of these.
    async fn tell(&self, changed: &Changed, guide: bool) -> Result<(), String> {
        let keys = changed.keys.iter().cloned();
        self.note(keys, (changed.genres, changed.channels, guide));
        self.flush().await
    }

    fn note(
        &self,
        keys: impl IntoIterator<Item = String>,
        (genres, channels, guide): (bool, bool, bool),
    ) {
        let mut untold = locked(&self.untold);
        untold.keys.extend(keys);
        untold.genres |= genres;
        untold.channels |= channels;
        untold.guide |= guide;
    }

    /// Says all that Node does not know. Err: it stays noted.
    async fn flush(&self) -> Result<(), String> {
        let _one = self.telling.lock().await;
        let now = std::mem::take(&mut *locked(&self.untold));
        if now.keys.is_empty() && !now.genres && !now.channels && !now.guide {
            return Ok(());
        }
        let message = json!({
            "keys": now.keys, "genres": now.genres, "channels": now.channels, "guide": now.guide,
        });
        let said = (self.node)("/__front/lists-changed", message).await;
        if let Err(why) = said {
            self.note(now.keys, (now.genres, now.channels, now.guide));
            return Err(why);
        }
        Ok(())
    }

    /// Tells Node of each category as soon as it is written, until it has heard.
    async fn tells(self: Arc<Self>) {
        loop {
            self.news.notified().await;
            while let Err(why) = self.flush().await {
                crate::log(json!({ "event": "lists_node_not_told", "why": why }));
                tokio::time::sleep(TELL_AGAIN).await;
            }
        }
    }

    async fn tell_or_log(&self, changed: &Changed, guide: bool) {
        if let Err(why) = self.tell(changed, guide).await {
            self.news.notify_one();
            crate::log(json!({ "event": "lists_node_not_told", "why": why }));
        }
    }

    async fn tell_ran(&self, ran: Ran) {
        let changed = Changed {
            keys: ran.changed,
            genres: ran.genres,
            channels: false,
        };
        self.tell_or_log(&changed, false).await;
    }

    // ---- by themselves ------------------------------------------------------------------------------

    async fn days(self: Arc<Self>) {
        // Not the clock on the wall: set back, it would hold the next day up.
        let now = || self.began_at_ms + self.mono();
        let length = std::env::var(TEST_DAY).ok();
        let length = length.and_then(|ms| ms.parse().ok()).filter(|ms| *ms > 0);
        let mut day = Day::of(length.unwrap_or(list_day::DAY_MS), now());
        let mut carry = Carry::default();
        loop {
            match list_day::next(&day, now()) {
                Step::Wait(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                Step::Run(stage) => {
                    let ran = self.stage(stage, &mut carry).await;
                    day.done(stage, ran, now());
                }
            }
        }
    }

    async fn stage(&self, stage: Stage, carry: &mut Carry) -> bool {
        let begun = self.begin(true).await;
        let node = self.node_for(&begun);
        list_day::run(stage, &self.ctx(&begun), &node, &node, carry).await
    }

    /// server.ts and BackgroundJobService.ts: at the start when there is none to serve, then looked at every
    /// half hour.
    async fn guides(self: Arc<Self>) {
        let is_served = |at: Option<u64>| {
            at.is_some_and(|at| crate::time::now_ms().saturating_sub(at) <= STALE_MS)
        };
        if !is_served(self.guide_stamp().await) {
            self.guide(false).await;
        }
        loop {
            tokio::time::sleep(GUIDE_CHECK).await;
            let Some(asked) = self.side.asked() else {
                continue;
            };
            let at = self.guide_stamp().await;
            let is_over = self.waits.over(Some(asked.id), self.mono());
            let is_idle = self.side.is_idle(IDLE_MS).await;
            if is_due(at, crate::time::now_ms(), is_over, is_idle) {
                self.guide(false).await;
            } else if is_over {
                self.due_guides().await;
            }
        }
    }

    async fn guide_stamp(&self) -> Option<u64> {
        let profile = self.side.asked()?.id;
        let database = self.database.clone();
        let stamp = on_db(&self.database, move |_| {
            guide_download::stored_stamp(&database, Some(profile)).map_err(Missed::Broken)
        });
        stamp.await.ok().flatten()
    }

    /// The whole guide, then what came back into use while it was fetched.
    async fn guide(&self, full: bool) {
        self.whole_guide(full).await;
        self.due_guides().await;
    }

    /// An admin chose which guide a channel shows: what is seen again and has run out is fetched, nobody waits.
    pub fn guide_chosen(self: &Arc<Self>) {
        self.is_guide_chosen.store(true, SeqCst);
        let me = self.clone();
        self.go(async move { me.due_guides().await });
    }

    /// While a refresh is under way it is left to that one's end.
    async fn due_guides(&self) {
        let Some(_turn) = self.turns.take("guide") else {
            return;
        };
        loop {
            self.is_guide_chosen.store(false, SeqCst);
            let begun = self.begin(true).await;
            if begun.source.slot() == NO_SLOT {
                return;
            }
            let (db, source) = (&self.database, &begun.source);
            let (profile, knobs) = (begun.facts.profile, self.guide_knobs(&begun));
            let mono = || self.mono();
            let clocks = Clocks {
                pace: &RealPace,
                mono: &mono,
            };
            let waits = &self.waits;
            match guide_download::fetch_due(db, source, clocks, profile, &knobs, waits).await {
                Ok(false) => {}
                Ok(true) => self.tell_or_log(&Changed::default(), true).await,
                Err(why) => crate::log(json!({ "event": "due_guide_not_fetched", "why": why })),
            }
            if !self.is_guide_chosen.load(SeqCst) {
                return;
            }
        }
    }

    fn guide_knobs(&self, begun: &Begun) -> Knobs {
        let settings = self.security.settings();
        let number = |key: &str| settings.number(key).max(0.0);
        let asked = self.side.asked();
        Knobs {
            batch_delay_ms: number("epgBatchDelayMs") as u64,
            recheck_ms: (number("epgEmptyRecheckHours") * 3_600_000.0) as u64,
            groups: begun.config.groups.clone(),
            local: asked.is_some_and(|asked| asked.kind == Kind::M3u),
        }
    }

    /// fetchAndCacheEpg; `full`: the channels known to have no guide too.
    async fn whole_guide(&self, full: bool) {
        let Some(_turn) = self.turns.take("guide") else {
            return;
        };
        let begun = self.begin(true).await;
        if begun.source.slot() == NO_SLOT {
            return;
        }
        let knobs = self.guide_knobs(&begun);
        let mono = || self.mono();
        let clocks = Clocks {
            pace: &RealPace,
            mono: &mono,
        };
        let profile = begun.facts.profile;
        let (db, source, waits) = (&self.database, &begun.source, &self.waits);
        let end = guide_download::refresh(db, source, clocks, profile, full, &knobs, waits).await;
        let is_stored = matches!(end, Ok(End::Stored { .. }));
        let said = match end {
            Ok(end) => json!({ "event": "guide_refreshed", "end": format!("{end:?}") }),
            Err(why) => json!({ "event": "guide_not_refreshed", "why": why }),
        };
        crate::log(said);
        if is_stored {
            self.tell_or_log(&Changed::default(), true).await;
        }
    }

    /// An admin saved or switched the profile: what failed before counts no more.
    pub fn switched(&self) {
        self.waits.forget();
    }

    // ---- the routes ---------------------------------------------------------------------------------

    /// None: the server ends.
    pub async fn route(self: &Arc<Self>, asked: list_routes::Asked) -> Option<Said> {
        let me = self.clone();
        let said = self.finish(async move {
            let begun = me.begin(false).await;
            let said = list_routes::answer(asked, &me.ctx(&begun), &begun.facts).await;
            // Before the answer: whoever asks next, of Node too, finds the new ones.
            me.tell_or_log(&said.changed, false).await;
            said
        });
        let said = said.await?;
        if said.then != Then::Nothing {
            let (me, then) = (self.clone(), said.then);
            self.go(async move {
                let begun = me.begin(true).await;
                let ran = list_routes::follow(then, &me.ctx(&begun)).await;
                me.tell_ran(ran).await;
            });
        }
        Some(said)
    }

    // ---- Node's questions ---------------------------------------------------------------------------

    /// `POST /lists/…` of the control socket, answered as JSON text. None: there is no such question. Err: it
    /// failed for a reason that is not the provider's.
    ///
    /// | path | message | answer |
    /// |---|---|---|
    /// | `category` | `{series, id}` | `{ok: [titles]}`, `{down}`, `{failed, paused}` |
    /// | `refresh` | `{series, id}`: a list Node has, older than a day | `{ok: whether it was looked for}` at its end; false: nothing changed |
    /// | `series-info` | `{id}` | `{ok: {info, episodes, seasons}}`, the same |
    /// | `hide` | `{id: "movie_12", categories}` | `{ok: [keys]}`: the lists it was taken out of |
    /// | `run` | `{task, full}`: `films`, `series`, `info`, `catch_up`, `guide` | `{ok: true}` at once |
    /// | `run` | `{task: "clean"}` | `{ok: how many}` when it is done |
    /// | `forget` | `{profile, emptyMark}` | `{ok: true}` |
    /// | `clear` | `{prefix}` | `{ok: how many}` |
    pub async fn answer(
        self: &Arc<Self>,
        path: &str,
        message: &Value,
    ) -> Option<Result<String, String>> {
        let id = message["id"].as_str().map(String::from);
        let (me, bad) = (self.clone(), || {
            Some(Err("not a question about lists".into()))
        });
        let said = match path {
            "/lists/category" => {
                let (Some(id), series) = (id, message["series"] == true) else {
                    return bad();
                };
                self.finish(async move { Ok(me.category_for_node(series, id).await) })
                    .await
            }
            "/lists/refresh" => {
                let (Some(id), series) = (id, message["series"] == true) else {
                    return bad();
                };
                self.finish(async move { Ok(ok(me.look_for_new(series, &id).await)) })
                    .await
            }
            "/lists/series-info" => {
                let Some(id) = message["id"].as_i64() else {
                    return bad();
                };
                self.finish(async move { Ok(me.info_for_node(id).await) })
                    .await
            }
            "/lists/hide" => {
                let categories: Option<Vec<String>> = message["categories"].as_array().map(|all| {
                    let texts = all.iter().filter_map(Value::as_str);
                    texts.map(String::from).collect()
                });
                let (Some(id), Some(categories)) = (id, categories) else {
                    return bad();
                };
                self.finish(async move {
                    let begun = me.begin(true).await;
                    let taken = take_out(&me.ctx(&begun), &id, &categories).await;
                    taken.map(|keys| ok(json!(keys)))
                })
                .await
            }
            "/lists/run" => {
                let task = message["task"].as_str().unwrap_or_default();
                if task == "clean" {
                    self.finish(async move { me.clean_for_node().await }).await
                } else {
                    if !["films", "series", "info", "catch_up", "guide"].contains(&task) {
                        return bad();
                    }
                    let (task, full) = (task.to_string(), message["full"] == true);
                    self.go(async move { me.by_hand(&task, full).await });
                    Some(Ok(ok(true)))
                }
            }
            "/lists/forget" => {
                let Some(profile) = message["profile"].as_i64() else {
                    return bad();
                };
                let has_mark = message["emptyMark"] == true;
                self.waits.forget();
                let database = self.database.clone();
                self.finish(async move {
                    on_db(&database, move |c| {
                        list_routes::forget_profile(c, profile)?;
                        if has_mark {
                            list_routes::forget_empty_mark(c, profile)?;
                        }
                        Ok(ok(true))
                    })
                    .await
                })
                .await
            }
            "/lists/clear" => {
                let prefix = message["prefix"].as_str().unwrap_or_default().to_string();
                let database = self.database.clone();
                self.finish(
                    async move { on_db(&database, move |c| Ok(ok(clear(c, &prefix)?))).await },
                )
                .await
            }
            _ => return None,
        };
        let said = said.unwrap_or(Err(broken("the server ends")));
        Some(said.map_err(|missed| format!("{missed:?}")))
    }

    async fn category_for_node(self: &Arc<Self>, series: bool, id: String) -> String {
        let begun = self.begin(false).await;
        let listed = match category(&self.ctx(&begun), series, &id).await {
            Ok(listed) => listed,
            Err(missed) => return missed_text(&missed),
        };
        if listed.is_stale {
            let me = self.clone();
            self.go(async move {
                me.look_for_new(series, &id).await;
            });
        }
        ok(&listed.json)
    }

    /// What is new in one category, in the background. Whether the list is up to date now.
    async fn look_for_new(&self, series: bool, id: &str) -> bool {
        let begun = self.begin(true).await;
        let ran = refresh(&self.ctx(&begun), series, id).await;
        let is_read = ran.ran;
        self.tell_ran(ran).await;
        is_read
    }

    async fn info_for_node(&self, id: i64) -> String {
        let begun = self.begin(true).await;
        match series_info(&self.ctx(&begun), id).await {
            Ok(json) => ok(json),
            Err(missed) => missed_text(&missed),
        }
    }

    async fn clean_for_node(&self) -> Result<String, Missed> {
        let slot = self.begin(true).await.source.slot();
        if slot == NO_SLOT {
            return Ok(ok(0));
        }
        let count = on_db(&self.database, move |c| Ok(clean_genres(c, slot)?)).await?;
        Ok(ok(count))
    }

    /// What Admin starts by hand (routes/stalkerV2/maintenance.ts, epg.ts).
    async fn by_hand(&self, task: &str, full: bool) {
        if task == "guide" {
            return self.guide(full).await;
        }
        let begun = self.begin(true).await;
        let x = self.ctx(&begun);
        let ran = match task {
            "films" => warm_films(&x).await,
            "series" => warm_series(&x).await,
            "catch_up" => catch_up(&x, None, 0, &NobodyIsTold).await,
            _ => {
                warm_info(&x).await;
                return;
            }
        };
        self.tell_ran(ran).await;
    }
}

/// clear-xtream-cache, for the lists: Node deletes the other keys. `prefix` as SQL's LIKE reads it, as there.
fn clear(c: &Connection, prefix: &str) -> rusqlite::Result<usize> {
    let is_list = LIST_KEYS
        .map(|key| format!("key GLOB '{key}'"))
        .join(" OR ");
    let sql = format!("DELETE FROM xtream_cache WHERE key LIKE ?1 AND ({is_list})");
    c.execute(&sql, [format!("{prefix}%")])
}

#[cfg(test)]
#[path = "list_side_tests.rs"]
mod tests;
