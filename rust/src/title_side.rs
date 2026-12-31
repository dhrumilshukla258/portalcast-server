//! The titles of the catalog kept from here (`PORTALCAST_TITLES=rust`): matched, filled in and shown (enrich_run.rs,
//! enrich_fixups.rs, match_fix.rs), My Library's (library_scan.rs, jellyfin_sync.rs), who is in them
//! (people_jobs.rs), what an admin changes (admin_titles.rs), the channels' logos (channel_logos.rs), and the
//! catalog's version and file (catalog_keeper.rs). Rust is then the only writer of these tables and keys; Node
//! refuses to write them (src/content/titlesFromRust.ts) and asks for what it wants on the control socket.
//!
//! - **On only when nothing of it would be left without a writer** (`is_wanted`): the lists are kept here, the jobs
//!   run here, no area of it is in `RUST_LEAVE`, and this process reaches the internet by itself. Decided once,
//!   at the start. Back: without the value, and a restart. The rows are the same.
//! - **When:** a pass (the fix-ups, then new titles and the other sources) when the lists' day asks for one, or an
//!   admin; hidden titles after each comparison of the lists; the rest are jobs (jobs.rs `TITLE_JOBS`).
//! - **One at a time** (`turn`): a pass, and the matching by a new IMDb index. A scan of the libraries waits for
//!   neither. What is asked for during a pass follows it.
//! - **Whoever watches or browses goes first**: the provider is asked in the background's line, files are probed
//!   slowly while something is played, and every write is a short transaction.
//! - **A restart goes on where the last one was**: a title that was answered for is not asked for again, a fix-up
//!   that is done is noted, the matching jobs have cursors, all in the database.
//! - **The end** is a second at most: work is dropped where it waits, and what was being written is there or not.
//!
//! **The version moves by way of Node** (`tell`): the keeper counts it, Node drops what it holds of the titles, takes
//! the version and sends it back in its answer stamp, and only from then on either side gives it out. An old
//! answer is never kept under a new version. When in doubt it moves. Without the setting `catalogSnapshot`
//! there is no version and no keeper, as in Node.

use crate::admin::{Admin, Refused, Said};
use crate::admin_libraries::Scan;
use crate::admin_settings::Asked;
use crate::admin_titles::{self, Shared};
use crate::answer_version::Input;
use crate::body::Body;
use crate::catalog_keeper::{Keeper, Mode, Setup, build_program};
use crate::catalog_route::Catalog;
use crate::enrich_run::{HiddenCtx, Run, SeriesReader, end_hidden, new_episodes, provider_dates};
use crate::enrich_sources::{Online, Web};
use crate::imdb_match::ImdbIndex;
use crate::integrity::{Repair, Repaired};
use crate::jellyfin_sync::{self, JfCtx};
use crate::js_json::JsObject;
use crate::library_probe::{self, Probing};
use crate::library_scan::{ByTmdb, Disks, ScanCtx, scan};
use crate::list_side::{Call, Lists};
use crate::list_source::RealPace;
use crate::list_store;
use crate::local_time::Zone;
use crate::provider_door::Op;
use crate::provider_lists::ProviderLists;
use crate::provider_pace::locked;
use crate::provider_side::{Asks, Side};
use crate::secret::Secret;
use crate::security::Security;
use crate::time::now_ms;
use crate::title_clean::{Edits, Rules};
use crate::title_store::{TakeOut, choose_shown, hide, hide_for_scan};
use crate::tmdb_http::Key;
use crate::upstream::{Resolver, Upstream};
use crate::{
    channel_logos, enrich_fixups, enrich_run, heavy_turn, match_fix, people_jobs, tmdb_season,
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, oneshot, watch};
use tokio::task::JoinSet;

/// The start-up value.
const SWITCH: &str = "PORTALCAST_TITLES";
/// The areas of `RUST_LEAVE` that would leave titles without a writer.
const NEEDED: [&str; 3] = ["titles-admin", "jobs", "imdb"];
/// How often the version is looked at (it moves with the database).
const VERSION_LOOK: Duration = Duration::from_secs(1);
/// How long until Node is told again.
const TELL_AGAIN: Duration = Duration::from_secs(10);
const TELL_LIMIT: Duration = Duration::from_secs(20);
/// server.ts: the channels' logos.
const LOGOS_EVERY: Duration = Duration::from_secs(10 * 60);
const NEW_LOGOS_AFTER: Duration = Duration::from_secs(60);
/// When the titles a pass left open because TMDB was away are asked for again, and how often after one pass.
const AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);
const AGAIN_TIMES: u32 = 3;
/// How long the end waits for work that is told to stop.
const LAST_WORK: Duration = Duration::from_secs(1);
/// How the keys of `xtream_cache` begin that are kept here (titlesFromRust.ts TITLE_KEY_STARTS).
const TITLE_KEYS: [&str; 6] = [
    "tmdb_movie_",
    "tmdb_tv_",
    "tmdb_local_",
    "tmdb_odd:",
    "tvmaze_series_",
    "channel_logos_tmdb",
];
/// Keys of `xtream_cache`: a season's episodes as TMDB has them.
const SEASONS: &str = "tmdb_tv_season_";
/// tmdb.ts fetchTvSeasonCount: how long a count is remembered, and of how many shows.
const COUNT_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const COUNTS_MOST: usize = 5000;

type Work<T> = Pin<Box<dyn Future<Output = T>>>;

/// Whether this start is to keep the titles. Err: what is missing, though it was asked for.
pub fn is_wanted(asks: Asks, is_left: impl Fn(&str) -> bool) -> Result<bool, String> {
    if !crate::alone::is_rust(SWITCH) {
        return Ok(false);
    }
    if !crate::list_side::is_wanted(asks)? {
        return Err("PORTALCAST_LISTS is not on".into());
    }
    if let Some(area) = NEEDED.into_iter().find(|area| is_left(area)) {
        return Err(format!("RUST_LEAVE has {area}"));
    }
    if !crate::upstream::environment_is_direct() {
        return Err("an outbound proxy or own certificates are set".into());
    }
    Zone::system().map(|_| true)
}

