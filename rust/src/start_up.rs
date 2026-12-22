//! What a start without Node does to the database before anything else opens it (src/db/index.ts, src/server.ts `init`,
//! src/config/server.ts, src/config/profileSlots.ts, src/content/overrides.ts moveGenreOverridesToProfile).
//! rust/tests/cases/storage-steps.json is recorded from Node's start. In order, and what a stop after each leaves:
//!
//! 1. **Alone.** `server.lock` in the data folder: a second server of this kind stops here. Then the file itself, held
//!    from here to the end of the start: no other program, an older image neither, opens it in between. Somebody has
//!    it open: the start fails when something would be taken away, and else goes on beside it. What is to be done is
//!    looked up again once the file is held.
//! 2. **Whether the settings let the server start.** A refused start has changed nothing.
//! 3. **One copy** of the file as it is now, checked and on the disk under a name of its own, when something below takes
//!    data away, or when this version starts here for the first time. A stop leaves a `.partial`, removed by the next
//!    copy, or a copy with the note that its start is under way.
//! 4. **The schema** (schema.rs): only adds, each statement by itself. Watch progress from before profiles is set aside
//!    under another name before.
//! 5. **Which copies are shown**, once, for a database that has steps before it. Then the **storage steps**
//!    (storage_steps.rs), each noted when done.
//! 6. **The profile**: the default one with its id range (one transaction), the active one's range, the progress set
//!    aside (one transaction), credentials sealed (each profile by itself), category overrides given to the profile and
//!    that noted (one transaction).
//! 7. The set-up note; the version, which says that its copy was made, and the end of "under way" (one transaction).
//!
//! Between any two of these the file is one that this program and an older one start on. A database that has all of it
//! is only read.
//!
//! **Copies** are in the backup folder; none is ever written over.
//! - `portalcast-before-steps-<version>.db`, made before data is taken away, stays for good. With `MOST_COPIES` of them
//!   no other is made.
//! - `portalcast-before-<version>.db`: the newest `KEPT` stay. Older ones go only when this version had a whole start
//!   before. A version lower than the last one here makes none, deletes none and takes nothing away.
//! - A copy is used again only by the version whose start was interrupted after it, and only when nobody has written what
//!   viewers and admins write since.
//! - No copy without twice the database's size free. No copy: what needs one is left, said in `Started::problems` (in
//!   the log once a day), and the server starts. A copy or a step that failed is tried again after a day.
//!
//! Not as Node, on purpose:
//! - One copy for all that is due, checked, and none of a new install.
//! - Watch progress from before profiles becomes the active profile's; Node drops it.
//! - A profile whose credentials cannot be sealed does not keep the others open.
//! - The rows that say which copies of a title are shown are looked through only with storage steps to come, not at every
//!   start.
//! - A profile whose range cannot be told gets none, and is not asked, instead of the portal's own ids.
//! - A file that is no database stops the start.

#![allow(dead_code)] // wired by the lead

use crate::admin::Refused;
use crate::admin_profiles::{first_profile, slot_for};
use crate::js_json::JsObject;
use crate::list_routes::forget_profile;
use crate::log::{self, Level};
use crate::profile_secrets::{has_plain, object_in, seal, stored_config};
use crate::settings::{Settings, js_trim};
use crate::storage_steps::{self, has_table, note, save_note};
use crate::time::sequelize_date;
use portalcast_base::disk::free_bytes;
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const LOCK: &str = "server.lock";
/// How long another server may take to end: longer than Docker gives one it stops.
const WAIT: Duration = Duration::from_secs(15);
const LOOK: Duration = Duration::from_millis(200);

const PROGRESS: &str = "user_progress";
/// Watch progress from before profiles, until it is given to one.
const PROGRESS_ASIDE: &str = "user_progress_before_profiles";

/// `system_config`: the highest version that had a whole start here, `{"v"}`.
pub const VERSION_KEY: &str = "started_without_node";
/// A start that has its copy and is not at its end, `{"v", "file"}`.
const UNDER_WAY_KEY: &str = "start_under_way";
/// What was left undone, `{"v", "at", "why", "tried"}`. `tried`: it took work, and waits a day.
const WAITS_KEY: &str = "start_waits";
/// overrides.ts MOVE_FLAG.
const MOVED_KEY: &str = "genre_overrides_per_profile";
/// profileSlots.ts KEY.
const RANGES_KEY: &str = "profile_id_slots";

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// The most copies from before one-way steps: a step that never ends must not fill the disk.
const MOST_COPIES: usize = 3;
/// How many copies from before a version stay.
const KEPT: usize = 2;
const STEPS: &str = "steps-";

/// The environment, or a test's.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

pub struct Setup<'a> {
    pub database: &'a Path,
    /// The server's version, as the release has it.
    pub version: &'a str,
    pub env: Env<'a>,
    /// The key that opens what is stored sealed, from the data folder. Asked once the server has the folder's lock.
    pub key: &'a dyn Fn(&Path) -> Result<[u8; 32], String>,
    /// Free bytes where a folder is; None: not known.
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    pub wait: Duration,
    /// Milliseconds since 1970.
    pub now: u64,
}

