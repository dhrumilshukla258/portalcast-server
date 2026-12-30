//! Keeps the catalog's snapshot file and version up to date (src/content/catalog/store.ts): looks at the
//! change log every 5 s, counts the version (answer_version.rs), and has a new file built when the
//! changes have waited a minute, the last build is 10 minutes old, and they are worth a new file
//! (`is_worth_a_file`) or the file is 12 hours old. A build is this program run
//! once more (catalog_build.rs), so its memory goes back when it ends. Looks go on meanwhile and
//! the version moves (Node's stands still during a build).
//!
//! **Shadow** (`Mode::Shadow`): it only reads. Node is taken for its builder: it works out when a
//! build is due and which version there should be, and logs where Node does something else
//! (`Watch`). Its own version is never given to anyone.
//!
//! **One look** is four small queries on a connection of its own, one folder listing and one `stat`;
//! a file's header is read once.
//!
//! What is not Node's way, on purpose:
//! - A build that failed twice in a row is tried every 10 minutes, not every minute (Node has two
//!   other ways to build; here there is none). It stays due, whatever it was for.
//! - The categories are read again after a build: when they, or the profile, are no longer those
//!   the file was made with, it is made again. Node reads them before the build's own read and
//!   would keep the difference until the next change. Categories that cannot be read fail the build
//!   (Node: a file without any list).
//! - The clean-up of the log keeps its newest entry: without it the log's position falls to 0, and
//!   the next start takes the file for one from another database.

#![allow(dead_code)] // wired by the lead

use crate::answer_version::{Counted, Input, Look, Parts, new_boot};
use crate::catalog_triggers::{install_triggers, wrong_triggers};
use crate::heavy_turn;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How often it looks (store.ts POLL_MS).
pub const LOOK_EVERY: Duration = Duration::from_secs(5);
/// Changes wait this long, from the first one seen (QUIET_MS).
const QUIET_MS: u64 = 60_000;
/// Builds are this far apart, and this long after an old file was found at the start (MIN_REBUILD_MS).
const APART_MS: u64 = 10 * 60_000;
/// A file this old is made again for any change (changes.ts FILE_AGE_MS).
const FILE_AGE_MS: u64 = 12 * 3_600_000;
/// Changed lists this large weigh on memory: they are held unpacked, about five times this.
const LIST_BYTES: i64 = 2_000_000;
/// The waiting changes are counted this often at most (store.ts WEIGH_MS).
const WEIGH_MS: u64 = 60_000;
/// How long a build may take (format.ts BUILD_TIMEOUT_MS).
const BUILD_LIMIT: Duration = Duration::from_secs(600);
/// Log entries older than this go after a build (changes.ts pruneChanges).
const KEEP_LOG_MS: u64 = 30 * 86_400_000;

const MAGIC: &[u8; 8] = b"PCCAT01\n";
/// format.ts FORMAT.
const FORMAT: i64 = 2;
const MAX_HEADER: u64 = 64 << 20;

/// store.ts COPY_COLUMNS: the content_meta columns the file holds, by kind, in this order.
const TEXT_COLUMNS: [&str; 27] = [
    "id",
    "type",
    "name",
    "trimmedName",
    "year",
    "groupKey",
    "originalLanguage",
    "poster",
    "backdrop",
    "backdropHd",
    "logo",
    "portalCategoryId",
    "cast",
    "director",
    "overview",
    "imdbId",
    "rtRating",
    "tagline",
    "ageRating",
    "studios",
    "collection",
    "originalTitle",
    "premiered",
    "writers",
    "trailerKey",
    "source",
    "artLocked",
];
const NUMBER_COLUMNS: [&str; 8] = [
    "tmdbId",
    "isRepresentative",
    "rating",
    "ratingCount",
    "imdbRating",
    "imdbVotes",
    "metascore",
    "runtime",
];

fn copy_columns() -> Vec<Value> {
    let of = |name: &str, kind: &str| json!({ "name": name, "kind": kind });
    let mut all: Vec<Value> = TEXT_COLUMNS.iter().map(|name| of(name, "text")).collect();
    all.push(of("enrichedAt", "date"));
    all.extend(NUMBER_COLUMNS.iter().map(|name| of(name, "num")));
    all
}

// ── when ──

/// What to do now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Nothing,
    /// Build a new file; why.
    Build(&'static str),
    /// Remove old entries of the change log.
    Prune,
}

const START: &str = "start";
const CHANGES: &str = "changes";
const PROFILE: &str = "profile switch";
const UNUSABLE: &str = "file unusable";

/// What `next` decides from. Times are milliseconds of one clock that never goes back.
#[derive(Clone, Debug, Default)]
pub struct State {
    /// The usable file's version.
    held: Option<i64>,
    building: bool,
    /// Since when changes wait.
    pending: Option<u64>,
    /// When the last build ended, or the file was found at the start.
    last_build: Option<u64>,
    last_try: Option<u64>,
    /// Builds that failed in a row.
    failures: u32,
    /// A build that waits for nothing; why.
    soon: Option<&'static str>,
    /// The last build failed, and what it was for still stands.
    owed: bool,
    /// The waiting changes are not worth a new file yet.
    is_small: bool,
    prune: bool,
    /// A build was made because the reader refused the file; none more until it has opened one.
    rebuilt_refused: bool,
}

/// The step due at `now`, with the change log at `newest`.
pub fn next(s: &State, now: u64, newest: i64) -> Step {
    if s.building {
        return Step::Nothing;
    }
    if let Some(why) = s.soon {
        return Step::Build(why);
    }
    if s.prune {
        return Step::Prune;
    }
    if s.is_current(newest) {
        return Step::Nothing;
    }
    let past = |since: Option<u64>, ms: u64| since.is_none_or(|at| now.saturating_sub(at) >= ms);
    let quiet = s.pending.is_some() && past(s.pending, QUIET_MS);
    let is_worth = s.owed || !s.is_small;
    if quiet
        && is_worth
        && past(s.last_build, APART_MS)
        && (s.failures < 2 || past(s.last_try, APART_MS))
    {
        return Step::Build(CHANGES);
    }
    Step::Nothing
}

impl State {
    fn is_current(&self, newest: i64) -> bool {
        !self.owed && self.held.is_some_and(|held| newest <= held)
    }

    /// The first look: with the file found, or without one. A file older than the log is served, and
    /// built again as after any change; one that may be another profile's is built again at once.
    fn begin(&mut self, now: u64, held: Option<i64>, is_other_profile: bool) {
        self.held = held;
        if held.is_none() {
            self.soon = Some(START);
        } else {
            self.last_build = Some(now);
            self.soon = is_other_profile.then_some(PROFILE);
        }
    }

    /// A look found the log at `newest`.
    fn seen(&mut self, now: u64, newest: i64) {
        if self.building || self.soon.is_some() {
            return;
        }
        if self.is_current(newest) {
            self.pending = None;
        } else if self.pending.is_none() {
            self.pending = Some(now);
        }
    }

    /// store.ts rebuildCatalogSoon: at once, or right after the build that runs.
    fn ask(&mut self, why: &'static str) {
        if self.held.is_some() || self.building {
            self.soon = Some(why);
        }
    }

    fn started(&mut self, now: u64) {
        self.building = true;
        self.soon = None;
        self.pending = None;
        self.last_try = Some(now);
    }

    fn built(&mut self, now: u64, version: i64) {
        self.building = false;
        self.held = Some(version);
        self.last_build = Some(now);
        self.pending = None;
        self.failures = 0;
        self.owed = false;
        self.prune = true;
    }

    fn failed(&mut self) {
        self.building = false;
        self.failures += 1;
        self.owed = true;
    }

    /// The reader tried the file held: whether it could open it (store.ts checkHeldByFront). A
    /// refused one is built again, once.
    fn tried(&mut self, opened: bool) {
        if self.building {
            return;
        }
        if opened {
            self.rebuilt_refused = false;
        } else if !self.rebuilt_refused {
            self.rebuilt_refused = true;
            self.soon = Some(UNUSABLE);
        }
    }
}

/// Changes the file does not hold yet, by what they are (changes.ts Waiting); `list_bytes`: the
/// changed lists as stored (deflated).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Waiting {
    list_bytes: i64,
    categories: i64,
    people: i64,
    credits: i64,
    titles: i64,
}

/// changes.ts isWorthAFile: every reader lays the waiting changes over the older file itself,
/// except people search and the People tab, which know the people as they are in the file. So a real
/// share of the people or their credits, changed lists that weigh on memory, or a change of the
/// categories.
fn is_worth_a_file(w: &Waiting, copies: i64, people: i64) -> bool {
    let share = |n: i64, of: i64, part: i64| n > 0 && n * part >= of;
    w.list_bytes >= LIST_BYTES
        || w.categories > 0
        || share(w.people, people, 20)
        || share(w.credits, copies, 20)
        || share(w.titles, copies, 4)
}