/// What it works with.
pub struct Given {
    pub database: PathBuf,
    pub security: Arc<Security>,
    pub secret: Secret,
    pub stamps: Arc<crate::api::Stamps>,
    pub catalog: Arc<Catalog>,
    pub side: Arc<Side>,
    /// A call to Node.
    pub node: Call,
    /// Whether something is played now.
    pub is_streaming: Arc<dyn Fn() -> bool + Send + Sync>,
}

pub struct TitleSide {
    given: Given,
    zone: Zone,
    lists: OnceLock<Arc<Lists>>,
    /// For TMDB and the other sources, Jellyfin, and pictures.
    upstream: Arc<Upstream>,
    resolver: Arc<Resolver>,
    /// The Admin routes' own.
    admin: Arc<Shared>,
    admin_db: OnceLock<Arc<Mutex<Connection>>>,
    disks: Disks,
    /// None: `catalogSnapshot` is off at this start.
    keeper: Option<Keeper>,
    /// A pass, or the matching by the IMDb index.
    turn: tokio::sync::Mutex<()>,
    wanted: Mutex<Wanted>,
    words: Mutex<Words>,
    /// Without Node: how often one of Jellyfin's settings was saved.
    jellyfin_saves: AtomicU64,
    sweep: tokio::sync::Mutex<()>,
    /// The series that could not be read for new episodes, and when.
    unread: Mutex<HashMap<i64, u64>>,
    /// How many seasons TMDB lists of a show, and when it said so.
    counts: Mutex<HashMap<i64, (Instant, Option<i64>)>>,
    untold: Mutex<Untold>,
    telling: tokio::sync::Mutex<Told>,
    news: Notify,
    is_ending: watch::Sender<bool>,
    work: Mutex<JoinSet<()>>,
}

/// What follows the work that has the turn.
#[derive(Default)]
struct Wanted {
    is_on: bool,
    pass: bool,
    backdrops: bool,
    /// Only the titles that are open.
    open: bool,
    /// How often that was begun since the last whole pass.
    again: u32,
    /// Counts the whole passes: what waits to ask again after an older one has nothing left to do.
    passes: u64,
    imdb: BTreeSet<&'static str>,
}

/// What has the turn next.
enum Next {
    Pass { backdrops: bool },
    Open,
    Imdb(&'static str),
}

/// Words whose cleaning changed.
#[derive(Default)]
struct Words {
    is_on: bool,
    /// A pass runs, with the rules from before.
    in_pass: bool,
    waiting: BTreeSet<String>,
    after_pass: BTreeSet<String>,
    /// Without Node: the ones that count since the last change.
    used: Option<Edits>,
}

/// What Node does not know yet.
#[derive(Clone, Copy, Default)]
struct Untold {
    titles: bool,
    progress: bool,
}

/// What Node was told last.
#[derive(Default)]
struct Told {
    /// Grows with each message: one that comes late is an old one.
    count: u64,
    /// Once Node has heard one: before it, the same values are news too.
    has_heard: bool,
    version: Option<String>,
    file: Option<String>,
}

/// What is being told. It stays noted when Node does not hear it, also when whoever waited for that is gone.
struct Telling<'a> {
    side: &'a TitleSide,
    what: Untold,
}

impl Drop for Telling<'_> {
    fn drop(&mut self) {
        let mut now = locked(&self.side.untold);
        now.titles |= self.what.titles;
        now.progress |= self.what.progress;
    }
}

/// What a piece of work has for itself: a connection, the settings and the words as they are at its start.
struct Tools {
    web: Online,
    db: Mutex<Connection>,
    rules: Rules,
    imdb: Option<Mutex<ImdbIndex>>,
    is_tvmaze_on: bool,
    omdb_a_key: u64,
}

impl Tools {
    fn run(&self) -> Run<'_, Online> {
        Run {
            web: &self.web,
            db: &self.db,
            rules: &self.rules,
            imdb: self.imdb.as_ref(),
            is_tvmaze_on: self.is_tvmaze_on,
            omdb_a_key: self.omdb_a_key,
        }
    }
}

/// The series people watch, read by whoever keeps the lists.
struct FromLists<'a>(&'a Arc<Lists>);

impl SeriesReader for FromLists<'_> {
    async fn series_info(&self, id: i64) -> Option<String> {
        let said = self
            .0
            .answer("/lists/series-info", &json!({ "id": id }))
            .await?
            .ok()?;
        let info = said.strip_prefix("{\"ok\":")?.strip_suffix('}')?;
        Some(info.to_string())
    }
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn ok(value: Value) -> Result<String, String> {
    Ok(json!({ "ok": value }).to_string())
}

fn log(event: &str, why: impl std::fmt::Display) {
    crate::front::log(json!({ "event": event, "why": why.to_string() }));
}

impl TitleSide {
    /// None: the zone of the server cannot be read (`is_wanted` said it can).
    pub fn new(given: Given) -> Option<Arc<TitleSide>> {
        let zone = Zone::system().ok()?;
        let is_kept = crate::alone::keeps_catalog(&given.security.settings());
        let keeper = is_kept.then(|| {
            let (catalog, started) = (given.catalog.clone(), Instant::now());
            Keeper::new(Setup {
                database: given.database.clone(),
                mode: Mode::Live,
                node: Box::new(|| None),
                reader: Box::new(move || catalog.held()),
                program: build_program(),
                log: Box::new(crate::front::log),
                clock: Box::new(move || {
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
                }),
            })
        });
        Some(Arc::new(TitleSide {
            given,
            zone,
            lists: OnceLock::new(),
            upstream: crate::online_lists::outbound(),
            resolver: Arc::default(),
            admin: Arc::default(),
            admin_db: OnceLock::new(),
            disks: Disks::default(),
            keeper,
            turn: tokio::sync::Mutex::default(),
            wanted: Mutex::default(),
            words: Mutex::default(),
            jellyfin_saves: AtomicU64::new(0),
            sweep: tokio::sync::Mutex::default(),
            unread: Mutex::default(),
            counts: Mutex::default(),
            untold: Mutex::default(),
            telling: tokio::sync::Mutex::default(),
            news: Notify::new(),
            is_ending: watch::Sender::new(false),
            work: Mutex::default(),
        }))
    }