/// A database that is ready. Kept as long as the server runs: it holds the lock.
#[must_use = "the lock goes with it"]
#[derive(Debug)]
pub struct Started {
    /// The active profile and its id range, if it has one.
    pub profile: Option<i64>,
    pub range: Option<u64>,
    /// What a profile that leaves something out has (server.ts providerDefaults), for `Side::switch`.
    pub defaults: Value,
    /// What was left for the next start, or failed, in words for the admin.
    pub problems: Vec<String>,
    _lock: Option<File>,
}

/// The start as the program does it. Blocks, with a large old database for minutes. Err: the server must end, and why.
pub fn at_start(version: &str) -> Result<Started, String> {
    let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let key = |folder: &Path| {
        let secret = crate::secret::Secret::resolve(folder)?;
        Ok(secret.encryption_key())
    };
    start(&Setup {
        database: &crate::db::database_path(),
        version,
        env: &env,
        key: &key,
        free: &free_bytes,
        wait: WAIT,
        now: crate::time::now_ms(),
    })
}

pub fn start(s: &Setup<'_>) -> Result<Started, String> {
    let folder = s.database.parent().ok_or("the database has no folder")?;
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let lock = take_lock(folder, s.wait)?;
    let key = (s.key)(folder).map_err(|e| format!("the server's secret: {e}"))?;
    let (mut c, is_alone) = match open_database(s, &key)? {
        Access::Alone(c) => (c, true),
        Access::Shared(c) => (c, false),
        Access::ReadOnly(why) => return only_read(s, &key, lock, &why),
    };
    // Now that the file is held: what was seen before may be past.
    let seen = look(s, &c, &key).map_err(said)?;
    let settings = settings_of(&c, &key).map_err(said)?;
    let mut problems = Problems(Vec::new());
    if let Some(why) = may_start(&settings, s.env)? {
        problems.add(why);
    }
    let backups = backup_folder(&settings, folder);
    let copy = copy_first(s, &c, &backups, &seen, is_alone, &mut problems);
    // What a copy was made for and did not work: not again at every start.
    let mut undone = prepare(&mut c, &copy.of_all, &seen, s.now, &mut problems)?;

    let defaults = preset(s.env);
    let given = give_first_profile(&mut c, &defaults, &key, s.now);
    problems.unless("the default profile was not made", given);
    let profile = crate::override_store::profile(&c).map_err(said)?;
    let range = profile.and_then(|profile| {
        let given = range_of(&mut c, profile, s.now);
        problems.unless("the active profile has no id range", given)
    });
    let back = bring_back(&mut c, profile, &copy.of_all, s.now);
    problems.unless("watch progress from before profiles is not shown yet", back);
    let sealed = seal_open(&c, &key, &copy.of_all, s.now, &mut problems);
    let moved = move_overrides(&mut c, profile, &copy.of_all, s.now);
    for (what, done) in [
        ("the provider's credentials are stored open", sealed),
        ("category overrides are not the profile's own yet", moved),
    ] {
        // Without a copy the reason is said already.
        if let (Err(why), Ok(())) = (done, &copy.of_all) {
            let why = format!("{what}: {why}");
            problems.add(why.clone());
            undone.get_or_insert(why);
        }
    }

    let noted = crate::sign_in_page::note_set_up(&c, &sequelize_date(s.now));
    problems.unless("the set-up was not noted", noted.map_err(said));
    let ended = end(&mut c, s, &seen, &copy, undone.as_deref()).map_err(said);
    problems.unless("the end of the start was not noted", ended);
    if seen.is_known {
        trim(&backups);
    }
    Ok(Started {
        profile,
        range,
        defaults: provider_defaults(&defaults),
        problems: problems.0,
        _lock: lock,
    })
}

/// Notes the version, and what is left; the start is not under way any more.
fn end(
    c: &mut Connection,
    s: &Setup<'_>,
    seen: &Look,
    copy: &Copied,
    undone: Option<&str>,
) -> rusqlite::Result<()> {
    let is_first = !seen.is_known && !seen.is_lower && copy.is_there;
    let was_under_way = !note(c, UNDER_WAY_KEY)?.is_null();
    let is_over = copy.is_there && undone.is_none() && !note(c, WAITS_KEY)?.is_null();
    if !is_first && !was_under_way && !is_over && undone.is_none() {
        return Ok(());
    }
    let tx = writing(c)?;
    if is_first {
        save_note(&tx, VERSION_KEY, &json!({ "v": s.version }), s.now)?;
    }
    let forget = "DELETE FROM system_config WHERE key = ?1";
    tx.execute(forget, [UNDER_WAY_KEY])?;
    if let Some(why) = undone {
        save_note(&tx, WAITS_KEY, &waiting(s, why, true), s.now)?;
    } else if is_over {
        tx.execute(forget, [WAITS_KEY])?;
    }
    tx.commit()
}

fn said(error: rusqlite::Error) -> String {
    error.to_string()
}

struct Problems(Vec<String>);

impl Problems {
    fn add(&mut self, what: String) {
        log::say(
            Level::Error,
            json!({ "event": "start_problem", "problem": what }),
        );
        self.0.push(what);
    }

    /// The value, or None with a problem more.
    fn unless<T>(&mut self, what: &str, done: Result<T, String>) -> Option<T> {
        done.map_err(|why| self.add(format!("{what}: {why}"))).ok()
    }
}

fn warn(event: &str, why: &str) {
    log::say(Level::Warn, json!({ "event": event, "why": why }));
}

fn writing(c: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    c.transaction_with_behavior(TransactionBehavior::Immediate)
}