/// The last count of the waiting changes: for this file, up to this change, made then.
#[derive(Clone, Copy, Debug)]
struct Weighed {
    version: i64,
    newest: i64,
    at: u64,
    is_worth: bool,
}

// ── the file ──

/// A usable snapshot file.
#[derive(Clone, Debug, PartialEq)]
struct Kept {
    path: PathBuf,
    version: i64,
    /// How many copies of titles and how many people it holds.
    copies: i64,
    people: i64,
    checksum: String,
    built_at: String,
    bytes: u64,
    modified: Option<SystemTime>,
}

impl Kept {
    fn modified_ms(&self) -> Option<u64> {
        let since = self.modified?.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        u64::try_from(since.as_millis()).ok()
    }

    /// Whether the reader speaks of this very file, and what it says (catalog_route.rs `held`).
    fn opened(&self, reader: &Value) -> Option<bool> {
        let is_it = reader["file"].as_str() == self.path.file_name()?.to_str()
            && reader["bytes"].as_u64() == Some(self.bytes)
            && reader["modifiedMs"].as_u64() == self.modified_ms();
        reader["ok"].as_bool().filter(|_| is_it)
    }
}

/// The snapshot files of a folder, newest version first.
fn snapshot_files(folder: &Path) -> Vec<(i64, PathBuf)> {
    let version = |name: &str| -> Option<i64> {
        name.strip_prefix("snapshot-")?
            .strip_suffix(".bin")
            .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))?
            .parse()
            .ok()
    };
    let mut files: Vec<(i64, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((version(entry.file_name().to_str()?)?, entry.path())))
        .collect();
    files.sort();
    files.reverse();
    files
}