    /// Who keeps the lists; before `start`.
    pub fn set_lists(&self, lists: Arc<Lists>) {
        let _ = self.lists.set(lists);
    }

    /// Whether the catalog's version and file are kept here too.
    pub fn has_keeper(&self) -> bool {
        self.keeper.is_some()
    }

    pub fn keeper(&self) -> Option<Keeper> {
        self.keeper.clone()
    }

    /// From now on. Node must be there, its one-time steps done.
    pub fn start(self: &Arc<Self>) {
        if let Some(keeper) = self.keeper.clone() {
            self.go(keeper.run());
        }
        // What is stored was cleaned with these.
        let stamp = self.given.stamps.get();
        locked(&self.words).used = stamp.and_then(|stamp| stamp.title_words.flatten());
        self.go(self.clone().tells());
        self.go(self.clone().logos());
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

    /// Runs work that uses the database as it goes on a thread of its own, until it is done or the server ends.
    /// None: the server ends.
    async fn apart<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(Arc<Self>) -> Work<T> + Send + 'static,
    ) -> Option<T> {
        let (tell, told) = oneshot::channel();
        let (me, mut is_ending) = (self.clone(), self.is_ending.subscribe());
        let runtime = tokio::runtime::Handle::current();
        {
            let mut all = locked(&self.work);
            while all.try_join_next().is_some() {}
            all.spawn_blocking(move || {
                runtime.block_on(async move {
                    let ends = async move {
                        let _ = is_ending.wait_for(|is_ending| *is_ending).await;
                    };
                    tokio::select! {
                        biased;
                        () = ends => {}
                        done = work(me) => {
                            let _ = tell.send(done);
                        }
                    }
                });
            });
        }
        told.await.ok()
    }

    fn open(&self) -> Result<Connection, String> {
        crate::db::open(&self.given.database).map_err(text)
    }

    fn web(&self) -> Online {
        let settings = self.given.security.settings();
        Online::new(
            self.upstream.clone(),
            Key::new(settings.text("tmdbToken")),
            settings.list("omdbKeys"),
        )
    }

    /// The words title cleaning uses now. Err: they hold something that cannot be cleaned here as in Node, and a
    /// title stored with other rules would be in another group.
    fn words_now(&self) -> Result<Option<Edits>, String> {
        let stamp = self.given.stamps.get();
        let stamp = stamp.ok_or("Node has not said yet which title words there are")?;
        let words = stamp.title_words;
        words.ok_or_else(|| "the changed title words cannot be used here".into())
    }

    /// The index of IMDb's titles, when matching by it is on. None too when it cannot be opened.
    fn imdb(&self) -> Option<Mutex<ImdbIndex>> {
        if !self.given.security.settings().flag("imdbMatching") {
            return None;
        }
        let file = self.given.database.parent()?.join("imdb.db");
        ImdbIndex::open(&file).flatten().map(Mutex::new)
    }

    fn tools(&self) -> Result<Tools, String> {
        let settings = self.given.security.settings();
        Ok(Tools {
            web: self.web(),
            db: Mutex::new(self.open()?),
            rules: Rules::new(self.words_now()?.as_ref()),
            imdb: self.imdb(),
            is_tvmaze_on: settings.flag("tvmazeEnabled"),
            omdb_a_key: settings.number("omdbDailyLimit").max(0.0) as u64,
        })
    }

    // ---- Node is told -------------------------------------------------------------------------------

    /// What is stored about titles changed: the version moves, and Node drops what it holds of them. Waits
    /// until Node has heard, or did not answer (then it is told again).
    pub async fn changed(&self) {
        self.note(Input::TitlesCleared, false);
        self.tell_or_log().await;
    }

    fn note(&self, what: Input, progress: bool) {
        if let Some(keeper) = &self.keeper {
            keeper.note(what);
        }
        let mut untold = locked(&self.untold);
        untold.titles = true;
        untold.progress |= progress;
    }

    async fn tell_or_log(&self) {
        if let Err(why) = self.tell().await {
            log("titles_node_not_told", why);
            self.news.notify_one();
        }
    }

    /// Says all that Node does not know: changed titles, and the version with its file. It drops its copies, takes the
    /// version and sends its stamp before it answers. Err: it stays noted.
    async fn tell(&self) -> Result<(), String> {
        let mut told = self.telling.lock().await;
        let mut telling = Telling {
            side: self,
            what: std::mem::take(&mut *locked(&self.untold)),
        };
        let (version, file) = match &self.keeper {
            Some(keeper) => (keeper.version(), keeper.file()),
            None => (None, None),
        };
        let is_same = told.has_heard && told.version == version && told.file == file;
        if !telling.what.titles && !telling.what.progress && is_same {
            return Ok(());
        }
        told.count += 1;
        let message = json!({
            "count": told.count, "titles": telling.what.titles, "progress": telling.what.progress,
            "kept": self.has_keeper(), "version": version, "file": file,
        });
        let said = tokio::time::timeout(
            TELL_LIMIT,
            (self.given.node)("/__front/titles-changed", message),
        );
        match said.await {
            Ok(Ok(_)) => {
                telling.what = Untold::default();
                told.has_heard = true;
                (told.version, told.file) = (version, file);
                Ok(())
            }
            Ok(Err(why)) => Err(why),
            Err(_) => Err("no answer in time".into()),
        }
    }

