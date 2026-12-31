//! What runs when: the nightly jobs Rust has taken over from Node's runner (src/services/jobs.ts),
//! and the one queue both programs take their turn in.
//!
//! **Rust's jobs**: backup 04:00, integrity 05:00 (the counts; Node repairs), image-cache 05:00, poster-prefill
//! 02:00, page-cache 05:00, all at the server's *local* hour (local_time.rs), like Node's `dailyAtHour`. The
//! schedule is Node's to the letter: the first time is the next `hour`:00 after the start (a start after it
//! waits for tomorrow, nothing is made up), and the next one is worked out from the moment a run ended.
//! Node's other jobs stay Node's, with their own schedule; their state is Node's.
//!
//! **One queue, one at a time, never twice**: a job that is running or waiting is not asked again ("Run
//! now" says `started: false`). Rust's worker takes the line in turn; before each of its own jobs Node asks
//! for its turn: `POST /jobs/turn` is *held open* until it is Node's turn, at most 25 s, then answers
//! `granted: false` and Node asks again with its ticket (nothing runs while idle, nobody polls). Node gives
//! the turn back with `POST /jobs/done`. A request that ends (Node died, or a restart) leaves the line at
//! once; a ticket not asked for again for 60 s leaves it too; Node's start (`/jobs/hello`) clears whatever
//! Node held. **The limit**: a turn held for 6 h is taken back (the longest job is the 3-hour pre-fill),
//! so a job without an end cannot block the queue for ever. Rust's own jobs run in one worker; the
//! backup, counts and clean-ups end by themselves, the pre-fill by its 3-hour budget.
//!
//! **One backup a night**: which program has the jobs is settled before Node starts and told it in
//! `PORTALCAST_JOBS`, never guessed from a call that failed. And a nightly backup looks for the last copy:
//! one made less than `ONE_NIGHT` ago (by the version before an update, or with a zone read another way) is
//! this night's. "Run now" always makes one.
//!
//! **A backup that failed** is tried again after an hour, then 2, 4 and 8, until the next night's: a full disk or a
//! folder that was away does not cost a day (a damaged database waits for the night). And a server that is off at night still gets one: with the last copy
//! `TOO_OLD`, the backup is due 10 minutes after the start. An install without a copy waits for its first night.
//!
//! **The clock**: no job waits for it. The backup runs every night, as Node's does, and names and removes
//! files as backup.rs does. No database is read with the queue's lock held.
//!
//! **No tick**: the worker sleeps until the next job is due (at most an hour, which also catches a clock
//! that was set), or until it is woken (a job asked for).
//!
//! The control socket (control.rs), all JSON:
//!   POST /jobs/hello                      -> {rust: true}   (Rust has the jobs: Node registers none of them)
//!   GET  /jobs/list                       -> {items: [...Node's listJobs form], integrity: report | null}
//!   POST /jobs/turn  {ticket}             -> {ticket, granted}   (held open up to 25 s, see above)
//!   POST /jobs/done  {ticket}             -> {}
//!   POST /jobs/run   {name}               -> {started} or 404 {error: "Unknown job"}
//! Without jobs here (`RUST_LEAVE=jobs`, a zone Rust cannot read), `hello` says `{rust: false}`.

use crate::integrity::{Repair, Repaired, Report};
use crate::local_time::Zone;
use portalcast_base::disk;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// A daily copy younger than this is this night's.
const ONE_NIGHT: Duration = Duration::from_secs(6 * 3600);
/// A last daily copy older than this at the start: that night's was missed.
const TOO_OLD: Duration = Duration::from_secs(2 * 24 * 3600);
/// After a backup that failed, twice as long each time.
const BACKUP_AGAIN_MS: i64 = 3_600_000;
const BACKUP: &str = "backup";
/// How long the backup folder may take to answer at the start.
const FOLDER_LIMIT: Duration = Duration::from_secs(10);
/// The longest sleep: also how soon a clock that was set is seen.
const SLEEP_MOST: Duration = Duration::from_secs(3600);
/// A held turn request lasts this long; Node asks again at once.
const HOLD: Duration = Duration::from_secs(25);
/// A ticket not asked for in this long (twice the hold and more) is gone.
const STALE_MS: u64 = 60_000;
/// A turn whose Node has not been heard of (a question with its ticket, or `done`) for this long is taken back.
const HEARD_MS: u64 = 5 * 60_000;
/// The longest Node holds a turn (the longest job is the 3-hour pre-fill); then it is taken back.
const LEASE_MS: u64 = 6 * 3_600_000;
/// After an IMDb index that could not be built: each try downloads about 1.9 GB.
const IMDB_AGAIN_MS: i64 = 6 * 3_600_000;
/// A job overdue at the start waits for the start's own work.
const AFTER_START_MS: i64 = 10 * 60_000;

struct Def {
    name: &'static str,
    label: &'static str,
    hour: i64,
    /// Set: the job runs this often (jobs.ts `everyMs`), `hour` is not used.
    every_ms: Option<i64>,
}

impl Def {
    /// jobs.ts nextDueFor.
    fn next_due(&self, zone: &Zone, from: i64) -> i64 {
        match self.every_ms {
            Some(ms) => from + ms,
            None => zone.next_daily(self.hour, from),
        }
    }
}

/// In the order server.ts registers them (which is the order Admin shows).
const DEFS: [Def; 13] = [
    Def {
        name: "backup",
        label: "Back up the database",
        hour: 4,
        every_ms: None,
    },
    Def {
        name: "integrity",
        label: "Check stored data for repeats",
        hour: 5,
        every_ms: None,
    },
    // The titles' (title_side.rs `job`), when they are kept here; else Node's (`TITLE_JOBS`).
    Def {
        name: "library-scan",
        label: "Scan local libraries",
        hour: 3,
        every_ms: None,
    },
    Def {
        name: "image-cache",
        label: "Trim the image cache",
        hour: 5,
        every_ms: None,
    },
    Def {
        name: "poster-prefill",
        label: "Fetch card posters ahead (w342)",
        hour: 2,
        every_ms: None,
    },
    Def {
        name: "people",
        label: "Remove unused cast lists",
        hour: 5,
        every_ms: None,
    },
    Def {
        name: "people-gender",
        label: "Fill in people's gender from TMDB (Cast tab)",
        hour: 0,
        every_ms: Some(10 * 60_000),
    },
    Def {
        name: "provider-dates",
        label: "Read the provider's dates (Just added, New episodes)",
        hour: 0,
        every_ms: Some(6 * 3_600_000),
    },
    Def {
        name: "new-episodes",
        label: "Check the series viewers follow for new episodes",
        hour: 0,
        every_ms: Some(6 * 3_600_000),
    },
    // The one weekly job (imdb_build.rs): a process of its own builds imdb.db when IMDb matching is on.
    Def {
        name: "imdb-titles",
        label: "Download IMDb titles and build the match index (when IMDb matching is on)",
        hour: 0,
        every_ms: Some(7 * 24 * 3_600_000),
    },
    Def {
        name: "imdb-unmatched",
        label: "Try titles TMDB never matched against IMDb",
        hour: 0,
        every_ms: Some(6 * 3_600_000),
    },
    Def {
        name: "imdb-verify",
        label: "Correct matches the portal's own people or year contradict (IMDb)",
        hour: 0,
        every_ms: Some(6 * 3_600_000),
    },
    Def {
        name: "page-cache",
        label: "Remove expired page answers",
        hour: 5,
        every_ms: None,
    },
];