/// format.ts readSnapshotHeader: the header alone, and whether the file is as long as it says. The
/// data's checksum is the reader's to check (catalog_file.rs; `State::tried`).
fn read_header(path: &Path) -> Result<Kept, String> {
    let said = |e: std::io::Error| e.to_string();
    let mut file = std::fs::File::open(path).map_err(said)?;
    let meta = file.metadata().map_err(said)?;
    let mut head = [0u8; 12];
    file.read_exact(&mut head)
        .map_err(|_| "not a snapshot file")?;
    if &head[..8] != MAGIC {
        return Err("not a snapshot file".into());
    }
    let len = u64::from(u32::from_le_bytes([head[8], head[9], head[10], head[11]]));
    if len > MAX_HEADER {
        return Err("snapshot header too large".into());
    }
    let mut text = Vec::new();
    file.take(len).read_to_end(&mut text).map_err(said)?;
    if text.len() as u64 != len {
        return Err("snapshot header cut short".into());
    }
    let header: Value = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
    if header["format"].as_i64() != Some(FORMAT) {
        return Err(format!("snapshot format {}", header["format"]));
    }
    for section in header["sections"].as_array().ok_or("no sections")? {
        let width = match section["type"].as_str() {
            Some("Uint8Array") => 1,
            Some("Uint16Array" | "Int16Array") => 2,
            Some("Int32Array" | "Uint32Array") => 4,
            Some("Float64Array") => 8,
            other => return Err(format!("unknown section type {other:?}")),
        };
        let end = section["length"].as_u64().and_then(|n| {
            n.checked_mul(width)?
                .checked_add(section["offset"].as_u64()?)
        });
        if end.is_none_or(|end| end > meta.len()) {
            return Err("snapshot file cut short".into());
        }
    }
    Ok(Kept {
        path: path.to_path_buf(),
        version: header["version"].as_i64().ok_or("no version")?,
        copies: header["counts"]["copies"].as_i64().unwrap_or(0),
        people: header["counts"]["people"].as_i64().unwrap_or(0),
        checksum: header["checksum"].as_str().unwrap_or("").to_string(),
        built_at: header["builtAt"].as_str().unwrap_or("").to_string(),
        bytes: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// The file in use: the newest that is not newer than the database (one that is comes from before
/// the log began again), or the one held. Err: it is there and cannot be used.
fn usable(
    files: &[(i64, PathBuf)],
    newest: i64,
    held: Option<&Kept>,
) -> Result<Option<Kept>, String> {
    let is_held = |path: &Path| held.is_some_and(|held| held.path == path);
    let found = files
        .iter()
        .find(|(version, path)| *version <= newest || is_held(path));
    let Some((_, path)) = found else {
        return Ok(None);
    };
    if let Some(held) = held.filter(|_| is_held(path))
        && std::fs::metadata(path)
            .is_ok_and(|now| now.len() == held.bytes && now.modified().ok() == held.modified)
    {
        return Ok(Some(held.clone()));
    }
    read_header(path).map(Some)
}

// ── the database ──

/// A connection that can only read, with a small cache: a look reads a handful of rows.
fn open(database: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA cache_size=-512; PRAGMA mmap_size=0;")?;
    Ok(conn)
}

fn number(conn: &Connection, sql: &str) -> rusqlite::Result<i64> {
    conn.prepare_cached(sql)?.query_row([], |row| row.get(0))
}

fn read(conn: &Connection) -> rusqlite::Result<Look> {
    // The schema first: a log that is made again after this shows at the next look.
    let schema = number(conn, "PRAGMA schema_version")?;
    let newest = match number(conn, "SELECT IFNULL(MAX(seq), 0) FROM catalog_changes") {
        Err(e) if e.to_string().contains("no such table") => None,
        found => Some(found?),
    };
    let profile = active_profile(conn)?.unwrap_or(0);
    let settings = conn
        .prepare_cached(
            "SELECT COUNT(*), IFNULL(CAST(MAX(updatedAt) AS TEXT), '') FROM system_config \
             WHERE key >= 'setting:' AND key < 'setting;'",
        )?
        .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(Look {
        newest,
        profile,
        settings,
        schema,
    })
}

/// changes.ts waitingChanges.
fn waiting(conn: &Connection, since: i64) -> rusqlite::Result<Waiting> {
    conn.prepare_cached(
        "SELECT (SELECT IFNULL(SUM(octet_length(value)), 0) FROM xtream_cache \
         WHERE key IN (SELECT key FROM catalog_changes WHERE tbl = 'list' AND seq > ?1)), \
         IFNULL(SUM(tbl = 'genres'), 0), IFNULL(SUM(tbl = 'person'), 0), \
         IFNULL(SUM(tbl = 'credits'), 0), IFNULL(SUM(tbl = 'title'), 0) FROM catalog_changes WHERE seq > ?1",
    )?
    .query_row([since], |row| {
        Ok(Waiting {
            list_bytes: row.get(0)?,
            categories: row.get(1)?,
            people: row.get(2)?,
            credits: row.get(3)?,
            titles: row.get(4)?,
        })
    })
}

fn active_profile(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached("SELECT id FROM config_profiles WHERE isActive = 1 LIMIT 1")?
        .query_row([], |row| row.get(0))
        .optional()
}

/// When the active profile was chosen or last changed; None: no profile, or no date this reads.
fn profile_changed(conn: &Connection) -> rusqlite::Result<Option<u64>> {
    let at: Option<Option<String>> = conn
        .prepare_cached("SELECT updatedAt FROM config_profiles WHERE isActive = 1 LIMIT 1")?
        .query_row([], |row| row.get(0))
        .optional()?;
    Ok(at
        .flatten()
        .and_then(|at| crate::time::parse_sequelize_date(&at)))
}

/// The categories a file is built with, in display order (store.ts genreIds).
#[derive(Clone, Debug, PartialEq)]
struct Categories {
    profile: Option<i64>,
    movies: Vec<String>,
    series: Vec<String>,
}

fn categories(conn: &Connection) -> rusqlite::Result<Categories> {
    let profile = active_profile(conn)?;
    let of = |kind: &str| -> rusqlite::Result<Vec<String>> {
        let mut statement = conn.prepare_cached(
            "SELECT id FROM genres WHERE type = ?1 AND (?2 IS NULL OR profileId = ?2) ORDER BY rowid",
        )?;
        let rows = statement.query_map(rusqlite::params![kind, profile], |row| {
            row.get::<_, String>(0)
        })?;
        let mut ids = Vec::new();
        for id in rows {
            let id = id?;
            let id = crate::catalog_groups::strip_id(&id, kind);
            if !id.is_empty() && id != "*" {
                ids.push(id.to_string());
            }
        }
        Ok(ids)
    };
    Ok(Categories {
        profile,
        movies: of("movie")?,
        series: of("series")?,
    })
}

// ── the shadow ──

/// Node may lag this far before it counts as a difference. Its own look is every 5 s, its stamp goes
/// out every second, and it does not look during a build.
const SEQ_LATE_MS: u64 = 120_000;
const LATE_MS: u64 = 30_000;
/// Answers changed and the version did not: after new title words, Node says so only when the titles
/// are cleaned, which takes minutes.
const ANSWERS_LATE_MS: u64 = 10 * 60_000;
/// Node's build may be this much ahead of ours: it looks at other moments.
const EARLY_MS: u64 = 15_000;
/// Node starts its keeper a while after this one: until then its builds are its start's.
const GRACE_MS: u64 = 120_000;
const HOUR_MS: u64 = 3_600_000;

/// What Node said last (its answer stamp).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stamped {
    /// Its catalog version; None: it has none.
    pub version: Option<String>,
    /// answer_version.rs `answers_hash`.
    pub answers: u64,
}

struct Open {
    since: u64,
    told: bool,
}

/// Compares, look by look, and remembers what it has said: a difference is logged once when it has
/// lasted too long, and once more when it is gone.
#[derive(Default)]
struct Watch {
    open: BTreeMap<&'static str, Open>,
    out: Vec<Value>,
    looks: u64,
    differences: u64,
    builds: u64,
    slowest_us: u64,
    /// When the first look was.
    begun: u64,
    /// Our log positions Node has not reached yet, and when they were seen.
    ahead: VecDeque<(u64, i64)>,
    latest_ms: u64,
    settings: Option<(i64, String)>,
    /// Node's `inputs` when a setting was saved that it has not counted yet.
    setting_due: Option<u64>,
    answers: Option<u64>,
    /// Node's version when what its answers show changed, and the version did not.
    answers_due: Option<String>,
    last: Option<Stamped>,
    hour: Option<u64>,
}

impl Watch {
    /// `differs` now (with what to say) or not; said once it has for `patience`.
    fn check(&mut self, now: u64, what: &'static str, patience: u64, differs: Option<Value>) {
        let Some(detail) = differs else {
            if let Some(open) = self.open.remove(what)
                && open.told
            {
                let lasted = now.saturating_sub(open.since) / 1000;
                self.out.push(
                    json!({ "event": "keeper_agrees_again", "what": what, "after_s": lasted }),
                );
            }
            return;
        };
        let open = self.open.entry(what).or_insert(Open {
            since: now,
            told: false,
        });
        let lasted = now.saturating_sub(open.since);
        if !open.told && lasted >= patience {
            open.told = true;
            self.say(what, lasted, detail);
        }
    }

    fn say(&mut self, what: &str, lasted_ms: u64, detail: Value) {
        self.differences += 1;
        self.out.push(json!({
            "event": "keeper_differs", "what": what, "for_s": lasted_ms / 1000, "detail": detail,
        }));
    }

    /// Node's version beside ours.
    fn compare(&mut self, now: u64, look: &Look, ours: Option<&Parts>, node: &Stamped) {
        let parts = node.version.as_deref().and_then(Parts::read);
        let odd = node.version.as_ref().filter(|_| parts.is_none());
        self.check(now, "version_unread", 0, odd.map(|v| json!({ "node": v })));
        let differs = (node.version.is_some() != ours.is_some()).then(|| {
            json!({ "node": node.version.is_some(), "rust": ours.is_some(), "log": look.newest.is_some() })
        });
        self.check(now, "has_version", SEQ_LATE_MS, differs);
        self.seq(now, look.newest, parts.as_ref());
        let differs = parts
            .as_ref()
            .filter(|parts| parts.profile != look.profile)
            .map(|parts| json!({ "node": parts.profile, "rust": look.profile }));
        self.check(now, "profile", LATE_MS, differs);

        // A saved setting moves Node's `inputs`.
        let before = self.last.take().and_then(|last| last.version);
        if self.settings.as_ref().is_some_and(|s| *s != look.settings) {
            let inputs = before.as_deref().and_then(Parts::read).map(|p| p.inputs);
            self.setting_due = self.setting_due.or(inputs);
        }
        self.settings = Some(look.settings.clone());
        self.setting_due = self
            .setting_due
            .filter(|due| parts.as_ref().is_some_and(|parts| parts.inputs <= *due));
        let differs = self.setting_due.map(|n| json!({ "node_inputs": n }));
        self.check(now, "setting_not_counted", LATE_MS, differs);

        // What answers show moved: so must the version they are kept under.
        if self.answers.is_some_and(|answers| answers != node.answers) && self.answers_due.is_none()
        {
            self.answers_due = before;
        }
        self.answers = Some(node.answers);
        if self.answers_due != node.version {
            self.answers_due = None;
        }
        let differs = self.answers_due.as_ref().map(|v| json!({ "node": v }));
        self.check(now, "answers_not_counted", ANSWERS_LATE_MS, differs);
        self.last = Some(node.clone());
    }

    /// How long Node takes to see a change, and whether it ever does.
    fn seq(&mut self, now: u64, newest: Option<i64>, node: Option<&Parts>) {
        let (Some(newest), Some(node)) = (newest, node) else {
            self.ahead.clear();
            self.check(now, "seq_behind", 0, None);
            self.check(now, "seq_ahead", 0, None);
            return;
        };
        // Bounded: that many looks behind, more say nothing new.
        if newest > node.seq
            && self.ahead.len() < 1000
            && self.ahead.back().is_none_or(|(_, seq)| *seq < newest)
        {
            self.ahead.push_back((now, newest));
        }
        while let Some((at, seq)) = self.ahead.front().copied()
            && seq <= node.seq
        {
            self.latest_ms = self.latest_ms.max(now.saturating_sub(at));
            self.ahead.pop_front();
        }
        let first = self.ahead.front().copied();
        let late = first.filter(|(at, _)| now.saturating_sub(*at) >= SEQ_LATE_MS);
        let differs = late.map(|(at, seq)| {
            let late_s = now.saturating_sub(at) / 1000;
            json!({ "node": node.seq, "rust": newest, "missing": seq, "late_s": late_s })
        });
        self.check(now, "seq_behind", 0, differs);
        let differs = (node.seq > newest).then(|| json!({ "node": node.seq, "rust": newest }));
        self.check(now, "seq_ahead", LATE_MS, differs);
    }

    /// Once an hour, that it looked.
    fn sum_up(&mut self, now: u64) {
        let since = *self.hour.get_or_insert(now);
        if now.saturating_sub(since) < HOUR_MS {
            return;
        }
        self.out.push(json!({
            "event": "keeper_looked", "looks": self.looks, "differences": self.differences,
            "builds": self.builds, "node_latest_ms": self.latest_ms, "slowest_us": self.slowest_us,
        }));
        self.hour = Some(now);
        (self.looks, self.differences, self.builds) = (0, 0, 0);
        (self.latest_ms, self.slowest_us) = (0, 0);
    }
}

// ── the keeper ──

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// Reads, compares with Node, writes nothing.
    Shadow,
    /// The triggers, the log and the files are ours.
    Live,
}

type Answer = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;
/// Runs the build program with one line of input; what it printed.
type Program = Box<dyn Fn(String) -> Answer + Send + Sync>;

/// What it works with; a test passes its own.
pub struct Setup {
    pub database: PathBuf,
    pub mode: Mode,
    /// Node's last stamp; None: none came yet. Asked in the shadow only.
    pub node: Box<dyn Fn() -> Option<Stamped> + Send + Sync>,
    /// catalog_route.rs `Catalog::held`: the newest file the reader tried, and whether it opened.
    pub reader: Box<dyn Fn() -> Value + Send + Sync>,
    pub program: Program,
    pub log: Box<dyn Fn(Value) + Send + Sync>,
    /// Milliseconds that never go back.
    pub clock: Box<dyn Fn() -> u64 + Send + Sync>,
}

struct Inside {
    state: State,
    counted: Counted,
    kept: Option<Kept>,
    /// The last look, once there was one.
    last: Option<Look>,
    /// Triggers that are not as they should be.
    wrong: Vec<String>,
    unreadable: bool,
    /// Why the newest file cannot be used, as last said.
    bad_file: Option<String>,
    weighed: Option<Weighed>,
    watch: Watch,
}

struct Shared {
    /// A routine build waits for its turn.
    is_in_line: AtomicBool,
    setup: Setup,
    folder: PathBuf,
    conn: Mutex<Option<Connection>>,
    inside: Mutex<Inside>,
}

#[derive(Clone)]
pub struct Keeper {
    shared: Arc<Shared>,
}

impl Keeper {
    pub fn new(setup: Setup) -> Keeper {
        let folder = setup.database.parent().unwrap_or(Path::new("."));
        let folder = folder.join("catalog");
        Keeper {
            shared: Arc::new(Shared {
                is_in_line: AtomicBool::new(false),
                setup,
                folder,
                conn: Mutex::default(),
                inside: Mutex::new(Inside {
                    state: State::default(),
                    counted: Counted::new(new_boot()),
                    kept: None,
                    last: None,
                    wrong: Vec::new(),
                    unreadable: false,
                    bad_file: None,
                    weighed: None,
                    watch: Watch::default(),
                }),
            }),
        }
    }

    /// The one that only watches Node.
    pub fn shadow(
        database: PathBuf,
        stamps: Arc<crate::api::Stamps>,
        catalog: Arc<crate::catalog_route::Catalog>,
    ) -> Keeper {
        let started = Instant::now();
        Keeper::new(Setup {
            database,
            mode: Mode::Shadow,
            node: Box::new(move || {
                stamps.get().map(|stamp| Stamped {
                    answers: crate::answer_version::answers_hash(&stamp),
                    version: stamp.catalog_version,
                })
            }),
            reader: Box::new(move || catalog.held()),
            program: Box::new(|_| {
                Box::pin(async { Err::<String, String>("the shadow builds nothing".into()) })
            }),
            log: Box::new(crate::log::log),
            clock: Box::new(move || started.elapsed().as_millis() as u64),
        })
    }

    fn inside(&self) -> MutexGuard<'_, Inside> {
        let inside = self.shared.inside.lock();
        inside.unwrap_or_else(PoisonError::into_inner)
    }

    fn is_live(&self) -> bool {
        self.shared.setup.mode == Mode::Live
    }

    fn log(&self, event: Value) {
        (self.shared.setup.log)(event);
    }

    /// Something changed that the log does not show. Call it when the write can be read, not before.
    pub fn note(&self, what: Input) {
        let mut inside = self.inside();
        inside.counted.note(what);
        if matches!(what, Input::Profile(_)) {
            inside.state.ask(PROFILE);
        }
    }

    /// The version answers may be kept under for a year; None: none may.
    pub fn version(&self) -> Option<String> {
        self.inside().counted.version()
    }

    /// The usable file: where Node reads it too.
    pub fn file(&self) -> Option<String> {
        let inside = self.inside();
        let kept = inside.kept.as_ref();
        kept.map(|kept| kept.path.to_string_lossy().into_owned())
    }

    /// Looks every 5 s and does what is due, for good.
    pub async fn run(self) {
        let mode = if self.is_live() { "live" } else { "shadow" };
        self.log(json!({ "event": "keeper_started", "mode": mode }));
        let mut tick = tokio::time::interval(LOOK_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let step = self.look().await;
            if !self.is_live() {
                continue;
            }
            match step {
                Step::Nothing => {}
                Step::Prune => self.prune().await,
                // A routine build stands in line with other heavy work; until it is its turn a build that
                // cannot wait (a profile switch, no file) goes ahead.
                Step::Build(CHANGES) => {
                    if !self.shared.is_in_line.swap(true, Ordering::Relaxed) {
                        let keeper = self.clone();
                        tokio::spawn(async move { keeper.build_in_turn().await });
                    }
                }
                Step::Build(why) => {
                    // Not waited for: the version must move while it runs.
                    let keeper = self.clone();
                    tokio::spawn(async move {
                        let _turn = heavy_turn::beside("catalog");
                        keeper.build(why).await
                    });
                }
            }
        }
    }

    /// One look: counts the version and says what is due.
    pub async fn look(&self) -> Step {
        let keeper = self.clone();
        let looked = tokio::task::spawn_blocking(move || keeper.look_now()).await;
        looked.unwrap_or_else(|_| {
            self.inside().counted.failed();
            Step::Nothing
        })
    }

    fn look_now(&self) -> Step {
        let at = Instant::now();
        // The files before the log: none is then newer than what is read of the database.
        let files = snapshot_files(&self.shared.folder);
        let held = self.inside().kept.clone();
        let (look, wrong) = match self.read_database() {
            Ok(read) => read,
            Err(error) => {
                let mut inside = self.inside();
                inside.counted.failed();
                let is_known = std::mem::replace(&mut inside.unreadable, true);
                drop(inside);
                if !is_known {
                    self.log(json!({ "event": "keeper_cannot_look", "error": error }));
                }
                return Step::Nothing;
            }
        };
        let found = usable(&files, look.newest.unwrap_or(0), held.as_ref());
        let is_first = {
            let inside = self.inside();
            let last = inside.last.as_ref();
            last.is_none_or(|last| last.newest.is_none())
        };
        let found_file = found.as_ref().ok().and_then(Option::as_ref);
        let is_other_profile =
            is_first && found_file.is_some_and(|kept| self.profile_changed_since(kept));
        let node = (!self.is_live()).then(|| (self.shared.setup.node)());
        // The shadow finds the file Node has just made: whether it was due is asked of the one before.
        let weighed = held.as_ref().filter(|_| !self.is_live()).or(found_file);
        let is_small =
            weighed.is_some_and(|kept| !self.is_worth_it(kept, look.newest.unwrap_or(0)));
        let took = u64::try_from(at.elapsed().as_micros()).unwrap_or(u64::MAX);
        let now = (self.shared.setup.clock)();
        // May wait while the reader checks a new file: the version goes first.
        let mut said = Vec::new();
        {
            let mut inside = self.inside();
            inside.unreadable = false;
            inside.wrong = wrong;
            let bad = found.as_ref().err().cloned();
            if bad.is_some() && bad != inside.bad_file {
                said.push(json!({ "event": "keeper_file_unusable", "error": bad }));
            }
            inside.bad_file = bad;
            let has_file = found.as_ref().is_ok_and(Option::is_some);
            let was_replaced = inside.kept != held;
            inside.counted.saw(look.clone(), has_file || was_replaced);
        }
        let reader = (self.shared.setup.reader)();
        let mut inside = self.inside();
        // A build that ended during this look knows its file better.
        let kept = if inside.kept == held {
            found.unwrap_or(None)
        } else {
            inside.kept.clone()
        };
        let is_live = self.is_live();
        inside.state.is_small = is_small;
        let step = inside.step(now, &look, kept, is_other_profile, &reader, is_live);
        if let Some(node) = node {
            inside.watch_node(now, &look, node.as_ref(), took);
            said.append(&mut inside.watch.out);
        }
        drop(inside);
        for event in said {
            self.log(event);
        }
        step
    }

    /// store.ts isBuildDue: whether the changes up to `newest` are worth a new file now.
    fn is_worth_it(&self, kept: &Kept, newest: i64) -> bool {
        if newest <= kept.version {
            return true;
        }
        let old = crate::time::now_ms().saturating_sub(FILE_AGE_MS);
        if kept.built_at <= crate::time::iso(old) {
            return true;
        }
        let now = (self.shared.setup.clock)();
        if let Some(last) = self.inside().weighed.filter(|w| w.version == kept.version)
            && (last.newest == newest || now.saturating_sub(last.at) < WEIGH_MS)
        {
            return last.is_worth;
        }
        let conn = self.shared.conn.lock();
        let conn = conn.unwrap_or_else(PoisonError::into_inner);
        let Some(Ok(changes)) = conn.as_ref().map(|conn| waiting(conn, kept.version)) else {
            return false; // looked at again in 5 s
        };
        drop(conn);
        let is_worth = is_worth_a_file(&changes, kept.copies, kept.people);
        self.inside().weighed = Some(Weighed {
            version: kept.version,
            newest,
            at: now,
            is_worth,
        });
        is_worth
    }

    /// store.ts profileChangedSince: the file does not say whose categories it holds. A profile
    /// changed while it was built may not be the file's either.
    fn profile_changed_since(&self, kept: &Kept) -> bool {
        let conn = self.shared.conn.lock();
        let conn = conn.unwrap_or_else(PoisonError::into_inner);
        let changed = conn
            .as_ref()
            .and_then(|c| profile_changed(c).ok().flatten());
        let limit = BUILD_LIMIT.as_millis() as u64;
        changed.is_some_and(|at| crate::time::iso(at + limit) > kept.built_at)
    }

    fn read_database(&self) -> Result<(Look, Vec<String>), String> {
        let held = self.shared.conn.lock();
        let mut held = held.unwrap_or_else(PoisonError::into_inner);
        let conn = match held.take() {
            Some(conn) => conn,
            None => open(&self.shared.setup.database).map_err(|e| e.to_string())?,
        };
        // After an error a new connection is made.
        let read = self.read_on(&conn).map_err(|e| e.to_string())?;
        *held = Some(conn);
        Ok(read)
    }

    /// What is in the database now, and the triggers that are wrong. Live, wrong ones are made again.
    fn read_on(&self, conn: &Connection) -> rusqlite::Result<(Look, Vec<String>)> {
        let look = read(conn)?;
        // Triggers go with their table: looked at when the schema changed.
        let is_known = {
            let inside = self.inside();
            let same = |last: &Look| last.schema == look.schema;
            inside.wrong.is_empty() && inside.last.as_ref().is_some_and(same)
        };
        if is_known {
            return Ok((look, Vec::new()));
        }
        let wrong = wrong_triggers(conn)?;
        if !self.is_live() || (wrong.is_empty() && look.newest.is_some()) {
            return Ok((look, wrong));
        }
        let mut writer = crate::db::open(&self.shared.setup.database)?;
        install_triggers(&mut writer, true)?;
        self.log(json!({ "event": "keeper_triggers_made", "were_wrong": wrong.len() }));
        Ok((read(conn)?, wrong_triggers(conn)?))
    }

    /// A routine build, when its turn comes; none when another was made while it stood in line.
    async fn build_in_turn(&self) -> Result<(), String> {
        let seen = self.inside().state.last_build;
        let _turn = heavy_turn::take("catalog").await;
        self.shared.is_in_line.store(false, Ordering::Relaxed);
        if self.inside().state.last_build != seen {
            return Ok(());
        }
        self.build(CHANGES).await
    }

    /// Has a new file built and takes it into use. In the shadow: refused.
    pub async fn build(&self, why: &'static str) -> Result<(), String> {
        if !self.is_live() {
            return Err("the shadow builds nothing".into());
        }
        {
            let now = (self.shared.setup.clock)();
            let mut inside = self.inside();
            if inside.state.building {
                return Err("a build is running".into());
            }
            inside.state.started(now);
        }
        let at = Instant::now();
        let result = self.build_file().await;
        let now = (self.shared.setup.clock)();
        let ms = at.elapsed().as_millis() as u64;
        let event = {
            let mut inside = self.inside();
            match &result {
                Ok((kept, again)) => {
                    inside.state.built(now, kept.version);
                    if *again {
                        inside.state.ask(PROFILE);
                    }
                    inside.kept = Some(kept.clone());
                    json!({
                        "event": "catalog_built", "why": why, "version": kept.version,
                        "bytes": kept.bytes, "ms": ms, "again": again,
                    })
                }
                Err(error) => {
                    inside.state.failed();
                    json!({
                        "event": "catalog_build_failed", "why": why, "ms": ms,
                        "in_a_row": inside.state.failures, "error": error,
                    })
                }
            }
        };
        self.log(event);
        result.map(|_| ())
    }

    /// The new file, checked, the older ones gone; and whether the categories changed meanwhile.
    async fn build_file(&self) -> Result<(Kept, bool), String> {
        let folder = self.shared.folder.clone();
        let database = self.shared.setup.database.clone();
        let (pid, ms) = (std::process::id(), crate::time::now_ms());
        let name = format!("snapshot-keeper-{pid}-{ms}.tmp");
        let tmp = folder.join(&name);
        let (made_with, line) = blocking(move || {
            remove_old_temps(&folder);
            let conn = open(&database).map_err(|e| e.to_string())?;
            let made_with = categories(&conn).map_err(|e| format!("categories: {e}"))?;
            let line = json!({
                "input": {
                    "dbPath": database.to_string_lossy(), "copyColumns": copy_columns(),
                    "genres": { "movie": made_with.movies, "series": made_with.series },
                },
                "dir": folder.to_string_lossy(), "tmpName": name, "builtAt": null, "holdMs": 0,
            });
            Ok((made_with, line.to_string()))
        })
        .await?;
        let result = (self.shared.setup.program)(line).await;
        let folder = self.shared.folder.clone();
        let database = self.shared.setup.database.clone();
        blocking(move || {
            let kept = match result.and_then(|said| reported(&said, &folder)) {
                Ok(kept) => kept,
                Err(error) => {
                    let _ = std::fs::remove_file(tmp);
                    return Err(error);
                }
            };
            for (_, path) in snapshot_files(&folder) {
                if path != kept.path {
                    let _ = std::fs::remove_file(path);
                }
            }
            // Not readable now: made again, rather than kept wrong.
            let now = open(&database).and_then(|conn| categories(&conn));
            Ok((kept, now.ok().as_ref() != Some(&made_with)))
        })
        .await
    }

    /// Removes the log's old entries.
    async fn prune(&self) {
        let database = self.shared.setup.database.clone();
        let before = crate::time::now_ms().saturating_sub(KEEP_LOG_MS);
        let pruned = blocking(move || {
            let conn = crate::db::open(&database).map_err(|e| e.to_string())?;
            prune_log(&conn, before).map_err(|e| e.to_string())
        });
        if let Err(error) = pruned.await {
            self.log(json!({ "event": "keeper_prune_failed", "error": error }));
        }
    }
}