// ── alone ───────────────────────────────────────────────────────────────────────

/// The lock of this data folder. None: there can be none here (a file system without, a file that cannot be written).
fn take_lock(folder: &Path, wait: Duration) -> Result<Option<File>, String> {
    let path = folder.join(LOCK);
    let opened = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path);
    let file = match opened {
        Ok(file) => file,
        Err(error) => {
            warn("server_lock_unknown", &error.to_string());
            return Ok(None);
        }
    };
    let begun = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if begun.elapsed() < wait => std::thread::sleep(LOOK),
            Err(TryLockError::WouldBlock) => {
                let folder = folder.display();
                return Err(format!(
                    "another PortalCast server runs on {folder}: stop it first"
                ));
            }
            Err(TryLockError::Error(error)) => {
                warn("server_lock_unknown", &error.to_string());
                return Ok(None);
            }
        }
    }
}

fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// It cannot be written, or not even made.
fn is_read_only(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::ReadOnly | ErrorCode::CannotOpen | ErrorCode::PermissionDenied)
    )
}

/// The database with nobody beside this connection until it closes. In WAL every other connection holds a shared lock as
/// long as it is there, and this one asks for the whole file; a file that is not in WAL shows only one at work.
fn open_alone(database: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open(database)?;
    c.busy_timeout(Duration::ZERO)?;
    // Before anything is read; the rest as db.rs has it.
    c.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")?;
    c.busy_timeout(Duration::from_secs(5))?;
    c.execute_batch(
        "PRAGMA cache_size=-32768; PRAGMA mmap_size=268435456; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;",
    )?;
    Ok(c)
}

enum Access {
    Alone(Connection),
    /// Somebody else has it open too, and nothing is to be taken away.
    Shared(Connection),
    /// Why it cannot be written.
    ReadOnly(String),
}

fn open_database(s: &Setup<'_>, key: &[u8; 32]) -> Result<Access, String> {
    let name = s.database.display();
    let begun = Instant::now();
    loop {
        match open_alone(s.database) {
            Ok(c) => return Ok(Access::Alone(c)),
            Err(error) if is_read_only(&error) => return Ok(Access::ReadOnly(said(error))),
            Err(error) if !is_busy(&error) => return Err(format!("{name} does not open: {error}")),
            Err(_) => {}
        }
        let beside = crate::db::open(s.database).and_then(|c| {
            let is_harmless = !look(s, &c, key)?.will_take();
            Ok((c, is_harmless))
        });
        match beside {
            Ok((c, true)) => {
                warn("database_open_elsewhere", "another program has it open");
                return Ok(Access::Shared(c));
            }
            Ok((_, false)) => {}
            Err(error) if is_busy(&error) => {}
            Err(error) => return Err(format!("{name} does not open: {error}")),
        }
        if begun.elapsed() >= s.wait {
            return Err(format!(
                "another program has {name} open (an older server?), and this start would take data away: stop it first"
            ));
        }
        std::thread::sleep(LOOK);
    }
}