/// The jobs that are Node's as long as it keeps the titles.
const TITLE_JOBS: [&str; 7] = [
    "library-scan",
    "people",
    "people-gender",
    "provider-dates",
    "new-episodes",
    "imdb-unmatched",
    "imdb-verify",
];

#[derive(Clone, Default)]
struct State {
    running: bool,
    queued: bool,
    /// Asked for with "Run now".
    by_hand: bool,
    last_start: Option<i64>,
    last_end: Option<i64>,
    last_result: Option<String>,
    last_error: Option<String>,
    /// How often in a row it failed.
    failures: u32,
    next_due: i64,
}

enum Entry {
    Rust(usize),
    Node { ticket: u64, seen: u64 },
}

enum Holder {
    Rust(usize),
    Node { ticket: u64, since: u64, heard: u64 },
}

/// What a finished job says.
pub enum Outcome {
    Done(String),
    Failed(String),
}

#[derive(Debug, PartialEq)]
pub enum Next {
    Run(usize),
    Sleep(Duration),
}

/// The queue and the schedule, with no threads and no clock of its own.
pub struct Core {
    zone: Zone,
    state: Vec<State>,
    line: VecDeque<Entry>,
    holder: Option<Holder>,
    integrity: Option<Report>,
    /// The titles' jobs run here.
    has_titles: bool,
}

impl Core {
    /// `now`: milliseconds since 1970.
    pub fn new(zone: Zone, now: i64) -> Core {
        let state = DEFS
            .iter()
            .map(|d| State {
                next_due: d.next_due(&zone, now),
                ..State::default()
            })
            .collect();
        Core {
            zone,
            state,
            line: VecDeque::new(),
            holder: None,
            integrity: None,
            has_titles: false,
        }
    }

    /// With the titles' jobs.
    fn with_titles(self) -> Core {
        Core {
            has_titles: true,
            ..self
        }
    }

    fn is_here(&self, i: usize) -> bool {
        self.has_titles || !TITLE_JOBS.contains(&DEFS[i].name)
    }

    fn index(&self, name: &str) -> Option<usize> {
        let i = DEFS.iter().position(|d| d.name == name)?;
        self.is_here(i).then_some(i)
    }

    /// Its result was last made at `made`, before this start: the next one is due a period after that. A server
    /// restarted more often than that would else never make it again (jobs.ts firstDueFor).
    fn made_before(&mut self, name: &str, made: i64, now: i64) {
        let Some(i) = self.index(name) else { return };
        if let Some(period) = DEFS[i].every_ms {
            let due = self.state[i].next_due.min(made.saturating_add(period));
            self.state[i].next_due = due.max(now + AFTER_START_MS);
        }
    }

    /// It was missed while the server was off.
    fn missed(&mut self, name: &str, now: i64) {
        if let Some(i) = self.index(name) {
            self.state[i].next_due = self.state[i].next_due.min(now + AFTER_START_MS);
        }
    }

    /// jobs.ts enqueue: false when it is running or already waiting.
    fn enqueue(&mut self, i: usize) -> bool {
        let s = &mut self.state[i];
        if s.running || s.queued {
            return false;
        }
        s.queued = true;
        self.line.push_back(Entry::Rust(i));
        true
    }

    /// "Run now". None: no such job.
    pub fn run_now(&mut self, name: &str) -> Option<bool> {
        let i = self.index(name)?;
        let started = self.enqueue(i);
        self.state[i].by_hand |= started;
        Some(started)
    }

    fn expire(&mut self, mono: u64) {
        self.line.retain(
            |e| !matches!(e, Entry::Node { seen, .. } if mono.saturating_sub(*seen) > STALE_MS),
        );
        // Taken back: held for too long, or Node has not been heard of for a few minutes.
        if matches!(self.holder, Some(Holder::Node { since, heard, .. })
            if mono.saturating_sub(since) > LEASE_MS || mono.saturating_sub(heard) > HEARD_MS)
        {
            self.holder = None;
        }
    }

    /// Node asks for its turn with a ticket of its own choosing, and asks again with the same one: a ticket
    /// that already holds the turn is answered `granted` again (a lost answer costs one more question).
    pub fn node_turn(&mut self, ticket: u64, mono: u64) -> bool {
        self.expire(mono);
        if let Some(Holder::Node {
            ticket: held,
            heard,
            ..
        }) = &mut self.holder
            && *held == ticket
        {
            *heard = mono;
            return true;
        }
        let mut in_line = false;
        for e in &mut self.line {
            if let Entry::Node { ticket: t, seen } = e
                && *t == ticket
            {
                *seen = mono;
                in_line = true;
            }
        }
        if !in_line {
            self.line.push_back(Entry::Node { ticket, seen: mono });
        }
        self.grant(mono);
        matches!(self.holder, Some(Holder::Node { ticket: t, .. }) if t == ticket)
    }

    /// The front of the line is Node's and nobody holds: Node's turn.
    fn grant(&mut self, mono: u64) {
        if self.holder.is_none()
            && let Some(Entry::Node { ticket, .. }) = self.line.front()
        {
            self.holder = Some(Holder::Node {
                ticket: *ticket,
                since: mono,
                heard: mono,
            });
            self.line.pop_front();
        }
    }

    /// A request that waited for the turn ended (Node went away): only its place in the line goes. A
    /// newer request with the same ticket, or a turn already given, stays.
    pub fn node_leave(&mut self, ticket: u64) {
        self.line
            .retain(|e| !matches!(e, Entry::Node { ticket: t, .. } if *t == ticket));
    }

    pub fn node_done(&mut self, ticket: u64, mono: u64) {
        if matches!(self.holder, Some(Holder::Node { ticket: t, .. }) if t == ticket) {
            self.holder = None;
        }
        self.line
            .retain(|e| !matches!(e, Entry::Node { ticket: t, .. } if *t == ticket));
        self.grant(mono);
    }

    /// Node started: whatever it held or waited for is gone.
    pub fn node_hello(&mut self) {
        self.line.retain(|e| matches!(e, Entry::Rust(_)));
        if matches!(self.holder, Some(Holder::Node { .. })) {
            self.holder = None;
        }
    }