    /// The version moves with every write to the catalog: Node hears of it within a second or so.
    async fn tells(self: Arc<Self>) {
        loop {
            let _ = tokio::time::timeout(VERSION_LOOK, self.news.notified()).await;
            if let Err(why) = self.tell().await {
                log("titles_node_not_told", why);
                tokio::time::sleep(TELL_AGAIN).await;
            }
        }
    }

    // ---- passes -------------------------------------------------------------------------------------

    /// A pass over the new titles, now or after the one that runs. `backdrops`: what an admin asks for.
    pub fn want_pass(self: &Arc<Self>, backdrops: bool) {
        self.want(|wanted| {
            wanted.pass = true;
            wanted.backdrops |= backdrops;
        });
    }

    fn want(self: &Arc<Self>, what: impl FnOnce(&mut Wanted)) {
        {
            let mut wanted = locked(&self.wanted);
            what(&mut wanted);
            if std::mem::replace(&mut wanted.is_on, true) {
                return;
            }
        }
        self.go(self.clone().passes());
    }

    async fn passes(self: Arc<Self>) {
        loop {
            // Before it is known what is wanted: it may become more while this waits.
            let _turn = self.turn.lock().await;
            let next = {
                let mut wanted = locked(&self.wanted);
                if wanted.pass {
                    wanted.pass = false;
                    (wanted.open, wanted.again) = (false, 0);
                    wanted.passes += 1;
                    let backdrops = std::mem::take(&mut wanted.backdrops);
                    Next::Pass { backdrops }
                } else if std::mem::take(&mut wanted.open) {
                    Next::Open
                } else if let Some(name) = wanted.imdb.pop_first() {
                    Next::Imdb(name)
                } else {
                    wanted.is_on = false;
                    return;
                }
            };
            let done = match next {
                Next::Pass { backdrops } => {
                    self.in_pass(move |me| Box::pin(async move { me.pass(backdrops).await }))
                        .await
                }
                Next::Open => {
                    self.in_pass(|me| Box::pin(async move { me.open_titles().await }))
                        .await
                }
                Next::Imdb(name) => {
                    let done = self.imdb_job(name).await;
                    done.map(|done| done.map(|_| ()))
                }
            };
            if let Some(Err(why)) = done {
                log("titles_pass_failed", why);
            }
        }
    }

    async fn in_pass(
        self: &Arc<Self>,
        work: impl FnOnce(Arc<Self>) -> Work<Result<(), String>> + Send + 'static,
    ) -> Option<Result<(), String>> {
        locked(&self.words).in_pass = true;
        let done = self.apart(work).await;
        self.pass_ended();
        done
    }

    /// The fix-ups this database has not had, then every title that is new or open.
    async fn pass(self: Arc<Self>, backdrops: bool) -> Result<(), String> {
        let tools = self.tools()?;
        let x = tools.run();
        match enrich_fixups::fixups(&x, &self.given.secret).await {
            Ok(fixed) => {
                if fixed.done > 0 || !fixed.unfinished.is_empty() {
                    crate::front::log(json!({
                        "event": "titles_fixed_up", "steps": fixed.done, "unfinished": fixed.unfinished,
                    }));
                    // Hours may pass until the end of this.
                    self.note(Input::TitlesCleared, fixed.sealed > 0);
                    self.tell_or_log().await;
                }
            }
            // The new titles do not wait for them.
            Err(why) => log("titles_fixups_failed", why),
        }
        let done = enrich_run::whole_pass(&x, backdrops).await;
        self.changed().await;
        if done.titles.is_stopped && tools.web.has_tmdb_key() {
            self.once_more(AGAIN_AFTER);
        }
        Ok(())
    }

    /// The titles a pass left open.
    async fn open_titles(self: Arc<Self>) -> Result<(), String> {
        let tools = self.tools()?;
        let titles = enrich_run::open_titles(&tools.run()).await;
        self.changed().await;
        if titles.is_stopped && tools.web.has_tmdb_key() {
            self.once_more(AGAIN_AFTER);
        }
        Ok(())
    }

    /// TMDB was away: the titles left open do not wait for the next day.
    fn once_more(self: &Arc<Self>, after: Duration) {
        let of = {
            let mut wanted = locked(&self.wanted);
            if wanted.again == AGAIN_TIMES {
                return;
            }
            wanted.again += 1;
            wanted.passes
        };
        let me = self.clone();
        self.go(async move {
            tokio::time::sleep(after).await;
            if locked(&me.wanted).passes == of {
                me.want(|wanted| wanted.open = true);
            }
        });
    }

    // ---- title words --------------------------------------------------------------------------------

    /// Titles that hold one of these get their name and group anew. The stamp has the new words by now.
    fn reclean(self: &Arc<Self>, changed: impl IntoIterator<Item = String>) {
        {
            let mut words = locked(&self.words);
            let changed: Vec<String> = changed.into_iter().collect();
            if words.in_pass {
                // It stores titles with the rules it began with: once more when it has ended.
                words.after_pass.extend(changed.iter().cloned());
            }
            words.waiting.extend(changed);
            if words.waiting.is_empty() || std::mem::replace(&mut words.is_on, true) {
                return;
            }
        }
        self.go(self.clone().recleans());
    }

    fn pass_ended(self: &Arc<Self>) {
        let again = {
            let mut words = locked(&self.words);
            words.in_pass = false;
            std::mem::take(&mut words.after_pass)
        };
        self.reclean(again);
    }

    async fn recleans(self: Arc<Self>) {
        loop {
            let some: Vec<String> = {
                let mut words = locked(&self.words);
                let some = std::mem::take(&mut words.waiting);
                words.is_on = !some.is_empty();
                some.into_iter().collect()
            };
            if some.is_empty() {
                return;
            }
            let done = self
                .apart(move |me| {
                    Box::pin(async move {
                        let tools = me.tools()?;
                        let x = tools.run();
                        enrich_fixups::reclean(&x, &some).await.map_err(text)?;
                        x.with_db(choose_shown).map_err(text)?;
                        me.changed().await;
                        Ok::<_, String>(())
                    })
                })
                .await;
            if let Some(Err(why)) = done {
                log("titles_not_recleaned", why);
            }
        }
    }