/// Never the newest entry: the log's position must not fall.
fn prune_log(conn: &Connection, before_ms: u64) -> rusqlite::Result<usize> {
    let before = i64::try_from(before_ms).unwrap_or(i64::MAX);
    conn.execute(
        "DELETE FROM catalog_changes WHERE at < ?1 AND seq < (SELECT MAX(seq) FROM catalog_changes)",
        [before],
    )
}

impl Inside {
    /// Brings the state up to this look and says what is due.
    fn step(
        &mut self,
        now: u64,
        look: &Look,
        kept: Option<Kept>,
        is_other_profile: bool,
        reader: &Value,
        is_live: bool,
    ) -> Step {
        let last = self.last.replace(look.clone());
        let was = std::mem::replace(&mut self.kept, kept);
        let Some(newest) = look.newest else {
            // No log: nothing can be kept, so nothing is built.
            return Step::Nothing;
        };
        let version = self.kept.as_ref().map(|kept| kept.version);
        match last.filter(|last| last.newest.is_some()) {
            None => {
                let building = self.state.building;
                self.state = State::default();
                self.state.begin(now, version, is_other_profile);
                self.state.building = building;
                self.watch.begun = now;
            }
            Some(last) => {
                if last.profile != look.profile {
                    self.state.ask(PROFILE);
                }
                self.state.seen(now, newest);
                match version {
                    Some(version) if !is_live && self.kept != was => {
                        self.node_built(now, version, newest);
                    }
                    version if !self.state.building => self.state.held = version,
                    _ => {}
                }
            }
        }
        if let Some(opened) = self.kept.as_ref().and_then(|kept| kept.opened(reader)) {
            self.state.tried(opened);
        }
        self.state.seen(now, newest);
        let step = next(&self.state, now, newest);
        match step {
            Step::Prune => self.state.prune = false,
            // Node builds it.
            Step::Build(_) if !is_live => self.state.started(now),
            _ => {}
        }
        step
    }