    /// What the worker does now.
    pub fn next(&mut self, now: i64, mono: u64) -> Next {
        self.expire(mono);
        for (i, def) in DEFS.iter().enumerate() {
            // A clock that was ahead and is right now: never later than counted from now.
            let latest = def.next_due(&self.zone, now);
            self.state[i].next_due = self.state[i].next_due.min(latest);
            if self.is_here(i) && self.state[i].next_due <= now {
                self.enqueue(i);
            }
        }
        self.grant(mono);
        if let Some(holder) = &self.holder {
            // Node's turn can end by itself (not heard of): look again in a minute.
            let is_node = matches!(holder, Holder::Node { .. });
            return Next::Sleep(if is_node {
                Duration::from_secs(60)
            } else {
                SLEEP_MOST
            });
        }
        if let Some(Entry::Rust(i)) = self.line.front() {
            let i = *i;
            self.line.pop_front();
            let s = &mut self.state[i];
            s.queued = false;
            s.running = true;
            s.last_start = Some(now);
            self.holder = Some(Holder::Rust(i));
            return Next::Run(i);
        }
        let here = (0..DEFS.len()).filter(|i| self.is_here(*i));
        let soonest = here.map(|i| self.state[i].next_due).min().unwrap_or(now);
        let wait = u64::try_from(soonest.saturating_sub(now)).unwrap_or(0);
        Next::Sleep(Duration::from_millis(wait.max(1)).min(SLEEP_MOST))
    }

    pub fn finish(&mut self, i: usize, now: i64, outcome: Outcome) {
        let s = &mut self.state[i];
        match outcome {
            Outcome::Done(text) => {
                s.last_result = Some(if text.is_empty() { "done".into() } else { text });
                s.last_error = None;
                s.failures = 0;
            }
            Outcome::Failed(text) => {
                s.last_error = Some(text.chars().take(300).collect());
                s.failures = s.failures.saturating_add(1);
            }
        }
        s.running = false;
        s.by_hand = false;
        s.last_end = Some(now);
        s.next_due = DEFS[i].next_due(&self.zone, now);
        // A damaged database is as damaged an hour later, and reading all of it costs.
        let is_damaged = |why: &String| why.starts_with(crate::backup::DAMAGED);
        let is_worth_it = !s.last_error.as_ref().is_some_and(is_damaged);
        if DEFS[i].name == BACKUP && s.failures > 0 && is_worth_it {
            let again = now + (BACKUP_AGAIN_MS << (s.failures - 1).min(3));
            s.next_due = s.next_due.min(again);
        }
        if matches!(self.holder, Some(Holder::Rust(h)) if h == i) {
            self.holder = None;
        }
    }

    /// jobs.ts listJobs, for Rust's jobs.
    pub fn list(&self) -> Vec<Value> {
        let iso = |ms: i64| crate::time::iso(u64::try_from(ms).unwrap_or(0));
        let all = DEFS.iter().zip(&self.state).enumerate();
        all.filter(|(i, _)| self.is_here(*i))
            .map(|(_, (d, s))| {
                json!({
                    "name": d.name,
                    "label": d.label,
                    "schedule": match d.every_ms {
                        Some(ms) => format!("every {} min", ms / 60_000),
                        None => format!("daily at {:02}:00", d.hour),
                    },
                    "running": s.running,
                    "queued": s.queued,
                    "lastStart": s.last_start.map(iso),
                    "lastEnd": s.last_end.map(iso),
                    "lastResult": s.last_result,
                    "lastError": s.last_error,
                    "nextDue": iso(s.next_due),
                })
            })
            .collect()
    }
}

// ── the settings, the outside and the threads ────────────────────────────────────

/// The settings the jobs read each time they run (Admin › Settings can change them).
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// `backupFolder`, as set.
    pub backup_folder: String,
    /// `backupKeep`.
    pub backup_keep: f64,
    /// `imageCacheGb`.
    pub image_gb: f64,
    /// `imageCacheFolder`, as set.
    pub image_folder: String,
    /// `imdbMatching`.
    pub imdb_matching: bool,
}

type Fetch = Box<dyn Fn(&str) -> crate::poster_prefill::Fetched + Send + Sync>;
type Repairer = Box<dyn Fn(Repair) -> Result<Repaired, String> + Send + Sync>;
/// Runs a job of `TITLE_JOBS` to its end; what it did.
pub type TitleJobs = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

pub struct Env {
    pub database: PathBuf,
    pub plan: Box<dyn Fn() -> Plan + Send + Sync>,
    /// One TMDB image (w500) by its file name (poster_prefill.rs).
    pub fetch: Fetch,
    /// Node's repairs for the integrity check.
    pub repair: Repairer,
    /// Builds the IMDb index for the given year (the server's local one), puts it in place and tells Node.
    pub imdb: Box<dyn Fn(i64) -> Result<String, String> + Send + Sync>,
    /// False with `RUST_LEAVE=imdb`: the job is Node's again and is not listed here.
    pub imdb_here: bool,
    /// The titles' jobs. None: they are Node's.
    pub titles: Option<TitleJobs>,
}

pub struct Jobs {
    core: Mutex<Core>,
    wake: Condvar,
    /// Woken whenever the line or the holder changes: what a held turn request waits for.
    changed: tokio::sync::Notify,
    env: Env,
    base: Instant,
}

/// Whether the jobs are Node's again: `RUST_LEAVE=jobs`.
pub fn is_left() -> bool {
    std::env::var("RUST_LEAVE").is_ok_and(|list| list.split(',').any(|a| a.trim() == "jobs"))
}

impl Jobs {
    /// Starts the worker. None (and a line in the log): `RUST_LEAVE=jobs`, or a zone Rust cannot read.
    pub fn start(env: Env) -> Option<Arc<Jobs>> {
        if is_left() {
            return None;
        }
        let zone = match Zone::system() {
            Ok(zone) => zone,
            Err(why) => {
                crate::log::log(json!({ "event": "jobs_left_to_node", "why": why }));
                return None;
            }
        };
        let jobs = Jobs::with_zone(env, zone);
        let worker = jobs.clone();
        std::thread::Builder::new()
            .name("jobs".into())
            .spawn(move || worker.work())
            .ok()?;
        Some(jobs)
    }