/// A start on data that cannot be written: as it is.
fn only_read(
    s: &Setup<'_>,
    key: &[u8; 32],
    lock: Option<File>,
    why: &str,
) -> Result<Started, String> {
    let mut problems = Problems(Vec::new());
    problems.add(format!("the database cannot be written: {why}"));
    let c = Connection::open_with_flags(s.database, OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
    let settings = c.as_ref().and_then(|c| settings_of(c, key).ok());
    if let Some(why) = may_start(&settings.unwrap_or_else(Settings::defaults), s.env)? {
        problems.add(why);
    }
    let profile = c
        .as_ref()
        .and_then(|c| crate::override_store::profile(c).ok().flatten());
    let ranges = c.as_ref().and_then(|c| note(c, RANGES_KEY).ok());
    let range = profile
        .zip(ranges)
        .and_then(|(profile, ranges)| ranges.get(profile.to_string())?.as_u64());
    Ok(Started {
        profile,
        range,
        defaults: provider_defaults(&preset(s.env)),
        problems: problems.0,
        _lock: lock,
    })
}

// ── may it start ────────────────────────────────────────────────────────────────

fn settings_of(c: &Connection, key: &[u8; 32]) -> rusqlite::Result<Settings> {
    if has_table(c, "system_config")? {
        Settings::load(c, Some(key))
    } else {
        Ok(Settings::defaults())
    }
}

/// server.ts: with `ADMIN_PASSWORD` and no admin's address, any address signs in with it. Err: not where `NODE_ENV` says
/// production. Else what to tell the admin.
pub fn may_start(settings: &Settings, env: Env<'_>) -> Result<Option<String>, String> {
    let has_address =
        !settings.text("adminEmail").is_empty() || !settings.list("adminEmails").is_empty();
    if env("ADMIN_PASSWORD").is_none() || has_address {
        return Ok(None);
    }
    let why = "No admin email is set: any email and ADMIN_PASSWORD sign in as admin. Set ADMIN_EMAIL (or ADMIN_EMAILS).";
    if env("NODE_ENV").as_deref() == Some("production") {
        return Err(why.into());
    }
    Ok(Some(why.into()))
}

// ── what is to be done ──────────────────────────────────────────────────────────

/// The database as a start finds it.
struct Look {
    is_new: bool,
    /// This version had a whole start here already.
    is_known: bool,
    /// A higher one had.
    is_lower: bool,
    /// Something will be taken away, or changed so that an older version cannot read it.
    will_go: bool,
    has_old_progress: bool,
    /// Why this version leaves it for now.
    waits: Option<String>,
}

impl Look {
    /// Whether this start needs the file for itself.
    fn will_take(&self) -> bool {
        self.has_old_progress || (self.will_go && !self.is_lower && self.waits.is_none())
    }
}

fn look(s: &Setup<'_>, c: &Connection, key: &[u8; 32]) -> rusqlite::Result<Look> {
    let is_new = c.query_row("SELECT NOT EXISTS (SELECT 1 FROM sqlite_master)", [], |r| {
        r.get::<_, bool>(0)
    })?;
    let last = note(c, VERSION_KEY)?;
    let last = last["v"].as_str();
    let has_old_progress = old_progress(c)? > 0;
    let will_go = !is_new
        && (storage_steps::is_copy_needed(c)?
            || has_old_progress
            || !credentials(c, key)?.open.is_empty()
            || (has_profile(c)? && (has_table(c, PROGRESS_ASIDE)? || has_old_overrides(c)?)));
    let waits = note(c, WAITS_KEY)?;
    let is_waiting = is_of_today(s, &waits) && waits["tried"] == true;
    Ok(Look {
        is_new,
        is_known: last == Some(s.version),
        is_lower: last.is_some_and(|last| order(last) > order(s.version)),
        will_go,
        has_old_progress,
        waits: is_waiting.then(|| waits["why"].as_str().unwrap_or("it failed").into()),
    })
}

fn waiting(s: &Setup<'_>, why: &str, is_tried: bool) -> Value {
    json!({ "v": s.version, "at": s.now, "why": why, "tried": is_tried })
}

/// Whether this version wrote the note, less than a day ago.
fn is_of_today(s: &Setup<'_>, note: &Value) -> bool {
    let age = note["at"].as_u64().and_then(|at| s.now.checked_sub(at));
    note["v"] == s.version && age.is_some_and(|age| age < DAY_MS)
}

/// A part after the "-" of a version: numbers come before words.
type Part = (bool, u64, String);

/// `1.8.0-beta.2` in a form that compares: it comes before `1.8.0`.
fn order(version: &str) -> (Vec<u64>, bool, Vec<Part>) {
    let version = version.split('+').next().unwrap_or_default();
    let (numbers, before) = version.split_once('-').unwrap_or((version, ""));
    let numbers = numbers.split('.').map(|n| n.parse().unwrap_or(0));
    let part = |part: &str| match part.parse::<u64>() {
        Ok(number) => (false, number, String::new()),
        Err(_) => (true, 0, part.to_string()),
    };
    let parts = before.split('.').filter(|p| !p.is_empty()).map(part);
    (numbers.collect(), before.is_empty(), parts.collect())
}

fn count(c: &Connection, table: &str) -> rusqlite::Result<i64> {
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
}

/// The columns of a table in `main`, or in the copy that is attached.
fn columns(c: &Connection, base: &str, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement = c.prepare("SELECT name FROM pragma_table_info(?1, ?2)")?;
    let names = statement.query_map([table, base], |r| r.get(0))?;
    names.collect()
}

fn is_from_before_profiles(columns: &[String]) -> bool {
    !columns.is_empty() && !columns.iter().any(|name| name == "profileId")
}

/// Rows of watch progress from before profiles, whose key has none. schema.rs drops that table.
fn old_progress(c: &Connection) -> rusqlite::Result<i64> {
    if is_from_before_profiles(&columns(c, "main", PROGRESS)?) {
        count(c, PROGRESS)
    } else {
        Ok(0)
    }
}

/// A profile whose config has a credential that is not sealed.
struct Open {
    id: i64,
    stored: String,
    sealed: String,
}

#[derive(Default)]
struct Credentials {
    open: Vec<Open>,
    /// Profiles that cannot be sealed, and why (without a value).
    odd: Vec<String>,
}

fn credentials(c: &Connection, key: &[u8; 32]) -> rusqlite::Result<Credentials> {
    let mut all = Credentials::default();
    if !has_table(c, "config_profiles")? {
        return Ok(all);
    }
    let sql = "SELECT id, config FROM config_profiles WHERE typeof(config) = 'text' ORDER BY id";
    let mut statement = c.prepare(sql)?;
    let rows = statement.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, stored) = row?;
        let Some(config) = stored_config(&stored).filter(has_plain) else {
            continue;
        };
        match seal(&config, key) {
            Ok(sealed) => all.open.push(Open {
                id,
                stored,
                sealed: sealed.to_json(),
            }),
            Err(why) => all.odd.push(format!("profile {id}: {why}")),
        }
    }
    Ok(all)
}

const OF_NO_PROFILE: &str = "genre_key NOT LIKE 'p%:%'";

/// Whether category overrides wait to be given to a profile.
fn has_old_overrides(c: &Connection) -> rusqlite::Result<bool> {
    if !has_table(c, "genre_overrides")? || is_true(&note(c, MOVED_KEY)?) {
        return Ok(false);
    }
    let sql = format!("SELECT EXISTS (SELECT 1 FROM genre_overrides WHERE {OF_NO_PROFILE})");
    c.query_row(&sql, [], |r| r.get(0))
}

/// Whether JavaScript takes a stored value for true.
fn is_true(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64() != Some(0.0),
        _ => true,
    }
}