    /// A person as people.ts personDetails gives them: TMDB is asked first when it is time to, and its answer stored.
    pub async fn refresh_person(self: &Arc<Self>, id: i64) -> Result<Option<JsObject>, String> {
        let found = self.apart(move |me| {
            Box::pin(async move {
                let web = me.web();
                people_jobs::person_details(&me.given.database, &web, id, now_ms()).await
            })
        });
        found.await.unwrap_or_else(|| Err("the server ends".into()))
    }

    // ---- what the lists say -------------------------------------------------------------------------

    /// The call to Node for list_side.rs, of whose questions those about titles are answered here.
    pub fn for_lists(self: &Arc<Self>) -> Call {
        let me = self.clone();
        Arc::new(move |path, message| {
            let me = me.clone();
            Box::pin(async move {
                match path {
                    "/__front/list-gone" => {
                        let is_hidden = me.gone(&message, true).await;
                        Ok(json!({ "ok": is_hidden }))
                    }
                    "/__front/lists-enrich" => {
                        me.want_pass(false);
                        Ok(json!({ "ok": true }))
                    }
                    "/__front/lists-swept" => {
                        me.swept(&message);
                        Ok(json!({ "ok": true }))
                    }
                    _ => (me.given.node)(path, message).await,
                }
            })
        })
    }

    /// A title the provider no longer has: `{id, category, slot}`. By a scan of the lists, or by whoever opened it
    /// (title_open.rs, src/content/metaEnrichment.ts hideTitle). Its progress stays. Whether it is hidden.
    pub async fn gone(self: &Arc<Self>, message: &Value, by_scan: bool) -> bool {
        let id = message["id"].as_str().map(String::from);
        let category = message["category"].as_str().map(String::from);
        let slot = message["slot"].as_u64();
        let (Some(id), Some(category), Some(slot)) = (id, category, slot) else {
            return false;
        };
        // The profile may have been switched since.
        if self.given.side.slot() != Some(slot) {
            return false;
        }
        let (database, asked) = (self.given.database.clone(), (id.clone(), category.clone()));
        let hidden = tokio::task::spawn_blocking(move || -> rusqlite::Result<TakeOut> {
            let mut c = crate::db::open(&database)?;
            let (id, category) = asked;
            let slot = i64::try_from(slot).unwrap_or(-1);
            if by_scan {
                hide_for_scan(&mut c, &id, Some(&category), slot, now_ms())
            } else {
                hide(&mut c, &id, Some(&category), slot, now_ms())
            }
        });
        let gone = match hidden.await {
            Ok(Ok(gone)) => gone,
            Ok(Err(why)) => {
                log("title_not_hidden", why);
                return false;
            }
            Err(_) => return false,
        };
        // A scan takes it out of the list it reads by itself.
        let categories: Vec<&str> = gone
            .lists
            .iter()
            .filter_map(|list| {
                ["vod_streams_", "series_list_"]
                    .iter()
                    .find_map(|kind| list.strip_prefix(kind))
            })
            .filter(|its| !(by_scan && *its == category))
            .collect();
        if let Some(lists) = self.lists.get()
            && !categories.is_empty()
        {
            let message = json!({ "id": id, "categories": categories });
            if let Some(Err(why)) = lists.answer("/lists/hide", &message).await {
                log("title_not_taken_out", why);
            }
        }
        // Many may go in one scan: Node hears of them together.
        self.note(Input::TitlesCleared, false);
        self.news.notify_one();
        true
    }

    /// These categories were compared with the provider: `{compared, categories, slot}`. What viewers have of
    /// titles hidden long ago is looked at; nobody waits.
    fn swept(self: &Arc<Self>, message: &Value) {
        let texts = |name: &str| -> HashSet<String> {
            let all = message[name].as_array().into_iter().flatten();
            all.filter_map(|text| text.as_str().map(String::from))
                .collect()
        };
        let (compared, all) = (texts("compared"), texts("categories"));
        if message["slot"].as_u64() != self.given.side.slot() {
            return;
        }
        let me = self.clone();
        self.go(async move {
            let _one = me.sweep.lock().await;
            let done = me
                .apart(move |me| {
                    Box::pin(async move {
                        let db = Mutex::new(me.open()?);
                        let source = ProviderLists::in_background(me.given.side.clone());
                        let x = HiddenCtx {
                            source: &source,
                            db: &db,
                            now: now_ms(),
                        };
                        end_hidden(&x, &compared, &all).await.map_err(text)
                    })
                })
                .await;
            match done {
                Some(Ok(hidden)) if hidden.rows > 0 => {
                    me.note(Input::TitlesCleared, true);
                    me.tell_or_log().await;
                }
                Some(Err(why)) => log("hidden_titles_failed", why),
                _ => {}
            }
        });
    }

    // ---- the libraries ------------------------------------------------------------------------------

    /// Reads one library, or all, and then what was asked for meanwhile. What the first one did.
    async fn scans(
        self: Arc<Self>,
        scan: Scan,
        only: Option<i64>,
    ) -> Option<Result<String, String>> {
        let (mut turn, mut only, mut first) = (scan, only, None);
        loop {
            let done = self
                .apart(move |me| Box::pin(async move { me.read_libraries(only).await }))
                .await?;
            if let Err(why) = &done {
                log("libraries_not_read", why);
            }
            self.changed().await;
            first.get_or_insert(done);
            match turn.finish() {
                Some((next, its)) => (turn, only) = (next, its),
                None => return first,
            }
        }
    }