    pub fn with_zone(env: Env, zone: Zone) -> Arc<Jobs> {
        let now = crate::time::now_ms() as i64;
        let core = Core::new(zone, now);
        let mut core = if env.titles.is_some() {
            core.with_titles()
        } else {
            core
        };
        let index = env.database.with_file_name("imdb.db");
        let built = std::fs::metadata(index).and_then(|about| about.modified());
        let built = built.ok().and_then(|at| at.duration_since(UNIX_EPOCH).ok());
        if let Some(built) = built {
            let made = i64::try_from(built.as_millis()).unwrap_or(i64::MAX);
            core.made_before("imdb-titles", made, now);
        }
        Arc::new(Jobs {
            core: Mutex::new(core),
            wake: Condvar::new(),
            changed: tokio::sync::Notify::new(),
            env,
            base: Instant::now(),
        })
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The worker and the held requests look again.
    fn poke(&self) {
        self.wake.notify_all();
        self.changed.notify_waiters();
    }

    fn mono(&self) -> u64 {
        u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Looks for the last copy. In the worker, for the start must not wait for a folder on a share that hangs.
    fn look_for_missed(&self) {
        let folder = backup_folder(&self.env.database, &(self.env.plan)().backup_folder);
        let age = disk::within("the backup folder", FOLDER_LIMIT, move || {
            crate::backup::since_last(&folder)
        });
        if age.flatten().is_some_and(|age| age > TOO_OLD) {
            let now = crate::time::now_ms() as i64;
            self.core().missed(BACKUP, now);
        }
    }

    fn work(self: Arc<Self>) {
        self.look_for_missed();
        let mut core = self.core();
        loop {
            let now = crate::time::now_ms() as i64;
            let step = core.next(now, self.mono());
            match step {
                Next::Run(i) => {
                    let by_hand = core.state[i].by_hand;
                    drop(core);
                    let outcome = self.run(i, by_hand);
                    core = self.core();
                    core.finish(i, crate::time::now_ms() as i64, outcome);
                    self.changed.notify_waiters();
                }
                Next::Sleep(how_long) => {
                    core = self
                        .wake
                        .wait_timeout(core, how_long)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
        }
    }

    fn run(&self, i: usize, by_hand: bool) -> Outcome {
        let name = DEFS[i].name;
        let done =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.job(name, by_hand)));
        let result = done.unwrap_or_else(|_| Err("the job broke off".into()));
        crate::log::log(match &result {
            Ok(summary) => json!({ "event": "job", "name": name, "summary": summary }),
            Err(error) => json!({ "event": "job_failed", "name": name, "error": error }),
        });
        match result {
            Ok(text) => Outcome::Done(text),
            Err(text) => Outcome::Failed(text),
        }
    }

    fn job(&self, name: &str, by_hand: bool) -> Result<String, String> {
        let plan = (self.env.plan)();
        let db = &self.env.database;
        let now = crate::time::now_ms();
        match name {
            "backup" => {
                let folder = backup_folder(db, &plan.backup_folder);
                // Read again now; None: not known, and then no old copy goes.
                let saved = crate::backup::saved_keep(db);
                let keep = saved.map(|saved| saved.unwrap_or(plan.backup_keep).max(0.0) as usize);
                if !by_hand
                    && keep != Some(0)
                    && let Some(age) = crate::backup::since_last(&folder)
                    && age < ONE_NIGHT
                {
                    let minutes = age.as_secs() / 60;
                    return Ok(format!("there is one from {minutes} min ago"));
                }
                let day = crate::time::iso(now)[..10].to_string();
                crate::backup::run(db, &folder, keep, &day)
            }
            "integrity" => {
                let (summary, report) = crate::integrity::run(db, now, &*self.env.repair)?;
                self.core().integrity = Some(report);
                Ok(summary)
            }
            "image-cache" => {
                let folder = crate::image_cache::folder(&plan.image_folder, db);
                let message = json!({ "folder": folder.to_string_lossy(), "gb": plan.image_gb });
                crate::cleanup::answer("/cleanup/images", &message, db)
                    .unwrap_or_else(|| Err("no such clean-up".into()))
            }
            "page-cache" => crate::cleanup::answer("/cleanup/pages", &json!({}), db)
                .unwrap_or_else(|| Err("no such clean-up".into())),
            "poster-prefill" => {
                let folder = crate::image_cache::folder(&plan.image_folder, db);
                let conn = crate::db::open(db).map_err(|e| e.to_string())?;
                let mut outside = Live {
                    fetch: &self.env.fetch,
                    started: Instant::now(),
                };
                crate::poster_prefill::run(
                    &conn,
                    &folder,
                    plan.image_gb,
                    crate::poster_prefill::BUDGET,
                    &mut outside,
                )
            }
            "imdb-titles" => {
                if !self.env.imdb_here || !plan.imdb_matching {
                    return Ok("IMDb matching is off".into());
                }
                let year = self.core().zone.fields(now as i64).year;
                let built = (self.env.imdb)(year)?;
                // A new index: both matching jobs run after this one, not up to 6 h later.
                let mut core = self.core();
                for name in ["imdb-unmatched", "imdb-verify"] {
                    core.run_now(name);
                }
                Ok(built)
            }
            name => match &self.env.titles {
                Some(run) => run(name),
                None => Err("no such job".into()),
            },
        }
    }

    /// server.ts "turned on, or missing 10 minutes after the start": on, and no index: builds one at once (a
    /// job already running or waiting is left alone, and one that failed is tried again after `IMDB_AGAIN_MS`). Called
    /// after every settings reload, so every 30 s.
    pub fn imdb_wanted(&self) {
        let dir = self
            .env
            .database
            .parent()
            .unwrap_or(std::path::Path::new("."));
        if self.env.imdb_here && (self.env.plan)().imdb_matching && !dir.join("imdb.db").exists() {
            let now = crate::time::now_ms() as i64;
            let mut core = self.core();
            let state = core.index("imdb-titles").map(|i| &core.state[i]);
            let failed_at = state
                .filter(|state| state.last_error.is_some())
                .and_then(|state| state.last_end);
            if failed_at.is_some_and(|at| (0..IMDB_AGAIN_MS).contains(&(now - at))) {
                return;
            }
            core.run_now("imdb-titles");
            drop(core);
            self.poke();
        }
    }

    /// The look after each reading of the settings. Matching just turned on builds a missing index at once
    /// (Node: onSettingChange); else that waits until the start-up is over (`up`: time since it began).
    /// `was_on`: what the last look saw.
    pub fn imdb_looked_at(&self, was_on: &mut bool, up: Duration) {
        let is_on = (self.env.plan)().imdb_matching;
        let before = std::mem::replace(was_on, is_on);
        let is_started = up >= Duration::from_millis(AFTER_START_MS.unsigned_abs());
        if (is_on && !before) || is_started {
            self.imdb_wanted();
        }
    }

    /// The control socket's `/jobs/...` calls: (status, body). None: not one of them.
    /// (A turn is answered at once here; `answer` below holds it.)
    pub fn answer_now(&self, method: &str, path: &str, body: &Value) -> Option<(u16, Value)> {
        let reply = match (method, path) {
            ("POST", "/jobs/hello") => {
                self.core().node_hello();
                self.poke();
                json!({ "rust": true })
            }
            ("GET", "/jobs/list") => {
                let core = self.core();
                let report = core.integrity.as_ref().map(Report::to_json);
                let mut items = core.list();
                items.retain(|j| self.env.imdb_here || j["name"] != "imdb-titles");
                json!({ "items": items, "integrity": report })
            }
            ("POST", "/jobs/turn") => {
                let ticket = body.get("ticket").and_then(Value::as_u64)?;
                let granted = self.core().node_turn(ticket, self.mono());
                self.poke();
                json!({ "ticket": ticket, "granted": granted })
            }
            ("POST", "/jobs/done") => {
                let ticket = body.get("ticket").and_then(Value::as_u64)?;
                self.core().node_done(ticket, self.mono());
                self.poke();
                json!({})
            }
            ("POST", "/jobs/run") => {
                let name = body.get("name").and_then(Value::as_str)?;
                let started = self.core().run_now(name);
                self.poke();
                match started {
                    Some(started) => json!({ "started": started }),
                    None => return Some((404, json!({ "error": "Unknown job" }))),
                }
            }
            _ => return None,
        };
        Some((200, reply))
    }
}

/// A turn request that ends before it is answered (Node died or went away) leaves the line.
struct Waiting<'a> {
    jobs: &'a Jobs,
    ticket: Option<u64>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket {
            self.jobs.core().node_leave(ticket);
            self.jobs.poke();
        }
    }
}