/// Whether there is an active one.
fn has_profile(c: &Connection) -> rusqlite::Result<bool> {
    Ok(has_table(c, "config_profiles")? && crate::override_store::profile(c)?.is_some())
}

// ── the copy ────────────────────────────────────────────────────────────────────

/// services/backup.ts backupFolder.
fn backup_folder(settings: &Settings, data: &Path) -> PathBuf {
    let set = js_trim(settings.text("backupFolder"));
    if set.is_empty() {
        return data.join("backups");
    }
    std::path::absolute(set).unwrap_or_else(|_| PathBuf::from(set))
}

struct Copied {
    /// Ok: whatever is taken away in this start is in a copy, or there was nothing. Err: why not.
    of_all: Result<(), String>,
    /// Whether this version's own way back is there (or not needed: a new install).
    is_there: bool,
}

/// The one copy of this start, before anything is changed.
fn copy_first(
    s: &Setup<'_>,
    c: &Connection,
    backups: &Path,
    seen: &Look,
    is_alone: bool,
    problems: &mut Problems,
) -> Copied {
    let none = |why: &str, is_there: bool| Copied {
        of_all: Err(why.into()),
        is_there,
    };
    let whole = Copied {
        of_all: Ok(()),
        is_there: true,
    };
    if seen.is_new {
        return whole;
    }
    if !seen.will_go && (seen.is_known || seen.is_lower) {
        return none("no copy was needed when the server started", true);
    }
    if seen.is_lower {
        let why = "a newer version ran here before: this one makes no copy and takes nothing away";
        problems.add(why.into());
        return none(why, false);
    }
    if let Some(why) = &seen.waits {
        // It was in the log when it happened.
        problems.0.push(format!("{why} (tried again after a day)"));
        return none(why, false);
    }
    if seen.will_go && !is_alone {
        let why = "another program has the database open: nothing is taken away";
        problems.add(why.into());
        return none(why, false);
    }
    let made = copy_now(s, c, backups, if seen.will_go { STEPS } else { "" });
    let noted = made.and_then(|file| {
        let under_way = json!({ "v": s.version, "file": file });
        if has_table(c, "system_config").map_err(tried)? {
            save_note(c, UNDER_WAY_KEY, &under_way, s.now).map_err(tried)?;
        }
        Ok(())
    });
    let Err(Trouble { why, is_tried }) = noted else {
        return whole;
    };
    let why = format!("no copy of the database could be made: {why}");
    let before = note(c, WAITS_KEY).unwrap_or_default();
    if is_of_today(s, &before) && !is_tried {
        problems.0.push(why.clone());
    } else {
        problems.add(why.clone());
        // Not noted: it is said again at the next start.
        let _ = save_note(c, WAITS_KEY, &waiting(s, &why, is_tried), s.now);
    }
    none(&why, false)
}

/// Why there is no copy. `is_tried`: it took work, which every start would repeat.
struct Trouble {
    why: String,
    is_tried: bool,
}

fn untried(why: String) -> Trouble {
    Trouble {
        why,
        is_tried: false,
    }
}

fn tried(error: rusqlite::Error) -> Trouble {
    Trouble {
        why: said(error),
        is_tried: true,
    }
}

/// A copy of the database as it is now. Its file's name.
fn copy_now(s: &Setup<'_>, c: &Connection, backups: &Path, kind: &str) -> Result<String, Trouble> {
    std::fs::create_dir_all(backups).map_err(|e| untried(format!("{}: {e}", backups.display())))?;
    if let Some(file) = copy_of_interrupted(s, c, backups, kind) {
        log::log(json!({ "event": "database_copy_used_again", "file": file }));
        return Ok(file);
    }
    if kind == STEPS && copies(backups, |part| part.starts_with(STEPS)).len() >= MOST_COPIES {
        return Err(untried(format!(
            "{MOST_COPIES} earlier ones (portalcast-before-{STEPS}*.db) are in the backup folder already: move them away"
        )));
    }
    enough_space(s, backups).map_err(untried)?;
    let is_kept = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    let version: String = s.version.chars().filter(is_kept).collect();
    let name = |n: usize| match n {
        1 => format!("portalcast-before-{kind}{version}.db"),
        _ => format!("portalcast-before-{kind}{version}-{n}.db"),
    };
    let mut names = (1..=MOST_COPIES + 1).map(name);
    let file = names
        .find(|file| !backups.join(file).exists())
        .ok_or_else(|| untried("there are several of this version already".into()))?;
    let begun = Instant::now();
    make_copy(c, backups, &file).map_err(|why| Trouble {
        why,
        is_tried: true,
    })?;
    log::log(json!({
        "event": "database_copied", "file": file, "ms": begun.elapsed().as_millis() as u64,
    }));
    Ok(file)
}

/// Writes `file`, which is not there: whole, checked, and on the disk when this returns.
fn make_copy(c: &Connection, backups: &Path, file: &str) -> Result<(), String> {
    remove_partial(backups);
    let partial = backups.join(format!("{file}.partial"));
    let written = c.execute("VACUUM INTO ?1", [partial.to_string_lossy()]);
    let checked = written.and_then(|_| is_sound(&partial)).map_err(said);
    let made = checked.and_then(|is_sound| {
        if !is_sound {
            return Err("it failed its integrity check".to_string());
        }
        let opened = File::options().write(true).open(&partial);
        let synced = opened.and_then(|file| file.sync_all());
        let named = synced.and_then(|()| std::fs::rename(&partial, backups.join(file)));
        named.map_err(|e| e.to_string())
    });
    if made.is_err() {
        remove_partial(backups);
    }
    // The name too, where a folder can be written out.
    let _ = File::open(backups).and_then(|folder| folder.sync_all());
    made
}