    /// Shadow: Node has made a file. Was it due?
    fn node_built(&mut self, now: u64, version: i64, newest: i64) {
        self.watch.builds += 1;
        let due = self.state.building
            || now.saturating_sub(self.watch.begun) < GRACE_MS
            || matches!(next(&self.state, now + EARLY_MS, newest), Step::Build(_));
        if !due {
            let ago = |at: Option<u64>| at.map(|at| now.saturating_sub(at) / 1000);
            let detail = json!({
                "version": version, "log": newest, "changes_wait_s": ago(self.state.pending),
                "last_build_s": ago(self.state.last_build),
            });
            self.watch.say("build_not_due", 0, detail);
        }
        self.state.built(now, version);
        self.state.prune = false;
    }

    /// Shadow: everything else beside Node's.
    fn watch_node(&mut self, now: u64, look: &Look, node: Option<&Stamped>, took_us: u64) {
        let watch = &mut self.watch;
        watch.looks += 1;
        watch.slowest_us = watch.slowest_us.max(took_us);
        // Without a log Node's catalog is off, or it has not started it yet.
        let is_wrong = look.newest.is_some() && !self.wrong.is_empty();
        let differs = is_wrong.then(|| json!({ "triggers": self.wrong }));
        watch.check(now, "triggers", LATE_MS, differs);
        let started = self.state.last_try.filter(|_| self.state.building);
        let limit = BUILD_LIMIT.as_millis() as u64 + QUIET_MS;
        let missing = started.is_some_and(|at| now.saturating_sub(at) >= limit);
        let version = self.kept.as_ref().map(|kept| kept.version);
        let differs = missing.then(|| json!({ "log": look.newest, "file": version }));
        watch.check(now, "build_missing", 0, differs);
        if let Some(node) = node {
            watch.compare(now, look, self.counted.parts().as_ref(), node);
        }
        watch.sum_up(now);
    }
}

/// The file the program reported on its last line, when it is the one that lies there.
fn reported(said: &str, folder: &Path) -> Result<Kept, String> {
    let line = said.trim().lines().last().unwrap_or("");
    let said: Value = serde_json::from_str(line).map_err(|_| "the build said nothing")?;
    if let Some(error) = said["error"].as_str() {
        return Err(error.to_string());
    }
    let version = said["version"]
        .as_i64()
        .ok_or("the build named no version")?;
    let path = folder.join(format!("snapshot-{version}.bin"));
    let kept = read_header(&path)?;
    if kept.version != version || said["checksum"].as_str() != Some(&kept.checksum) {
        let _ = std::fs::remove_file(path);
        return Err("the file is not the one the program reported".into());
    }
    Ok(kept)
}

/// What a killed build left behind; a newer one may belong to a build that runs.
fn remove_old_temps(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .is_some_and(|n| n.starts_with("snapshot-") && n.ends_with(".tmp"));
        let is_old = || {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some(modified.elapsed().ok()? > BUILD_LIMIT)
        };
        if ours && is_old() == Some(true) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|_| Err("it broke off".into()))
}

/// `Setup::program` for real: this program as `catalog-build`, without our secrets in its
/// environment. Its input stays open while it runs; when that closes, it ends by itself.
pub fn build_program() -> Program {
    Box::new(|line| Box::pin(run_program(line)))
}