impl Jobs {
    /// Node's turn: held open until it is Node's (`HOLD` at most), then whether it is granted.
    pub async fn turn(&self, ticket: u64) -> bool {
        let deadline = tokio::time::Instant::now() + HOLD;
        let mut waiting = Waiting {
            jobs: self,
            ticket: Some(ticket),
        };
        loop {
            // Listening before looking: a change in between is not missed.
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let granted = self.core().node_turn(ticket, self.mono());
            self.wake.notify_all();
            if granted {
                // From here on `done` gives it back; the request's end no longer does.
                waiting.ticket = None;
                return true;
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                waiting.ticket = None;
                // Still in the line, for the next request with this ticket (60 s).
                return false;
            }
        }
    }
}

/// `jobs` is None when Rust has no jobs: Node is told so, and anything else is not ours. A turn is held.
pub async fn answer(
    jobs: Option<&Arc<Jobs>>,
    method: &str,
    path: &str,
    body: &Value,
) -> Option<(u16, Value)> {
    match jobs {
        Some(jobs) if (method, path) == ("POST", "/jobs/turn") => {
            let ticket = body.get("ticket").and_then(Value::as_u64)?;
            let granted = jobs.turn(ticket).await;
            Some((200, json!({ "ticket": ticket, "granted": granted })))
        }
        Some(jobs) => jobs.answer_now(method, path, body),
        None if (method, path) == ("POST", "/jobs/hello") => Some((200, json!({ "rust": false }))),
        None => path
            .starts_with("/jobs/")
            .then(|| (404, json!({ "error": "no jobs here" }))),
    }
}

/// Where the nightly copies are. `set`: the setting `backupFolder`.
pub fn backup_folder(database: &Path, set: &str) -> PathBuf {
    let configured = crate::settings::js_trim(set);
    if configured.is_empty() {
        let data = database.parent().unwrap_or(Path::new("."));
        return data.join("backups");
    }
    std::path::absolute(configured).unwrap_or_else(|_| PathBuf::from(configured))
}

struct Live<'a> {
    fetch: &'a Fetch,
    started: Instant,
}