    async fn read_libraries(self: Arc<Self>, only: Option<i64>) -> Result<String, String> {
        let tools = self.tools()?;
        let run = tools.run();
        let matcher = ByTmdb(&run);
        let probe = |path: PathBuf| -> Probing {
            Box::pin(async move {
                let program = ["ffprobe".into()];
                library_probe::run(&program, &path, library_probe::LIMIT).await
            })
        };
        let x = ScanCtx {
            matcher: &matcher,
            db: &tools.db,
            disks: &self.disks,
            probe: &probe,
            is_streaming: &*self.given.is_streaming,
        };
        let settings = self.given.security.settings();
        let stamp = self.given.stamps.get();
        let facts = stamp.and_then(|stamp| stamp.upstream);
        let facts = facts.ok_or("Node has not said yet how others are reached")?;
        let server = jellyfin_sync::Online::new(
            self.resolver.clone(),
            (*facts).clone(),
            settings.text("jellyfinUrl"),
            settings.text("jellyfinApiKey"),
        );
        let server = server.map_err(|why| {
            format!("Jellyfin cannot be asked from here ({why}); nothing changed")
        })?;
        let jellyfin = server.as_ref().map(|server| JfCtx { scan: &x, server });
        scan(&x, jellyfin.as_ref(), only).await
    }

    /// A scan of its own accord. Nobody waits.
    fn want_scan(self: &Arc<Self>, only: Option<i64>) {
        if let Some(turn) = self.admin.scans.ask(only) {
            let me = self.clone();
            self.go(async move {
                me.scans(turn, only).await;
            });
        }
    }

    // ---- the jobs -----------------------------------------------------------------------------------

    /// A job of jobs.rs `TITLE_JOBS`, on that thread: what it did.
    pub fn job(
        self: &Arc<Self>,
        name: &str,
        runtime: &tokio::runtime::Handle,
    ) -> Result<String, String> {
        let done = runtime.block_on(async {
            match name {
                "library-scan" => match self.admin.scans.ask(None) {
                    Some(turn) => self.clone().scans(turn, None).await,
                    None => Some(Ok("queued: a scan is running, this one follows it".into())),
                },
                "people" => {
                    self.apart(|me| Box::pin(async move { me.tidy().await }))
                        .await
                }
                "people-gender" => {
                    let genders = |me: Arc<Self>| -> Work<Result<String, String>> {
                        Box::pin(async move { me.genders().await })
                    };
                    self.apart(genders).await
                }
                "provider-dates" => {
                    self.apart(|me| Box::pin(async move { me.dates().await }))
                        .await
                }
                "new-episodes" => {
                    self.apart(|me| Box::pin(async move { me.episodes().await }))
                        .await
                }
                "imdb-unmatched" => self.imdb_or_later("imdb-unmatched").await,
                "imdb-verify" => self.imdb_or_later("imdb-verify").await,
                _ => Some(Err("no such job".into())),
            }
        });
        done.unwrap_or_else(|| Err("the server ends".into()))
    }

    async fn tidy(self: Arc<Self>) -> Result<String, String> {
        let (lists, persons) = people_jobs::tidy(&mut self.open()?).map_err(text)?;
        if lists + persons > 0 {
            self.changed().await;
        }
        Ok(format!(
            "{lists} title lists and {persons} persons no longer used removed"
        ))
    }

    async fn genders(self: Arc<Self>) -> Result<String, String> {
        let done = people_jobs::fill_genders(&self.given.database, &self.web(), &RealPace).await;
        if done.titles > 0 {
            self.changed().await;
        }
        match done.error {
            Some(_) => Err(done.line()),
            None => Ok(done.line()),
        }
    }

    async fn dates(self: Arc<Self>) -> Result<String, String> {
        // The date of every title is in memory, beside the longest list.
        let _turn = heavy_turn::take("dates").await;
        let mut c = self.open()?;
        let done = provider_dates(&mut c, &self.zone, now_ms()).map_err(text)?;
        if done.changed > 0 {
            self.changed().await;
        }
        Ok(format!(
            "{} titles read, {} dates changed",
            done.read, done.changed
        ))
    }

    async fn episodes(self: Arc<Self>) -> Result<String, String> {
        let lists = self.lists.get().ok_or("nobody reads the series")?;
        let tools = self.tools()?;
        let done = new_episodes(&tools.run(), &FromLists(lists), &self.zone, &self.unread).await;
        let done = done.map_err(text)?;
        if done.changed > 0 {
            self.changed().await;
        }
        let failed = match done.failed {
            0 => String::new(),
            n => format!(", {n} not read"),
        };
        Ok(format!(
            "{} series checked{failed}, {} with new episodes",
            done.checked, done.changed
        ))
    }

    /// The jobs' line does not wait for a pass of hours: the matching follows it then.
    async fn imdb_or_later(self: &Arc<Self>, name: &'static str) -> Option<Result<String, String>> {
        let Ok(_turn) = self.turn.try_lock() else {
            self.want(|wanted| {
                wanted.imdb.insert(name);
            });
            return Some(Ok("follows the pass over the titles that is running".into()));
        };
        self.imdb_job(name).await
    }

    /// Whoever calls it has the turn.
    async fn imdb_job(self: &Arc<Self>, name: &'static str) -> Option<Result<String, String>> {
        self.apart(move |me| {
            Box::pin(async move {
                let tools = me.tools()?;
                let x = tools.run();
                let done = if name == "imdb-verify" {
                    match_fix::imdb_verify(&x, match_fix::VERIFY_A_RUN).await
                } else {
                    match_fix::imdb_unmatched(&x, match_fix::UNMATCHED_A_RUN).await
                };
                let done = done.map_err(text)?;
                if done.matched > 0 {
                    me.changed().await;
                }
                Ok(done.text)
            })
        })
        .await
    }

    /// What the check of the data found is put right (integrity.rs), on the jobs' thread.
    pub fn repair(
        self: &Arc<Self>,
        wanted: &Repair,
        runtime: &tokio::runtime::Handle,
    ) -> Result<Repaired, String> {
        let mut c = self.open()?;
        let mut repaired = Repaired {
            orphan_tags: 0,
            name_only_duplicates: 0,
        };
        let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        if wanted.orphan_tags {
            repaired.orphan_tags = count(people_jobs::remove_orphan_tags(&mut c).map_err(text)?);
        }
        if wanted.name_only_duplicates {
            let merged = people_jobs::merge_name_only(&mut c).map_err(text)?;
            repaired.name_only_duplicates = count(merged);
        }
        if repaired.orphan_tags + repaired.name_only_duplicates > 0 {
            runtime.block_on(self.changed());
        }
        Ok(repaired)
    }