/// Half a copy that a stop left behind.
fn remove_partial(backups: &Path) {
    for entry in std::fs::read_dir(backups).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let is_ours = name.to_str().is_some_and(|name| {
            name.starts_with("portalcast-before-") && name.ends_with(".db.partial")
        });
        if is_ours {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn is_sound(copy: &Path) -> rusqlite::Result<bool> {
    let c = Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let found: String = c.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    Ok(found == "ok")
}

/// A copy takes as much as the database, and the steps after it (the log, the compacted file) as much again.
fn enough_space(s: &Setup<'_>, backups: &Path) -> Result<(), String> {
    let mut log = s.database.as_os_str().to_owned();
    log.push("-wal");
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |m| m.len());
    let need = 2 * (size(s.database) + size(Path::new(&log)));
    let data = s.database.parent().unwrap_or(backups);
    for folder in [backups, data] {
        if let Some(free) = (s.free)(folder)
            && free < need
        {
            return Err(format!(
                "only {} MB are free in {}, {} MB are needed",
                free >> 20,
                folder.display(),
                (need >> 20) + 1
            ));
        }
    }
    Ok(())
}

/// The files in `backups` that `is_one` knows by the part of their name after `portalcast-before-`.
fn copies(backups: &Path, is_one: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(backups).into_iter().flatten().flatten();
    let is_copy = |path: &PathBuf| {
        let name = path.file_name().and_then(|name| name.to_str());
        let part = name.and_then(|name| name.strip_prefix("portalcast-before-"));
        let part = part.and_then(|part| part.strip_suffix(".db"));
        part.is_some_and(&is_one)
    };
    let paths = entries.map(|entry| entry.path());
    paths.filter(is_copy).collect()
}

/// Of the copies from before a version, which have its number there, the newest `KEPT` stay.
fn trim(backups: &Path) {
    let is_versions = |part: &str| part.starts_with(|c: char| c.is_ascii_digit());
    let age = |path: &PathBuf| {
        let made = std::fs::metadata(path).and_then(|m| m.modified());
        // One whose age is not known counts as new.
        made.map_or(Duration::ZERO, |at| {
            SystemTime::now().duration_since(at).unwrap_or_default()
        })
    };
    let mut all = copies(backups, is_versions);
    all.sort_by_cached_key(age);
    for path in all.iter().skip(KEPT) {
        let name = path.file_name().map(|name| name.to_string_lossy());
        match std::fs::remove_file(path) {
            Ok(()) => log::log(json!({ "event": "old_copy_removed", "file": name })),
            Err(error) => warn("old_copy_not_removed", &error.to_string()),
        }
    }
}

/// The copy of this version's own start that was interrupted after it, if it is still one of this database.
fn copy_of_interrupted(
    s: &Setup<'_>,
    c: &Connection,
    backups: &Path,
    kind: &str,
) -> Option<String> {
    let under_way = note(c, UNDER_WAY_KEY).ok()?;
    let file = under_way["file"].as_str()?;
    let is_ours = under_way["v"] == s.version
        && file.starts_with(&format!("portalcast-before-{kind}"))
        && !file.contains(['/', '\\']);
    let path = backups.join(file);
    if !is_ours || !path.is_file() || !is_sound(&path).unwrap_or(false) {
        return None;
    }
    c.execute("ATTACH ?1 AS copy", [path.to_string_lossy()])
        .ok()?;
    let is_same = is_same_state(c);
    let _ = c.execute_batch("DETACH copy");
    is_same.unwrap_or(false).then(|| file.to_string())
}

/// What viewers and admins write while a server runs, and a start does not: a server that ran since shows here.
const WRITTEN: [&str; 12] = [
    "users",
    PROGRESS,
    "user_list",
    "refresh_tokens",
    "device_codes",
    "tokens",
    "stream_failures",
    "subtitle_choices",
    "media_info",
    "content_overrides",
    "security_events",
    "libraries",
];

/// Whether the attached copy has the same rows of these, the same profiles and the same settings.
fn is_same_state(c: &Connection) -> rusqlite::Result<bool> {
    for table in WRITTEN {
        let then = columns(c, "copy", table)?;
        let now = columns(c, "main", table)?;
        if table == PROGRESS && is_from_before_profiles(&then) {
            continue; // set aside by the start
        }
        let is_kept = match (then.is_empty(), now.is_empty()) {
            (true, true) => true,
            // Made by the start.
            (true, false) => count(c, &format!("main.{table}"))? == 0,
            (false, true) => false,
            (false, false) => is_same(c, &format!("`{}`", then.join("`, `")), table, "1")?,
        };
        if !is_kept {
            return Ok(false);
        }
    }
    for table in ["config_profiles", "system_config"] {
        if columns(c, "copy", table)?.is_empty() || columns(c, "main", table)?.is_empty() {
            return Ok(false);
        }
    }
    // The start seals the configs.
    Ok(
        is_same(c, "id, name, isActive, isEnabled", "config_profiles", "1")?
            && is_same(c, "key, value", "system_config", "key LIKE 'setting:%'")?,
    )
}

fn is_same(c: &Connection, columns: &str, table: &str, which: &str) -> rusqlite::Result<bool> {
    let sql = format!(
        "SELECT (SELECT count(*) FROM main.{table} WHERE {which}) = (SELECT count(*) FROM copy.{table} WHERE {which})
           AND NOT EXISTS (SELECT {columns} FROM main.{table} WHERE {which} EXCEPT SELECT {columns} FROM copy.{table} WHERE {which})"
    );
    c.query_row(&sql, [], |r| r.get(0))
}

// ── tables and steps ────────────────────────────────────────────────────────────

/// Tables, columns, indexes and storage steps. What of it failed although there was a copy.
fn prepare(
    c: &mut Connection,
    copy: &Result<(), String>,
    seen: &Look,
    now: u64,
    problems: &mut Problems,
) -> Result<Option<String>, String> {
    if old_progress(c).map_err(said)? > 0 {
        // Without it the next line would drop them.
        let aside = format!("ALTER TABLE `{PROGRESS}` RENAME TO `{PROGRESS_ASIDE}`");
        c.execute_batch(&aside)
            .map_err(|e| format!("watch progress from before profiles cannot be set aside: {e}"))?;
    }
    let mut report = crate::schema::prepare(c);
    for change in &report.changes {
        log::log(json!({ "event": "schema", "change": change }));
    }
    let is_due = !storage_steps::steps_due(c).map_err(said)?.is_empty();
    if is_due && !seen.is_new {
        let chosen = crate::title_store::choose_shown(c).map_err(said);
        problems.unless("which copies of a title are shown was not settled", chosen);
    }
    let mut undone = None;
    let steps = storage_steps::run_steps(c, copy, now);
    // Without a copy the reason is said already.
    if let (Some(why), Ok(())) = (steps.stopped, copy) {
        let why = format!("storage steps wait: {why}");
        problems.add(why.clone());
        undone = Some(why);
    }
    if !report.failures.is_empty() {
        // A unique index needs the step that takes repeated rows away.
        report = crate::schema::prepare(c);
    }
    for failure in report.failures {
        problems.add(format!("the database's tables are not complete: {failure}"));
    }
    Ok(undone)
}

/// Watch progress from before profiles becomes the active profile's; what it has already stays. The table set aside goes
/// when every row of it is taken over whole, or is in a copy.
fn bring_back(
    c: &mut Connection,
    profile: Option<i64>,
    copy: &Result<(), String>,
    now: u64,
) -> Result<(), String> {
    if !has_table(c, PROGRESS_ASIDE).map_err(said)? {
        return Ok(());
    }
    let profile = profile.ok_or("no profile is active")?;
    let old = columns(c, "main", PROGRESS_ASIDE).map_err(said)?;
    let has = |name: &str| old.iter().any(|column| column == name);
    let (mut names, mut values) = (vec!["profileId"], vec![profile.to_string()]);
    for name in ["userId", "mediaId", "progress", "completed", "meta"] {
        if has(name) {
            names.push(name);
            values.push(name.into());
        }
    }
    for name in ["createdAt", "updatedAt"] {
        let value = if has(name) { name } else { "NULL" };
        names.push(name);
        values.push(format!("IFNULL({value}, ?1)"));
    }
    let is_whole = old.iter().all(|column| names.contains(&column.as_str()));
    let tx = writing(c).map_err(said)?;
    let all = count(&tx, PROGRESS_ASIDE).map_err(said)?;
    let sql = format!(
        "INSERT OR IGNORE INTO {PROGRESS} ({}) SELECT {} FROM {PROGRESS_ASIDE}",
        names.join(", "),
        values.join(", ")
    );
    let taken = tx.execute(&sql, [sequelize_date(now)]).map_err(said)?;
    if (!is_whole || taken as i64 != all) && copy.is_err() {
        // None of it: what a viewer removes meanwhile would come back with the next start.
        return Err(format!("{all} rows wait in {PROGRESS_ASIDE} for a copy"));
    }
    tx.execute_batch(&format!("DROP TABLE {PROGRESS_ASIDE}"))
        .and_then(|()| tx.commit())
        .map_err(said)?;
    log::log(json!({ "event": "old_progress_shown", "profile": profile, "rows": taken }));
    Ok(())
}

// ── the profile ─────────────────────────────────────────────────────────────────

/// A whole number as JavaScript writes it; 80 for what is none.
fn port(text: Option<String>) -> Value {
    let number = text.and_then(|text| js_trim(&text).parse::<f64>().ok());
    match number.filter(|n| n.is_finite() && *n != 0.0) {
        Some(n) if n.fract() == 0.0 && n.abs() < 1e15 => json!(n as i64),
        Some(n) => json!(n),
        None => json!(80),
    }
}

/// server.ts ConfigDefault, in its order.
fn preset(env: Env<'_>) -> Vec<(&'static str, Value)> {
    let of = |name: &str, otherwise: &str| {
        let value = env(name).filter(|value| !value.is_empty());
        json!(value.unwrap_or_else(|| otherwise.into()))
    };
    let is_on = |name: &str| json!(env(name).as_deref() == Some("true"));
    vec![
        ("hostname", of("STALKER_HOST", "portal.example.com")),
        ("port", port(env("STALKER_PORT"))),
        ("https", is_on("STALKER_HTTPS")),
        ("contextPath", of("STALKER_PATH", "stalker_portal")),
        ("mac", of("STALKER_MAC", "00:1A:79:00:00:00")),
        ("stbType", of("STALKER_STB", "MAG254")),
        ("groups", json!([])),
        ("proxy", json!(false)),
        ("tokens", json!([])),
        ("playCensored", is_on("PLAY_CENSORED")),
        ("providerType", json!("stalker")),
        ("username", json!("user")),
        ("password", json!("password")),
    ]
}

/// server.ts providerDefaults: never a device's address.
fn provider_defaults(preset: &[(&'static str, Value)]) -> Value {
    let own = ["mac", "proxy", "tokens", "providerType"];
    let shared = preset.iter().filter(|(field, _)| !own.contains(field));
    let shared = shared.map(|(field, value)| ((*field).to_string(), value.clone()));
    Value::Object(shared.collect())
}

fn give_first_profile(
    c: &mut Connection,
    preset: &[(&'static str, Value)],
    key: &[u8; 32],
    now: u64,
) -> Result<bool, String> {
    let mut config: JsObject = object_in("{}").ok_or("no object")?;
    for (field, value) in preset {
        config.set(field, Some(value.to_string()));
    }
    let tx = writing(c).map_err(said)?;
    let is_new = first_profile(&tx, &config, key, now).map_err(|refused| refused.message)?;
    tx.commit().map_err(said)?;
    if is_new {
        log::log(json!({ "event": "default_profile_made" }));
    }
    Ok(is_new)
}

/// profileSlots.ts slotFor for the active profile. One that is given another range than the first loses its lists before:
/// they have the portal's own ids.
fn range_of(c: &mut Connection, profile: i64, now: u64) -> Result<u64, String> {
    let mut is_dropped = false;
    loop {
        let tx = writing(c).map_err(said)?;
        let is_given = note(&tx, RANGES_KEY).map_err(said)?;
        let is_given = is_given.get(profile.to_string()).is_some();
        let range = slot_for(&tx, profile, now).map_err(|why| Refused::from(why).message)?;
        if is_given || range == 0 || is_dropped {
            tx.commit().map_err(said)?;
            return Ok(range);
        }
        drop(tx);
        forget_profile(c, profile).map_err(said)?;
        c.execute("DELETE FROM content_cache WHERE profileId = ?1", [profile])
            .map_err(said)?;
        is_dropped = true;
    }
}

/// server.ts encryptStoredCredentials, each profile by itself. An older server cannot read them then.
fn seal_open(
    c: &Connection,
    key: &[u8; 32],
    copy: &Result<(), String>,
    now: u64,
    problems: &mut Problems,
) -> Result<(), String> {
    let found = credentials(c, key).map_err(said)?;
    for why in found.odd {
        problems.add(format!("credentials stay stored open, {why}"));
    }
    if found.open.is_empty() {
        return Ok(());
    }
    copy.clone()?;
    let (mut count, mut failed) = (0, None);
    for one in &found.open {
        let sql =
            "UPDATE config_profiles SET config = ?1, updatedAt = ?2 WHERE id = ?3 AND config = ?4";
        let values = params![one.sealed, sequelize_date(now), one.id, one.stored];
        match c.execute(sql, values) {
            Ok(changed) => count += changed,
            Err(error) => failed = Some(format!("profile {}: {error}", one.id)),
        }
    }
    log::log(json!({ "event": "credentials_sealed", "profiles": count }));
    failed.map_or(Ok(()), Err)
}

/// overrides.ts moveGenreOverridesToProfile: once, what was set before overrides were per profile becomes this one's.
/// What it has set itself stays.
fn move_overrides(
    c: &mut Connection,
    profile: Option<i64>,
    copy: &Result<(), String>,
    now: u64,
) -> Result<(), String> {
    let Some(profile) = profile else {
        return Ok(());
    };
    if is_true(&note(c, MOVED_KEY).map_err(said)?) {
        return Ok(());
    }
    if has_old_overrides(c).map_err(said)? {
        copy.clone()?;
    }
    let moved = give_overrides(c, profile, now).map_err(said)?;
    if moved > 0 {
        log::log(json!({ "event": "overrides_moved", "profile": profile, "count": moved }));
    }
    Ok(())
}

fn give_overrides(c: &mut Connection, profile: i64, now: u64) -> rusqlite::Result<usize> {
    let tx = writing(c)?;
    let moved = tx.execute(
        &format!(
            "INSERT OR IGNORE INTO genre_overrides
               (genre_key, display_name, hidden, sort_order, virtual, virtual_title, holds, createdAt, updatedAt)
             SELECT 'p{profile}:' || genre_key, display_name, hidden, sort_order, virtual, virtual_title, holds, ?1, ?1
             FROM genre_overrides WHERE {OF_NO_PROFILE} ORDER BY rowid"
        ),
        [sequelize_date(now)],
    )?;
    tx.execute(
        &format!("DELETE FROM genre_overrides WHERE {OF_NO_PROFILE}"),
        [],
    )?;
    save_note(&tx, MOVED_KEY, &json!(true), now)?;
    tx.commit()?;
    Ok(moved)
}

#[cfg(test)]
#[path = "start_up_tests.rs"]
mod tests;