impl crate::poster_prefill::Outside for Live<'_> {
    fn fetch(&mut self, file: &str) -> crate::poster_prefill::Fetched {
        (self.fetch)(file)
    }
    fn pause(&mut self, how_long: Duration) {
        std::thread::sleep(how_long);
    }
    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    fn is_disk_full(&self) -> bool {
        disk::PICTURES.is_low()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR_MS: i64 = 3_600_000;

    const T: i64 = 1_766_397_600_000; // 2025-12-22 10:00 UTC

    fn at(day: i64, h: i64, m: i64) -> i64 {
        // 2025-12-22 + day.
        T - 10 * HOUR_MS + day * 24 * HOUR_MS + h * HOUR_MS + m * 60_000
    }

    fn core_at(zone: Zone, now: i64) -> Core {
        Core::new(zone, now)
    }

    fn due(core: &Core, name: &str) -> String {
        core.list().into_iter().find(|j| j["name"] == name).unwrap()["nextDue"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn the_first_time_is_the_next_one_and_a_late_start_waits() {
        // Started at 10:00 UTC: 02:00, 04:00 and 05:00 are all tomorrow.
        let core = core_at(Zone::utc(), T);
        assert_eq!(due(&core, "poster-prefill"), "2025-12-23T02:00:00.000Z");
        assert_eq!(due(&core, "backup"), "2025-12-23T04:00:00.000Z");
        // Started at 03:30: the prefill's 02:00 is tomorrow's, backup's 04:00 is today's.
        let core = core_at(Zone::utc(), at(0, 3, 30));
        assert_eq!(due(&core, "poster-prefill"), "2025-12-23T02:00:00.000Z");
        assert_eq!(due(&core, "backup"), "2025-12-22T04:00:00.000Z");
        // In Kolkata (+5:30) the same instant is 09:00 local: tomorrow 04:00 local is 22:30 UTC.
        let core = core_at(Zone::from_changes(19_800, &[]), T);
        assert_eq!(due(&core, "backup"), "2025-12-22T22:30:00.000Z");
    }

    #[test]
    fn nothing_runs_twice_and_one_runs_at_a_time() {
        let mut core = core_at(Zone::utc(), at(0, 3, 30));
        // Nothing due: it sleeps until 04:00.
        assert_eq!(
            core.next(at(0, 3, 30), 0),
            Next::Sleep(Duration::from_secs(1800))
        );
        // 05:00: backup (04:00 was missed? no: it ran at 04:00 below). Run it at 04:00 first.
        assert_eq!(core.next(at(0, 4, 0), 0), Next::Run(0));
        assert_eq!(core.run_now("backup"), Some(false), "running");
        assert_eq!(core.run_now("integrity"), Some(true));
        assert_eq!(core.run_now("integrity"), Some(false), "waiting");
        assert_eq!(core.run_now("nothing"), None);
        // While backup runs nothing else starts.
        assert!(matches!(core.next(at(0, 4, 1), 1), Next::Sleep(_)));
        core.finish(0, at(0, 4, 2), Outcome::Done("7 MB".into()));
        assert_eq!(core.next(at(0, 4, 2), 2), Next::Run(1));
        // Run now was queued and runs once; backup's next time is tomorrow.
        assert_eq!(due(&core, "backup"), "2025-12-23T04:00:00.000Z");
        core.finish(1, at(0, 4, 3), Outcome::Failed("x".repeat(400)));
        let item = &core.list()[1];
        assert_eq!(item["lastError"].as_str().unwrap().len(), 300);
        assert_eq!(item["lastResult"], Value::Null);
        // Run now does not move the night's time: 05:00 today is still ahead.
        assert_eq!(due(&core, "integrity"), "2025-12-22T05:00:00.000Z");
    }

    #[test]
    fn node_and_rust_take_turns() {
        let mut core = core_at(Zone::utc(), at(0, 3, 30));
        // Node asks while nothing runs: at once.
        assert!(core.node_turn(11, 0));
        // Rust's job is due while Node runs: it waits.
        assert!(matches!(core.next(at(0, 4, 0), 10), Next::Sleep(_)));
        assert!(core.state[0].queued);
        // A second Node job waits behind it, in line.
        assert!(!core.node_turn(22, 20));
        core.node_done(11, 30);
        // The line is first come first served: Rust's backup, then Node's.
        assert_eq!(core.next(at(0, 4, 1), 40), Next::Run(0));
        assert!(!core.node_turn(22, 50));
        core.finish(0, at(0, 4, 2), Outcome::Done(String::new()));
        assert_eq!(core.list()[0]["lastResult"], "done");
        assert!(core.node_turn(22, 60));
        // Asked again with the ticket that holds it (the answer was lost): granted again.
        assert!(core.node_turn(22, 61));
        assert!(core.node_turn(22, 62));
        // Node dies holding it: Node's start gives it back.
        core.node_hello();
        assert!(
            matches!(core.next(at(0, 4, 3), 70), Next::Sleep(d) if d > Duration::from_secs(60))
        );
        assert!(core.node_turn(33, 80));
        // A ticket not asked for in 60 s leaves the line; the holder holds.
        core.node_hello();
        assert!(core.node_turn(44, 100));
        assert!(!core.node_turn(55, 100));
        assert!(
            !core.node_turn(66, 100 + STALE_MS + 1),
            "55 is gone, 66 waits"
        );
        assert_eq!(core.line.len(), 1);
    }

    #[test]
    fn a_turn_nobody_asks_about_is_taken_back() {
        let mut core = core_at(Zone::utc(), at(0, 3, 30));
        assert!(core.node_turn(1, 0));
        assert!(!core.node_turn(2, 1_000));
        // Node keeps asking with its ticket (every minute) while the job runs: it keeps the turn.
        for minute in 1..=30u64 {
            assert!(core.node_turn(1, minute * 60_000));
        }
        // Then it goes quiet (no question, no done): after 5 minutes the next one has the turn.
        assert!(!core.node_turn(2, 30 * 60_000 + HEARD_MS - 1_000));
        assert!(core.node_turn(2, 30 * 60_000 + HEARD_MS + 1_000));
        // Whatever the worker sleeps while Node holds is short, so it sees this too.
        assert!(
            matches!(core.next(at(0, 3, 31), 31 * 60_000 + HEARD_MS), Next::Sleep(d) if d <= Duration::from_secs(60))
        );
        // And a turn held for 6 h is taken back even when asked about.
        let mut core = core_at(Zone::utc(), at(0, 3, 30));
        assert!(core.node_turn(1, 0));
        // Node keeps asking about 1 (and 2 keeps its place) every 30 s for the whole 6 h.
        let mut at_ms = 0;
        while at_ms < LEASE_MS - 30_000 {
            at_ms += 30_000;
            assert!(core.node_turn(1, at_ms));
            assert!(!core.node_turn(2, at_ms));
        }
        // The turn is taken back although it was asked about; 2 was first in line.
        assert!(core.node_turn(2, LEASE_MS + 1_000));
        assert!(!core.node_turn(1, LEASE_MS + 1_000), "1 is behind 2 now");
    }

    #[test]
    fn the_sleep_ends_when_the_next_job_is_due_and_never_after_an_hour() {
        let mut core = core_at(Zone::utc(), at(0, 10, 0));
        // 02:00 tomorrow is 16 h away: an hour at most.
        assert_eq!(core.next(at(0, 10, 0), 0), Next::Sleep(SLEEP_MOST));
        assert_eq!(
            core.next(at(1, 1, 59), 0),
            Next::Sleep(Duration::from_secs(60))
        );
        let first = DEFS.iter().position(|def| def.name == "poster-prefill");
        assert_eq!(core.next(at(1, 2, 0), 0), Next::Run(first.unwrap()));
    }

    #[test]
    fn one_night_has_one_backup_and_run_now_another() {
        let dir = crate::db::test_folder().join(format!("pc-jobs-night-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let database = dir.join("database.db");
        crate::db::for_tests(&database)
            .execute_batch("CREATE TABLE t (x)")
            .unwrap();
        let env = Env {
            database,
            plan: Box::new(|| Plan {
                backup_keep: 7.0,
                ..Plan::default()
            }),
            fetch: Box::new(|_| crate::poster_prefill::Fetched::Nothing),
            repair: Box::new(|_| Err("none".into())),
            imdb: Box::new(|_| Err("none".into())),
            imdb_here: false,
            titles: None,
        };
        let jobs = Jobs::with_zone(env, Zone::utc());
        assert!(jobs.job("backup", false).unwrap().contains("checked"));
        assert_eq!(
            jobs.job("backup", false).unwrap(),
            "there is one from 0 min ago"
        );
        assert!(jobs.job("backup", true).unwrap().contains("checked"));
        // Asked for by hand: for that run only.
        let mut core = core_at(Zone::utc(), T);
        assert_eq!(core.run_now("backup"), Some(true));
        assert_eq!(core.next(T, 0), Next::Run(0));
        assert!(core.state[0].by_hand);
        core.finish(0, T, Outcome::Done(String::new()));
        assert!(!core.state[0].by_hand);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answers_for_node() {
        let env = Env {
            database: PathBuf::from("none.db"),
            plan: Box::new(Plan::default),
            fetch: Box::new(|_| crate::poster_prefill::Fetched::Nothing),
            repair: Box::new(|_| Err("none".into())),
            imdb: Box::new(|_| Err("none".into())),
            imdb_here: false,
            titles: None,
        };
        let jobs = Jobs::with_zone(env, Zone::utc());
        let ask = |m: &str, p: &str, b: Value| jobs.answer_now(m, p, &b);
        assert_eq!(
            ask("POST", "/jobs/hello", json!({})),
            Some((200, json!({ "rust": true })))
        );
        let (status, list) = ask("GET", "/jobs/list", json!({})).unwrap();
        assert_eq!(status, 200);
        assert_eq!(list["items"].as_array().unwrap().len(), 5);
        assert_eq!(list["integrity"], Value::Null);
        assert_eq!(
            ask("POST", "/jobs/turn", json!({})),
            None,
            "a ticket is needed"
        );
        let ticket = json!(4_503_599_627_370_496u64);
        let (_, turn) = ask("POST", "/jobs/turn", json!({ "ticket": ticket })).unwrap();
        assert_eq!(turn["granted"], true);
        assert_eq!(
            ask("POST", "/jobs/turn", json!({ "ticket": ticket }))
                .unwrap()
                .1["granted"],
            true
        );
        assert_eq!(
            ask("POST", "/jobs/done", json!({ "ticket": ticket })),
            Some((200, json!({})))
        );
        assert_eq!(
            ask("POST", "/jobs/run", json!({ "name": "backup" })),
            Some((200, json!({ "started": true })))
        );
        assert_eq!(
            ask("POST", "/jobs/run", json!({ "name": "backup" })),
            Some((200, json!({ "started": false })))
        );
        assert_eq!(
            ask("POST", "/jobs/run", json!({ "name": "people" }))
                .unwrap()
                .0,
            404
        );
        assert_eq!(ask("POST", "/jobs/run", json!({})), None);
        assert_eq!(ask("GET", "/jobs/other", json!({})), None);
        // No jobs here.
        assert_eq!(
            block(answer(None, "POST", "/jobs/hello", &json!({}))),
            Some((200, json!({ "rust": false })))
        );
        assert_eq!(
            block(answer(None, "GET", "/jobs/list", &json!({})))
                .unwrap()
                .0,
            404
        );
        assert_eq!(block(answer(None, "GET", "/api/x", &json!({}))), None);
    }

    /// The items Admin shows, as Node's own runner writes them (rust/tests/cases/jobs.json "list").
    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn a_turn_is_held_until_it_is_nodes_and_a_dropped_request_leaves() {
        let env = Env {
            database: PathBuf::from("none.db"),
            plan: Box::new(Plan::default),
            fetch: Box::new(|_| crate::poster_prefill::Fetched::Nothing),
            repair: Box::new(|_| Err("none".into())),
            imdb: Box::new(|_| Err("none".into())),
            imdb_here: false,
            titles: None,
        };
        let jobs = Jobs::with_zone(env, Zone::utc());
        let first = 101;
        assert!(block(jobs.turn(first)));
        // The answer was lost: asked again with the same ticket, it is granted again.
        assert!(block(jobs.turn(first)));
        // A second job waits; the first gives its turn back 50 ms later, and the held request answers.
        let giver = jobs.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            giver.answer_now("POST", "/jobs/done", &json!({ "ticket": first }));
        });
        let second = 202;
        assert!(block(jobs.turn(second)));
        thread.join().unwrap();
        // A third waits and its connection ends: it leaves the line, the holder is still the second.
        let ended =
            block(async { tokio::time::timeout(Duration::from_millis(50), jobs.turn(303)).await });
        assert!(ended.is_err());
        let core = jobs.core();
        assert!(core.line.iter().all(|e| matches!(e, Entry::Rust(_))));
        assert!(matches!(core.holder, Some(Holder::Node { ticket, .. }) if ticket == second));
    }

    #[test]
    fn the_list_equals_nodes() {
        let path = portalcast_base::testing::cases().join("jobs.json");
        let recorded: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        // The names, labels and hours are server.ts's own.
        let defs: Vec<(String, String, i64)> = recorded["defs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["name"].as_str().unwrap().to_string(),
                    d["label"].as_str().unwrap().to_string(),
                    d["hour"].as_i64().unwrap(),
                )
            })
            .collect();
        let mine: Vec<(String, String, i64)> = DEFS
            .iter()
            .filter(|d| d.every_ms.is_none())
            .map(|d| (d.name.to_string(), d.label.to_string(), d.hour))
            .collect();
        assert_eq!(mine, defs);
        let list = &recorded["list"];
        let ms = |text: &str| {
            crate::time::parse_sequelize_date(&format!(
                "{} +00:00",
                text.replace('T', " ").replace('Z', "")
            ))
            .unwrap() as i64
        };
        let start = ms(list["start"].as_str().unwrap());
        let mut core = core_at(Zone::utc(), start).with_titles();
        let same = |core: &Core, key: &str| {
            let rust: Vec<Value> = core.list();
            for node in list[key].as_array().unwrap() {
                let mine = rust.iter().find(|j| j["name"] == node["name"]).unwrap();
                assert_eq!(mine, node, "{key}");
            }
        };
        same(&core, "fresh");
        let run = list["runs"].as_array().unwrap();
        assert_eq!(run.len(), 2);
        // A job that ran and said something, and one that failed: the same two steps.
        for (i, step) in run.iter().enumerate() {
            let at = ms(step["start"].as_str().unwrap());
            let index = DEFS
                .iter()
                .position(|d| d.name == step["name"].as_str().unwrap())
                .unwrap();
            core.run_now(step["name"].as_str().unwrap());
            assert_eq!(core.next(at, 0), Next::Run(index));
            let end = ms(step["end"].as_str().unwrap());
            core.finish(
                index,
                end,
                match step["error"].as_str() {
                    Some(e) => Outcome::Failed(e.to_string()),
                    None => Outcome::Done(step["result"].as_str().unwrap().to_string()),
                },
            );
            let rust = &core.list()[index];
            assert_eq!(rust, &step["item"], "step {i}");
        }
    }

    #[test]
    fn a_failed_backup_is_tried_again_the_same_day() {
        let mut core = core_at(Zone::utc(), at(0, 3, 30));
        let mut now = at(0, 4, 0);
        assert_eq!(core.next(now, 0), Next::Run(0));
        // The last is the next night's own.
        for hours in [1, 2, 4, 8, 8, 1] {
            core.finish(0, now, Outcome::Failed("not enough room".into()));
            let due = core.state[0].next_due;
            assert_eq!(due - now, hours * HOUR_MS);
            now = due;
        }
        core.finish(0, now + 60_000, Outcome::Done(String::new()));
        assert_eq!(core.state[0].next_due, at(2, 4, 0));
        // Damage does not go away in an hour.
        let damaged = format!("{}: a page", crate::backup::DAMAGED);
        core.finish(0, at(2, 4, 1), Outcome::Failed(damaged));
        assert_eq!(core.state[0].next_due, at(3, 4, 0));
        // Another job waits for its own time.
        let i = DEFS.iter().position(|d| d.name == "page-cache").unwrap();
        core.finish(i, at(5, 5, 0), Outcome::Failed("busy".into()));
        assert_eq!(core.state[i].next_due, at(6, 5, 0));
    }

    #[test]
    fn a_backup_missed_while_the_server_was_off_is_made_up() {
        let dir = crate::db::test_folder().join(format!("pc-jobs-missed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("backups")).unwrap();
        let due_in = |is_looked_for: bool| {
            let now = crate::time::now_ms() as i64;
            let jobs = with_failing_imdb(&dir);
            // Far from its own hour, whenever this runs.
            let far = now + 12 * HOUR_MS;
            jobs.core().state[0].next_due = far;
            if is_looked_for {
                jobs.look_for_missed();
            }
            jobs.core().state[0].next_due - now
        };
        let copy = std::fs::File::create(dir.join("backups/portalcast-2025-12-01.db")).unwrap();
        let age = Duration::from_secs(3 * 24 * 3600);
        copy.set_modified(std::time::SystemTime::now() - age)
            .unwrap();
        assert!(due_in(true) < AFTER_START_MS + 60_000);
        assert_eq!(due_in(false), 12 * HOUR_MS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The start asks nothing of a folder: it may be on a share that hangs, and the server has to come up.
    #[test]
    fn the_start_does_not_wait_for_the_backup_folder() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let env = Env {
            database: PathBuf::from("none/database.db"),
            plan: Box::new(move || {
                count.fetch_add(1, SeqCst);
                Plan::default()
            }),
            fetch: Box::new(|_| crate::poster_prefill::Fetched::Nothing),
            repair: Box::new(|_| Err("none".into())),
            imdb: Box::new(|_| Err("none".into())),
            imdb_here: false,
            titles: None,
        };
        let jobs = Jobs::with_zone(env, Zone::utc());
        assert_eq!(
            asked.load(SeqCst),
            0,
            "where the folder is was not even asked"
        );
        jobs.look_for_missed();
        assert_eq!(asked.load(SeqCst), 1);
    }

    #[test]
    fn a_weekly_job_is_due_a_week_after_the_start_and_after_each_run() {
        let mut core = core_at(Zone::utc(), T);
        assert_eq!(due(&core, "imdb-titles"), "2025-12-29T10:00:00.000Z");
        let item = core.list().into_iter().find(|j| j["name"] == "imdb-titles");
        assert_eq!(item.unwrap()["schedule"], "every 10080 min");
        assert_eq!(core.run_now("imdb-titles"), Some(true));
        assert_eq!(core.run_now("imdb-titles"), Some(false), "waiting");
        let index = DEFS.iter().position(|d| d.name == "imdb-titles").unwrap();
        assert_eq!(core.next(T + 60_000, 0), Next::Run(index));
        core.finish(index, T + 3 * 60_000, Outcome::Done("7 titles".into()));
        assert_eq!(due(&core, "imdb-titles"), "2025-12-29T10:03:00.000Z");
    }

    #[test]
    fn a_clock_that_was_ahead_at_the_start_puts_no_job_off() {
        let mut core = core_at(Zone::utc(), at(400, 10, 0));
        assert_eq!(
            core.next(at(0, 3, 30), 0),
            Next::Sleep(Duration::from_secs(1800))
        );
        assert_eq!(due(&core, "backup"), "2025-12-22T04:00:00.000Z");
        assert_eq!(due(&core, "imdb-titles"), "2025-12-29T03:30:00.000Z");
        assert_eq!(core.next(at(0, 4, 0), 0), Next::Run(0));
    }

    /// With IMDb matching on, and a build that fails.
    fn with_failing_imdb(dir: &std::path::Path) -> Arc<Jobs> {
        let env = Env {
            database: dir.join("database.db"),
            plan: Box::new(|| Plan {
                imdb_matching: true,
                ..Plan::default()
            }),
            fetch: Box::new(|_| crate::poster_prefill::Fetched::Nothing),
            repair: Box::new(|_| Err("none".into())),
            imdb: Box::new(|_| Err("no space left".into())),
            imdb_here: true,
            titles: None,
        };
        Jobs::with_zone(env, Zone::utc())
    }

    #[test]
    fn a_missing_index_waits_for_the_start_up_unless_matching_is_turned_on() {
        let dir = crate::db::test_folder().join(format!("pc-jobs-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let i = DEFS.iter().position(|d| d.name == "imdb-titles").unwrap();
        for (mut was_on, up, is_asked) in [
            (true, 30, false),
            (false, 30, true),
            (true, 600, true),
        ] {
            let jobs = with_failing_imdb(&dir);
            jobs.imdb_looked_at(&mut was_on, Duration::from_secs(up));
            assert_eq!(jobs.core().state[i].queued, is_asked, "{up}");
            assert!(was_on);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_index_that_could_not_be_built_is_not_tried_again_at_once() {
        let dir = crate::db::test_folder().join(format!("pc-jobs-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jobs = with_failing_imdb(&dir);
        let i = DEFS.iter().position(|d| d.name == "imdb-titles").unwrap();
        jobs.imdb_wanted();
        assert!(jobs.core().state[i].queued);
        let now = crate::time::now_ms() as i64;
        assert_eq!(jobs.core().next(now, 0), Next::Run(i));
        jobs.core()
            .finish(i, now, Outcome::Failed("no space left".into()));
        jobs.imdb_wanted();
        assert!(!jobs.core().state[i].queued, "it has just failed");
        jobs.core().state[i].last_end = Some(now - IMDB_AGAIN_MS);
        jobs.imdb_wanted();
        assert!(jobs.core().state[i].queued, "six hours later");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_week_is_counted_from_the_index_and_not_from_the_start() {
        let dir = crate::db::test_folder().join(format!("pc-jobs-week-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = std::fs::File::create(dir.join("imdb.db")).unwrap();
        let i = DEFS.iter().position(|d| d.name == "imdb-titles").unwrap();
        // (days old, hours until it is due)
        for (days, hours) in [(6, 24), (30, 0)] {
            let age = Duration::from_secs(days * 24 * 3600);
            file.set_modified(std::time::SystemTime::now() - age)
                .unwrap();
            let now = crate::time::now_ms() as i64;
            let left = with_failing_imdb(&dir).core().state[i].next_due - now;
            let about = (hours * HOUR_MS).max(AFTER_START_MS);
            assert!((left - about).abs() < 60_000, "{days} days old: {left} ms");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_imdb_job_does_nothing_when_off_and_builds_when_on_and_missing() {
        let dir = crate::db::test_folder().join(format!("pc-jobs-imdb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let on = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = on.clone();
        let env = Env {
            database: dir.join("database.db"),
            plan: Box::new(move || Plan {
                imdb_matching: flag.load(std::sync::atomic::Ordering::SeqCst),
                ..Plan::default()
            }),
            fetch: Box::new(|_| crate::poster_prefill::Fetched::Nothing),
            repair: Box::new(|_| Err("none".into())),
            imdb: Box::new(|year| Ok(format!("built for {year}"))),
            imdb_here: true,
            titles: None,
        };
        let jobs = Jobs::with_zone(env, Zone::utc());
        let queued = |jobs: &Jobs| {
            let list = jobs.core().list();
            list.iter().find(|j| j["name"] == "imdb-titles").unwrap()["queued"] == true
        };
        assert_eq!(
            jobs.job("imdb-titles", false).unwrap(),
            "IMDb matching is off"
        );
        jobs.imdb_wanted();
        assert!(!queued(&jobs), "off: nothing is asked for");
        on.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            jobs.job("imdb-titles", false)
                .unwrap()
                .starts_with("built for 20")
        );
        std::fs::write(dir.join("imdb.db"), b"x").unwrap();
        jobs.imdb_wanted();
        assert!(!queued(&jobs), "there is an index");
        std::fs::remove_file(dir.join("imdb.db")).unwrap();
        jobs.imdb_wanted();
        assert!(queued(&jobs), "on and missing");
        // With RUST_LEAVE=imdb the job is not listed.
        let (code, listed) = jobs.answer_now("GET", "/jobs/list", &json!({})).unwrap();
        assert_eq!(code, 200);
        assert!(
            listed["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|j| j["name"] == "imdb-titles")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