    // ---- the channels' logos ------------------------------------------------------------------------

    async fn logos(self: Arc<Self>) {
        self.read_logos().await;
        tokio::time::sleep(NEW_LOGOS_AFTER).await;
        let found = self
            .apart(|me| {
                Box::pin(async move {
                    let tools = me.tools()?;
                    channel_logos::find_new(&tools.run()).await.map_err(text)
                })
            })
            .await;
        if let Some(Err(why)) = found {
            log("channel_logos_not_found", why);
        }
        loop {
            self.read_logos().await;
            tokio::time::sleep(LOGOS_EVERY).await;
        }
    }

    /// The answer stamp takes them (api.rs `Stamps`).
    async fn read_logos(&self) {
        let stamp = self.given.stamps.get();
        let Some(context) = stamp.and_then(|stamp| stamp.context_path) else {
            return; // Node's are used until it has said where the provider is
        };
        let database = self.given.database.clone();
        let read = tokio::task::spawn_blocking(move || {
            let c = crate::db::open(&database)?;
            channel_logos::read(&c, &context)
        });
        match read.await {
            Ok(Ok(logos)) => self.given.stamps.set_logos(logos.logos, logos.live),
            Ok(Err(why)) => log("channel_logos_unread", why),
            Err(_) => {}
        }
    }

    // ---- Admin --------------------------------------------------------------------------------------

    /// What the area `titles-admin` works with. Err: it cannot be asked for now.
    fn desk(self: &Arc<Self>, origin: String) -> Result<Arc<admin_titles::Ctx<Online>>, Refused> {
        let soon = || {
            let text = "The server is still starting. Try again in a moment.";
            Refused::new(503, text)
        };
        let settings = self.given.security.settings();
        let stamp = self.given.stamps.get().ok_or_else(soon)?;
        let words = stamp.title_words.ok_or_else(|| {
            let text = "The changed title words hold letters this server cannot use yet.";
            Refused::new(503, text)
        })?;
        let db = match self.admin_db.get() {
            Some(db) => db.clone(),
            None => {
                let made = self.open().map_err(|why| Refused::broken(&why))?;
                let made = Arc::new(Mutex::new(made));
                self.admin_db.get_or_init(|| made).clone()
            }
        };
        let me = self.clone();
        Ok(Arc::new(admin_titles::Ctx {
            db,
            has_tmdb: !settings.text("tmdbToken").is_empty(),
            web: Arc::new(self.web()),
            rules: Arc::new(Rules::new(words.as_ref())),
            imdb: self.imdb().map(Arc::new),
            upstream: self.upstream.clone(),
            resolver: self.resolver.clone(),
            facts: stamp.upstream.ok_or_else(soon)?,
            settings,
            secret: Arc::new(self.given.secret.clone()),
            database: self.given.database.clone(),
            origin,
            shared: self.admin.clone(),
            scan: Arc::new(move |turn, only| {
                let scans = me.clone();
                me.go(async move {
                    scans.scans(turn, only).await;
                });
            }),
        }))
    }

    /// Admin's titles, pictures and libraries. In a task of its own (admin_desk.rs).
    pub async fn admin(self: &Arc<Self>, asked: Asked, who: &Admin, origin: String) -> Said {
        match self.desk(origin) {
            Ok(x) => admin_titles::answer(asked, who, &x).await,
            Err(refused) => refused.into(),
        }
    }

    /// The same for a picture that is sent (`admin_titles::is_upload`).
    pub async fn upload(
        self: &Arc<Self>,
        path: &str,
        content_type: Option<&str>,
        body: Body,
        who: &Admin,
        origin: String,
    ) -> Said {
        match self.desk(origin) {
            Ok(x) => admin_titles::upload(path, content_type, body, who, &x).await,
            Err(refused) => refused.into(),
        }
    }

    // ---- Node's questions ---------------------------------------------------------------------------