async fn run_program(line: String) -> Result<String, String> {
    const KEPT: [&str; 6] = ["PATH", "SystemRoot", "windir", "TMPDIR", "TMP", "TEMP"];
    let said = |e: std::io::Error| e.to_string();
    let program = std::env::current_exe().map_err(said)?;
    let kept = KEPT
        .iter()
        .filter_map(|name| Some((*name, std::env::var_os(name)?)));
    let mut child = tokio::process::Command::new(program)
        .arg("catalog-build")
        .env_clear()
        .envs(kept)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(said)?;
    let mut input = child.stdin.take().ok_or("no way to talk to the build")?;
    let output = child.stdout.take().ok_or("no way to hear the build")?;
    let work = async {
        input.write_all(format!("{line}\n").as_bytes()).await?;
        input.flush().await?;
        let mut text = String::new();
        output.take(1 << 20).read_to_string(&mut text).await?;
        child.wait().await?;
        Ok::<_, std::io::Error>(text)
    };
    match tokio::time::timeout(BUILD_LIMIT, work).await {
        Ok(done) => done.map_err(said),
        Err(_) => Err(format!("timed out after {} s", BUILD_LIMIT.as_secs())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::AtomicU64;

    fn recorded() -> Value {
        serde_json::from_str(include_str!("../../../tests/cases/catalog-keeper.json")).unwrap()
    }

    /// Base64 as Node's Buffer writes it.
    fn unbase64(text: &str) -> Vec<u8> {
        let digit = |c: u8| match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            _ => 63,
        };
        let text = text.trim_end_matches('=').as_bytes();
        let mut out = Vec::new();
        for four in text.chunks(4) {
            let bits = four
                .iter()
                .enumerate()
                .fold(0, |bits, (i, c)| bits | (digit(*c) << (18 - 6 * i)));
            out.extend_from_slice(&bits.to_be_bytes()[1..four.len()]);
        }
        out
    }

    /// The build program, here in this process.
    fn built_here(line: &str) -> Result<String, String> {
        let input = crate::catalog_build::Input::read(line)?;
        let built = crate::catalog_build::build(&input, &mut |_, _| ())?;
        Ok(json!({ "version": built.version, "checksum": built.checksum }).to_string())
    }

    /// A database of its own, a clock, Node's stamp and the log lines.
    struct World {
        dir: PathBuf,
        conn: Connection,
        clock: Arc<AtomicU64>,
        node: Arc<Mutex<Option<Stamped>>>,
        reader: Arc<Mutex<Value>>,
        lines: Arc<Mutex<Vec<Value>>>,
        fails: Arc<AtomicU64>,
        keeper: Keeper,
    }

    impl World {
        fn new(name: &str, mode: Mode) -> World {
            let dir = crate::db::test_folder()
                .join(format!("pc-catalog-keeper-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("catalog")).unwrap();
            let database = dir.join("database.db");
            let conn = crate::db::for_tests(&database);
            let report = crate::schema::prepare(&conn);
            assert!(report.failures.is_empty(), "{:?}", report.failures);
            conn.execute_batch(
                "PRAGMA foreign_keys=ON;
                 INSERT INTO config_profiles (id, name, isActive, createdAt, updatedAt) VALUES (1, 'One', 1, '', ''), (2, 'Two', 0, '', '');
                 INSERT INTO genres (id, title, number, type, profileId, createdAt, updatedAt) VALUES ('1_movie_10', 'Plays', 1, 'movie', 1, '', '');",
            )
            .unwrap();
            let clock = Arc::new(AtomicU64::new(0));
            let node: Arc<Mutex<Option<Stamped>>> = Arc::default();
            let reader = Arc::new(Mutex::new(Value::Null));
            let lines: Arc<Mutex<Vec<Value>>> = Arc::default();
            let fails = Arc::new(AtomicU64::new(0));
            let keeper = {
                let (clock, node, reader) = (clock.clone(), node.clone(), reader.clone());
                let (lines, fails) = (lines.clone(), fails.clone());
                Keeper::new(Setup {
                    database,
                    mode,
                    node: Box::new(move || node.lock().unwrap().clone()),
                    reader: Box::new(move || reader.lock().unwrap().clone()),
                    program: Box::new(move |line| {
                        let fails = fails.load(Ordering::Relaxed) > 0;
                        Box::pin(async move {
                            if fails {
                                return Err("made to fail".to_string());
                            }
                            built_here(&line)
                        })
                    }),
                    log: Box::new(move |line| lines.lock().unwrap().push(line)),
                    clock: Box::new(move || clock.load(Ordering::Relaxed)),
                })
            };
            World {
                dir,
                conn,
                clock,
                node,
                reader,
                lines,
                fails,
                keeper,
            }
        }

        fn run(&self, sql: &str) {
            self.conn
                .execute_batch(sql)
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }

        fn title(&self, n: u32) {
            self.run(&format!(
                "INSERT INTO content_meta (id, type, name, createdAt, updatedAt) VALUES ('movie_{n}', 'movie', 'Invented {n}', '', '')"
            ));
        }

        fn newest(&self) -> i64 {
            number(
                &self.conn,
                "SELECT IFNULL(MAX(seq), 0) FROM catalog_changes",
            )
            .unwrap()
        }

        /// Node's stamp: this log position and count of inputs.
        fn stamp(&self, seq: i64, inputs: u64, answers: u64) {
            *self.node.lock().unwrap() = Some(Stamped {
                version: Some(format!("node.{seq}.0.{inputs}.1")),
                answers,
            });
        }

        /// A file built as Node would have.
        fn node_builds(&self) {
            let folder = self.dir.join("catalog");
            let line = json!({
                "input": {
                    "dbPath": self.dir.join("database.db"), "copyColumns": copy_columns(),
                    "genres": { "movie": ["10"], "series": [] },
                },
                "dir": folder, "tmpName": "snapshot-node.tmp",
            });
            let said = built_here(&line.to_string()).unwrap();
            let kept = reported(&said, &folder).unwrap();
            for (_, path) in snapshot_files(&folder) {
                if path != kept.path {
                    std::fs::remove_file(path).unwrap();
                }
            }
        }

        /// Looks every 5 s for this long; the steps that were not nothing, with their second.
        async fn pass(&self, seconds: u64) -> Vec<(u64, Step)> {
            let mut steps = Vec::new();
            for _ in 0..seconds / 5 {
                let now = self.clock.fetch_add(5000, Ordering::Relaxed) + 5000;
                let step = self.keeper.look().await;
                if step != Step::Nothing {
                    steps.push((now / 1000, step));
                }
            }
            steps
        }

        /// What was logged since the last call: event and `what`.
        fn said(&self) -> Vec<String> {
            let lines = std::mem::take(&mut *self.lines.lock().unwrap());
            lines
                .iter()
                .map(|line| {
                    let event = line["event"].as_str().unwrap();
                    match line["what"].as_str() {
                        Some(what) => format!("{event} {what}"),
                        None => event.to_string(),
                    }
                })
                .collect()
        }

        fn end(self) {
            let dir = self.dir.clone();
            drop(self);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn asks_for_the_columns_node_asks_for() {
        assert_eq!(Value::from(copy_columns()), recorded()["copyColumns"]);
    }

    /// An hour of Node's polls: every build at the same second and for the same reason.
    #[test]
    fn builds_when_node_builds() {
        let data = recorded();
        let line = &data["timeline"];
        let want = line["builds"].as_array().unwrap();
        let of = |v: &Value, key: &str| v[key].as_i64().unwrap();
        let mut state = State::default();
        let mut running: Option<&Value> = None;
        let mut got: Vec<(i64, &str)> = Vec::new();
        state.begin(0, None, false);
        // Longer than recorded: after two failures Node builds in ways Rust does not have.
        for t in (0..=4300).step_by(5) {
            let now = t as u64 * 1000;
            for event in line["events"].as_array().unwrap() {
                if of(event, "at") == t {
                    match event["reader"].as_bool() {
                        Some(opened) => state.tried(opened),
                        None => state.ask(PROFILE),
                    }
                }
            }
            let log = line["log"].as_array().unwrap();
            let newest = log.iter().rfind(|e| e[0].as_i64().unwrap() <= t).unwrap()[1]
                .as_i64()
                .unwrap();
            if let Some(build) = running.filter(|build| of(build, "ends") == t) {
                running = None;
                if build["ok"] == true {
                    state.built(now, of(build, "version"));
                } else {
                    state.failed();
                }
            }
            state.seen(now, newest);
            if next(&state, now, newest) == Step::Prune {
                state.prune = false;
            }
            if let Step::Build(why) = next(&state, now, newest) {
                running = want.get(got.len());
                got.push((t, why));
                state.started(now);
            }
        }
        let recorded: Vec<(i64, &str)> = want
            .iter()
            .map(|b| (of(b, "at"), b["why"].as_str().unwrap()))
            .collect();
        assert_eq!(got[..recorded.len()], recorded);
        // Failed at 3560 and 3630: ten minutes after the last try, then.
        assert_eq!(got[recorded.len()..], [(4230, CHANGES)]);
    }

    #[test]
    fn what_changed_during_the_first_build_waits_as_any_change() {
        let mut state = State::default();
        state.begin(0, None, false);
        assert_eq!(next(&state, 0, 4), Step::Build(START));
        state.started(0);
        state.built(9000, 4);
        state.seen(10_000, 6);
        state.prune = false;
        assert_eq!(next(&state, 10_000, 6), Step::Nothing);
        assert_eq!(next(&state, 608_000, 6), Step::Nothing);
        assert_eq!(next(&state, 609_000, 6), Step::Build(CHANGES));
    }

    #[test]
    fn a_stale_file_at_the_start_is_built_again_after_ten_minutes() {
        let mut state = State::default();
        state.begin(5000, Some(4), false);
        for now in (5000..605_000).step_by(5000) {
            // More changes put it off no further.
            let newest = 5 + now as i64 / 5000;
            state.seen(now, newest);
            assert_eq!(next(&state, now, newest), Step::Nothing, "{now}");
        }
        assert_eq!(next(&state, 605_000, 200), Step::Build(CHANGES));
        // Of another profile: at once, though the log has not moved.
        let mut state = State::default();
        state.begin(5000, Some(4), true);
        assert_eq!(next(&state, 5000, 4), Step::Build(PROFILE));
    }

    /// The same table as test/catalog-worth.test.ts.
    #[test]
    fn a_real_share_of_the_file_is_worth_a_new_one() {
        let none = Waiting::default();
        let worth = |w: Waiting| is_worth_a_file(&w, 1000, 4000);
        assert!(!worth(none));
        assert!(!worth(Waiting {
            list_bytes: 1_999_999,
            ..none
        }));
        assert!(worth(Waiting {
            list_bytes: 2_000_000,
            ..none
        }));
        assert!(worth(Waiting {
            categories: 1,
            ..none
        }));
        assert!(!worth(Waiting {
            people: 199,
            ..none
        }));
        assert!(worth(Waiting {
            people: 200,
            ..none
        }));
        assert!(!worth(Waiting {
            credits: 49,
            ..none
        }));
        assert!(worth(Waiting {
            credits: 50,
            ..none
        }));
        assert!(!worth(Waiting {
            titles: 249,
            ..none
        }));
        assert!(worth(Waiting {
            titles: 250,
            ..none
        }));
        // An empty file: anything it could hold.
        assert!(!is_worth_a_file(&none, 0, 0));
        assert!(is_worth_a_file(&Waiting { people: 1, ..none }, 0, 0));
    }

    #[tokio::test]
    async fn a_small_change_waits_until_the_file_is_old() {
        let world = World::new("small", Mode::Live);
        world.keeper.look().await;
        for n in 1..=20 {
            world.title(n);
        }
        world.keeper.build(START).await.unwrap();
        assert_eq!(world.keeper.look().await, Step::Prune);
        world.run("UPDATE content_meta SET rating = 7 WHERE id = 'movie_1'");
        assert_eq!(world.pass(7200).await, []);
        assert!(world.keeper.version().is_some());
        // More of them, until they are a real share.
        world.run("UPDATE content_meta SET rating = 8 WHERE rowid <= 5");
        assert_eq!(world.pass(120).await.len(), 24, "due at every look");
        world.keeper.build(CHANGES).await.unwrap();
        assert_eq!(world.keeper.look().await, Step::Prune);

        world.run("UPDATE content_meta SET rating = 9 WHERE id = 'movie_1'");
        assert_eq!(world.pass(1200).await, []);
        let old = crate::time::now_ms() - FILE_AGE_MS;
        world.keeper.inside().kept.as_mut().unwrap().built_at = crate::time::iso(old);
        assert_eq!(world.pass(5).await.len(), 1);
        world.end();
    }

    /// A build for the other profile that failed is still due, though the log has not moved.
    #[test]
    fn a_failed_build_stays_due() {
        let mut state = State::default();
        state.begin(0, Some(4), false);
        state.ask(PROFILE);
        state.started(1_000_000);
        state.failed();
        state.seen(1_005_000, 4);
        assert_eq!(next(&state, 1_060_000, 4), Step::Nothing);
        assert_eq!(next(&state, 1_065_000, 4), Step::Build(CHANGES));
    }

    /// The files Node was started with: the same one served, a build for the same reason.
    #[tokio::test]
    async fn starts_as_node_starts() {
        let data = recorded();
        for (n, case) in data["starts"].as_array().unwrap().iter().enumerate() {
            let name = case["name"].as_str().unwrap();
            let world = World::new(&format!("start-{n}"), Mode::Live);
            let mut conn = crate::db::open(&world.dir.join("database.db")).unwrap();
            install_triggers(&mut conn, true).unwrap();
            for title in 1..=case["newest"].as_u64().unwrap() {
                world.title(title as u32);
            }
            let at = case["profileAt"].as_str().unwrap();
            world.run(&format!(
                "UPDATE config_profiles SET updatedAt = '{at}' WHERE isActive = 1"
            ));
            for (file, bytes) in case["files"].as_object().unwrap() {
                let bytes = unbase64(bytes.as_str().unwrap());
                std::fs::write(world.dir.join("catalog").join(file), bytes).unwrap();
            }
            let step = world.keeper.look().await;
            let build = match step {
                Step::Build(why) => Some(why),
                _ => None,
            };
            assert_eq!(build, case["build"].as_str(), "{name}");
            let kept = world.keeper.inside().kept.as_ref().map(|k| k.version);
            assert_eq!(kept, case["kept"].as_i64(), "{name}");
            assert_eq!(world.keeper.version().is_some(), kept.is_some(), "{name}");
            if let Some(why) = build {
                world.keeper.build(why).await.unwrap();
                assert_eq!(world.keeper.look().await, Step::Prune, "{name}");
                assert!(world.keeper.version().is_some(), "{name}");
                let left = snapshot_files(&world.dir.join("catalog"));
                assert_eq!(left.len(), 1, "{name}");
                assert_eq!(left[0].0, world.newest(), "{name}");
            }
            drop(conn);
            world.end();
        }
    }

    /// Every kind of write, as Node logged it: the version moves when Node's does, once, and no
    /// version comes twice.
    #[tokio::test]
    async fn every_write_moves_the_version_once() {
        let data = recorded();
        let world = World::new("writes", Mode::Live);
        assert_eq!(world.keeper.look().await, Step::Build(START));
        world.keeper.build(START).await.unwrap();
        world.keeper.look().await;
        let mut before = world.keeper.version().unwrap();
        let mut seen = HashSet::from([before.clone()]);
        let steps = data["writes"]["steps"].as_array().unwrap();
        assert!(steps.len() > 30);
        for step in steps {
            let name = step["name"].as_str().unwrap();
            for sql in step["sql"].as_array().unwrap() {
                world.run(sql.as_str().unwrap());
            }
            let what = match step["note"].as_str() {
                None => None,
                Some("override") => Some(Input::Override),
                Some("setting") => Some(Input::Setting),
                Some("media_info") => Some(Input::MediaInfo),
                Some("titles_cleared") => Some(Input::TitlesCleared),
                Some("profile_1") => Some(Input::Profile(1)),
                Some("profile_2") => Some(Input::Profile(2)),
                Some(other) => panic!("{other}"),
            };
            if let Some(what) = what {
                world.keeper.note(what);
            }
            world.keeper.look().await;
            let version = world.keeper.version().unwrap();
            let parts = Parts::read(&version).unwrap();
            assert_eq!(Some(parts.seq), step["seq"].as_i64(), "{name}");
            assert_eq!(Some(parts.profile), step["profile"].as_i64(), "{name}");
            assert_eq!(version != before, step["moved"] == true, "{name}");
            assert_eq!(seen.insert(version.clone()), version != before, "{name}");
            world.keeper.look().await;
            assert_eq!(world.keeper.version().unwrap(), version, "{name}: once");
            before = version;
            let mut log = world
                .conn
                .prepare("SELECT seq, tbl, key FROM catalog_changes ORDER BY seq")
                .unwrap();
            let log: Vec<Value> = log
                .query_map([], |r| {
                    let (seq, tbl, key): (i64, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
                    Ok(json!([seq, tbl, key]))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(Value::from(log), step["log"], "{name}");
        }
        world.end();
    }

    /// Nobody told of these: the look finds them.
    #[tokio::test]
    async fn what_nobody_told_moves_the_version_too() {
        let world = World::new("untold", Mode::Live);
        world.keeper.look().await;
        world.keeper.build(START).await.unwrap();
        world.keeper.look().await;
        let mut seen = HashSet::from([world.keeper.version().unwrap()]);
        for sql in [
            "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:a', '1', '', '2026')",
            "UPDATE system_config SET updatedAt = '2027' WHERE key = 'setting:a'",
            "DELETE FROM system_config",
            "UPDATE config_profiles SET isActive = (id = 2)",
            "UPDATE config_profiles SET isActive = (id = 1)",
            "DROP TRIGGER trg_catalog_people_insert",
        ] {
            world.run(sql);
            world.keeper.look().await;
            world.keeper.look().await;
            assert!(seen.insert(world.keeper.version().unwrap()), "{sql}");
        }
        assert!(
            wrong_triggers(&world.conn).unwrap().is_empty(),
            "made again"
        );
        // The log's table gone: made again, and the version moves though the log is empty.
        world.run("DROP TABLE catalog_changes");
        world.keeper.look().await;
        world.keeper.look().await;
        assert!(seen.insert(world.keeper.version().unwrap()));
        world.end();
    }

    #[tokio::test]
    async fn the_version_moves_during_a_build_and_categories_are_compared_after_it() {
        let world = World::new("during", Mode::Live);
        world.keeper.look().await;
        world.keeper.build(START).await.unwrap();
        world.keeper.look().await;
        world.keeper.inside().state.started(0);
        let before = world.keeper.version();
        world.title(1);
        assert_eq!(world.keeper.look().await, Step::Nothing);
        assert_ne!(world.keeper.version(), before);
        assert!(world.keeper.build(CHANGES).await.is_err(), "one at a time");
        world.keeper.inside().state.building = false;

        let one = categories(&world.conn).unwrap();
        assert_eq!(
            (one.profile, &one.movies[..]),
            (Some(1), &["10".into()][..])
        );
        world.run("UPDATE config_profiles SET isActive = (id = 2)");
        assert_ne!(categories(&world.conn).unwrap(), one);
        world.end();
    }

    #[tokio::test]
    async fn a_failed_build_keeps_the_old_file_and_a_file_that_goes_takes_the_version() {
        let world = World::new("failed", Mode::Live);
        world.keeper.look().await;
        world.keeper.build(START).await.unwrap();
        world.keeper.look().await;
        world.fails.store(1, Ordering::Relaxed);
        assert!(world.keeper.build(CHANGES).await.is_err());
        world.keeper.look().await;
        assert!(world.keeper.version().is_some());
        let files = snapshot_files(&world.dir.join("catalog"));
        assert_eq!(files.len(), 1);
        std::fs::write(&files[0].1, "not one").unwrap();
        world.keeper.look().await;
        assert_eq!(world.keeper.version(), None);
        assert!(world.said().contains(&"keeper_file_unusable".to_string()));
        world.fails.store(0, Ordering::Relaxed);
        assert_eq!(
            world.pass(700).await.first().map(|(_, step)| *step),
            Some(Step::Build(CHANGES))
        );
        world.end();
    }

    #[tokio::test]
    async fn a_routine_build_waits_its_turn_and_is_left_out_when_another_came() {
        let world = World::new("turn", Mode::Live);
        world.keeper.look().await;
        world.keeper.build(START).await.unwrap();
        world.title(1);
        let version = || world.keeper.inside().kept.as_ref().map(|k| k.version);
        let before = version();
        // A version for the answers is there all the time.
        let viewer = async { assert!(world.keeper.look().await != Step::Build(START)) };
        let built = heavy_turn::waits_its_turn(
            world.keeper.build_in_turn(),
            || version() != before,
            viewer,
        );
        built.await.unwrap();

        world.title(2);
        world.clock.fetch_add(5000, Ordering::Relaxed);
        let other = heavy_turn::beside("another");
        let late = world.keeper.build_in_turn();
        let at_once = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            world.keeper.build(PROFILE).await.unwrap();
            world.title(3);
            drop(other);
            version()
        };
        let (late, made) = tokio::join!(late, at_once);
        late.unwrap();
        assert_eq!(version(), made, "nothing built a second time");
        world.end();
    }

    #[tokio::test]
    async fn a_file_the_reader_refuses_is_built_again_once() {
        let world = World::new("refused", Mode::Live);
        world.keeper.look().await;
        world.keeper.build(START).await.unwrap();
        world.keeper.look().await;
        let refuse = || {
            let kept = world.keeper.inside().kept.clone().unwrap();
            *world.reader.lock().unwrap() = json!({
                "file": kept.path.file_name().unwrap().to_str(), "bytes": kept.bytes,
                "modifiedMs": kept.modified_ms(), "ok": false,
            });
        };
        refuse();
        assert_eq!(world.keeper.look().await, Step::Build(UNUSABLE));
        world.keeper.build(UNUSABLE).await.unwrap();
        refuse();
        assert_eq!(world.keeper.look().await, Step::Prune);
        assert_eq!(world.keeper.look().await, Step::Nothing);
        world.end();
    }

    #[tokio::test]
    async fn the_clean_up_keeps_the_logs_position() {
        let world = World::new("prune", Mode::Live);
        world.keeper.look().await;
        world.title(1);
        world.title(2);
        assert_eq!(prune_log(&world.conn, u64::MAX).unwrap(), 1);
        assert_eq!(world.newest(), 2);
        world.end();
    }

    /// A shadow with Node beside it, both at the same version, and the start's grace over.
    async fn beside_node(name: &str) -> World {
        let world = World::new(name, Mode::Shadow);
        let mut conn = crate::db::open(&world.dir.join("database.db")).unwrap();
        install_triggers(&mut conn, true).unwrap();
        world.title(1);
        world.node_builds();
        world.stamp(1, 0, 7);
        assert!(world.pass(200).await.is_empty());
        assert_eq!(world.said(), [""; 0]);
        world
    }

    #[tokio::test]
    async fn the_shadow_says_nothing_while_node_does_the_same() {
        let world = beside_node("same").await;
        world.title(2);
        world.stamp(2, 0, 7);
        // Ten minutes after the start's file; Node builds then.
        let steps = world.pass(500).await;
        assert_eq!(steps, [(605, Step::Build(CHANGES))]);
        world.node_builds();
        world.pass(3600).await;
        assert_eq!(world.said(), ["keeper_looked"]);
        world.end();
    }

    #[tokio::test]
    async fn the_shadow_writes_nothing() {
        let world = beside_node("reads").await;
        world.title(2);
        world.run("DROP TRIGGER trg_catalog_people_insert");
        let state = |world: &World| {
            let files = snapshot_files(&world.dir.join("catalog"));
            let written = number(&world.conn, "PRAGMA data_version").unwrap();
            (files, written, wrong_triggers(&world.conn).unwrap())
        };
        let before = state(&world);
        world.pass(1500).await;
        assert!(world.keeper.build(CHANGES).await.is_err());
        assert_eq!(state(&world), before);
        world.end();
    }

    #[tokio::test]
    async fn the_shadow_says_where_node_differs() {
        let world = beside_node("differs").await;
        // A change Node does not see.
        world.title(2);
        world.pass(120).await;
        assert_eq!(world.said(), [""; 0]);
        world.pass(10).await;
        assert_eq!(world.said(), ["keeper_differs seq_behind"]);
        world.pass(60).await;
        world.stamp(2, 0, 7);
        world.pass(5).await;
        assert_eq!(world.said(), ["keeper_agrees_again seq_behind"]);

        // A setting it does not count.
        world.run("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:a', '1', '', '2026')");
        world.pass(40).await;
        assert_eq!(world.said(), ["keeper_differs setting_not_counted"]);
        world.stamp(2, 1, 7);
        world.pass(5).await;
        assert_eq!(world.said(), ["keeper_agrees_again setting_not_counted"]);

        // A trigger that is gone.
        world.run("DROP TRIGGER trg_catalog_people_insert");
        world.pass(40).await;
        assert_eq!(world.said(), ["keeper_differs triggers"]);
        world.end();
    }

    #[tokio::test]
    async fn the_shadow_says_when_answers_changed_under_one_version() {
        let world = beside_node("answers").await;
        world.stamp(1, 0, 8);
        world.pass(600).await;
        assert_eq!(world.said(), [""; 0]);
        world.pass(10).await;
        assert_eq!(world.said(), ["keeper_differs answers_not_counted"]);
        // Together with the version it is as it should be.
        world.stamp(1, 1, 9);
        world.pass(700).await;
        assert_eq!(world.said(), ["keeper_agrees_again answers_not_counted"]);
        world.end();
    }

    #[tokio::test]
    async fn the_shadow_says_when_builds_differ() {
        let world = beside_node("builds").await;
        world.node_builds();
        world.pass(5).await;
        assert_eq!(world.said(), ["keeper_differs build_not_due"]);
        world.title(2);
        world.stamp(2, 0, 7);
        let steps = world.pass(620).await;
        assert_eq!(steps.len(), 1, "due once");
        world.pass(670).await;
        assert_eq!(world.said(), ["keeper_differs build_missing"]);
        world.node_builds();
        world.pass(5).await;
        assert_eq!(world.said(), ["keeper_agrees_again build_missing"]);
        world.end();
    }
}