    /// `POST /titles/…` of the control socket, answered as JSON text. None: there is no such question. Err: why
    /// it failed.
    ///
    /// | path | message | answer |
    /// |---|---|---|
    /// | `hide` | `{id: "movie_12", category, slot}`: an open found it gone | `{ok: whether it is hidden}` |
    /// | `enrich` | `{backdrops}` | `{ok: true}` at once |
    /// | `scan` | `{}`: Jellyfin's settings changed | `{ok: true}` at once |
    /// | `reclean` | `{words}`, after the stamp that has them | `{ok: true}` at once |
    /// | `season` | `{key: "tmdb_tv_season_…", value}`: TMDB's answer, to be kept | `{ok: true}` |
    /// | `keyframes` | `{file, size, times}` | `{ok: whether they were stored}` |
    /// | `person` | `{id}` | `{ok: a person as people.ts personDetails gives them, or null}` |
    /// | `clear` | `{prefix}`: an admin empties the cache | `{ok: how many of the keys of titles went}` |
    /// | `note` | `{what: "setting", "override", "media", "titles" or "profile", profile}`, after the write | `{ok: true}`, once Node was told the version |
    pub async fn answer(
        self: &Arc<Self>,
        path: &str,
        message: &Value,
    ) -> Option<Result<String, String>> {
        let bad = || Some(Err("not a question about titles".to_string()));
        match path {
            "/titles/hide" => Some(ok(self.gone(message, false).await.into())),
            "/titles/enrich" => {
                self.want_pass(message["backdrops"] == true);
                Some(ok(true.into()))
            }
            "/titles/scan" => {
                self.want_scan(None);
                Some(ok(true.into()))
            }
            "/titles/reclean" => {
                let words = message["words"].as_array().into_iter().flatten();
                let words: Vec<String> = words
                    .filter_map(|word| word.as_str().map(String::from))
                    .collect();
                self.reclean(words);
                Some(ok(true.into()))
            }
            "/titles/season" => {
                let key = message["key"].as_str().filter(|key| is_season(key));
                let (Some(key), false) = (key, message["value"].is_null()) else {
                    return bad();
                };
                let (key, value) = (key.to_string(), message["value"].to_string());
                Some(
                    self.writes(move |c| {
                        list_store::write(c, &key, &value, now_ms()).map(|_| true.into())
                    })
                    .await,
                )
            }
            "/titles/clear" => {
                let prefix = message["prefix"].as_str().unwrap_or_default().to_string();
                Some(self.writes(move |c| Ok(clear(c, &prefix)?.into())).await)
            }
            "/titles/keyframes" => {
                let (Some(file), Some(size), Some(times)) = (
                    message["file"].as_i64(),
                    message["size"].as_i64(),
                    message["times"].as_array(),
                ) else {
                    return bad();
                };
                if times.is_empty() || !times.iter().all(Value::is_number) {
                    return bad();
                }
                let times = message["times"].to_string();
                Some(
                    self.writes(move |c| {
                        // Of the file as it was read: a scan may have found another one there meanwhile.
                        let sql = "UPDATE media_files SET keyframes = ?2, updatedAt = ?3 WHERE id = ?1 AND size = ?4";
                        let now = crate::time::sequelize_date(now_ms());
                        let written = c.execute(sql, params![file, times, now, size])?;
                        Ok((written > 0).into())
                    })
                    .await,
                )
            }
            "/titles/person" => {
                let Some(id) = message["id"].as_i64() else {
                    return bad();
                };
                Some(self.refresh_person(id).await.map(|person| {
                    let person = person.map_or("null".to_string(), |person| person.to_json());
                    format!("{{\"ok\":{person}}}")
                }))
            }
            "/titles/note" => {
                let what = match message["what"].as_str() {
                    Some("setting") => Input::Setting,
                    Some("override") => Input::Override,
                    Some("media") => Input::MediaInfo,
                    Some("profile") => Input::Profile(message["profile"].as_i64().unwrap_or(0)),
                    // Whatever else it is: when in doubt the version moves.
                    _ => Input::TitlesCleared,
                };
                if let Some(keeper) = &self.keeper {
                    keeper.note(what);
                }
                // Node waits for the version, not for its own copies to go: it has seen to those.
                Some(match self.tell().await {
                    Ok(()) => ok(true.into()),
                    Err(why) => Err(why),
                })
            }
            _ => None,
        }
    }

    /// The questions a title's page has for TMDB (provider_door.rs), answered as that door answers. None: another
    /// question.
    pub async fn of_tmdb(&self, message: &Value) -> Option<Result<String, String>> {
        let op = message["op"].as_str()?;
        let number = |name: &str| message["args"][name].as_i64().filter(|n| *n > 0);
        if op == Op::TmdbSeason.as_str() {
            Some(self.season(number("tmdbId")?, number("season")?).await)
        } else if op == Op::TmdbSeasonCount.as_str() {
            Some(ok(self.season_count(number("tmdbId")?).await.into()))
        } else {
            None
        }
    }

    /// A season's episodes, or null; what TMDB said is kept, also that it has none.
    async fn season(&self, show: i64, season: i64) -> Result<String, String> {
        let web = self.web();
        let Some(found) = tmdb_season::episodes(&web, show, season).await else {
            return ok(Value::Null);
        };
        let said = found.as_deref().unwrap_or("null");
        let said = format!("{{\"ok\":{said}}}");
        let key = format!("{SEASONS}{show}_{season}");
        let value = found.unwrap_or_else(|| tmdb_season::NO_SEASON.to_string());
        let kept =
            self.writes(move |c| list_store::write(c, &key, &value, now_ms()).map(|_| true.into()));
        if let Err(why) = kept.await {
            // Asked for again at the next view.
            log("season_not_kept", why);
        }
        Ok(said)
    }

    async fn season_count(&self, show: i64) -> Option<i64> {
        let known = locked(&self.counts).get(&show).copied();
        if let Some((_, count)) = known.filter(|(at, _)| at.elapsed() < COUNT_AGE) {
            return count;
        }
        let web = self.web();
        let count = tmdb_season::count(&web, show).await?;
        let mut counts = locked(&self.counts);
        if counts.len() > COUNTS_MOST {
            counts.clear();
        }
        counts.insert(show, (Instant::now(), count));
        count
    }

    async fn writes(
        &self,
        work: impl FnOnce(&Connection) -> rusqlite::Result<Value> + Send + 'static,
    ) -> Result<String, String> {
        let database = self.given.database.clone();
        let done = tokio::task::spawn_blocking(move || {
            let c = crate::db::open(&database)?;
            work(&c)
        });
        ok(done.await.map_err(text)?.map_err(text)?)
    }
}

/// clear-xtream-cache, for the keys of titles: Node deletes the other keys. `prefix` as SQL's LIKE reads it, as there.
fn clear(c: &Connection, prefix: &str) -> rusqlite::Result<usize> {
    let is_title = TITLE_KEYS
        .map(|start| format!("substr(key, 1, {}) = '{start}'", start.len()))
        .join(" OR ");
    let sql = format!("DELETE FROM xtream_cache WHERE key LIKE ?1 AND ({is_title})");
    c.execute(&sql, [format!("{prefix}%")])
}

/// `tmdb_tv_season_<show>_<season>`.
fn is_season(key: &str) -> bool {
    let numbers = key
        .strip_prefix(SEASONS)
        .and_then(|rest| rest.split_once('_'));
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    numbers.is_some_and(|(show, season)| is_number(show) && is_number(season))
}

#[path = "title_side_alone.rs"]
mod without_node;

#[cfg(test)]
#[path = "title_side_tests.rs"]
mod tests;
