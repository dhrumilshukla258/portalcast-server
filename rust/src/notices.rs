//! Looks at what may need the owner (owner_notices.rs says what that is, and in which words), keeps it for Admin's
//! overview, and mails it once. On whenever the front door runs, whoever answers Admin's pages: the overview here has it
//! (admin_desk.rs), and Node's asks for it (`GET /notices`). Nobody else decides or mails.
//!
//! - **Every ten minutes**, and at once when a picture finds its disk full or Node says something new: what the parts of
//!   the server have in memory, what is free on the disks (`df`) and the container's memory.
//! - **What only Node knows it tells** (`POST /notices/told`, src/services/ownerNotices.ts): a provider it asks itself,
//!   whether the provider is there (where it probes), keys refused to it, the jobs it runs.
//! - **Nothing goes out** but, once a day, the question for the account's end to an Xtream provider that is there, by the
//!   side that asks it (`Side::ask_standing`, or Node's `POST /__front/provider`).
//! - **A disk that is nearly full** gets its room from the pictures first: the least recently used go, as many as it
//!   takes, and no new one is kept until there is room again (`disk::PICTURES`). When that makes no room it ends, until
//!   the disk was well again. Nothing else is deleted here.
//! - **A folder on a share that hangs** costs a look a few seconds (`disk::within`), and what is on it is not known.
//! - **A letter is noted before it goes, and after**, and does not go when it cannot be noted; but for a full disk and a
//!   database that cannot be written, which are mailed once per run (`UNNOTED`). One that could not be sent is tried
//!   again after an hour. Without a mail server it waits for one.

use crate::admin_desk::Call;
use crate::jobs::Jobs;
use crate::local_time::Zone;
use crate::log::{self, Level};
use crate::portal_health::Health;
use crate::provider_side::{Now, Side};
use crate::security::Security;
use crate::settings::Settings;
use crate::storage_steps::{note, save_note};
use crate::time::now_ms;
use portalcast_admin::owner_notices::{Due, Facts, KEY, Matter, Memory, Notices, UNNOTED, matters};
use portalcast_base::backup::DAMAGED;
use portalcast_base::disk::{self, Room, Space, within};
use portalcast_base::refused_keys::is_refused;
use portalcast_provider::provider_standing::{Standing, day_at};
use rusqlite::ErrorCode;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

/// When it looks.
struct Pace {
    /// After the start: until then the provider was asked, or could have been.
    first: Duration,
    every: Duration,
    /// However often a disk is found full, or Node says something.
    at_least: Duration,
}

/// For the end-to-end tests alone: all three, in milliseconds.
const TEST_PACE: &str = "PORTALCAST_TEST_NOTICES_MS";

impl Pace {
    fn at_start() -> Pace {
        let test = std::env::var(TEST_PACE).ok().and_then(|ms| ms.parse().ok());
        if let Some(ms) = test.filter(|ms| *ms > 0) {
            let [first, every, at_least] = [Duration::from_millis(ms); 3];
            return Pace {
                first,
                every,
                at_least,
            };
        }
        Pace {
            first: Duration::from_secs(2 * 60),
            every: Duration::from_secs(10 * 60),
            at_least: Duration::from_secs(30),
        }
    }
}

const MAIL_AGAIN_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * 3_600_000;
const CONTAINER: &str = "/sys/fs/cgroup";
/// How long reading a folder may take, and removing pictures.
const FOLDER_LIMIT: Duration = Duration::from_secs(10);
const PICTURES_LIMIT: Duration = Duration::from_secs(5 * 60);

/// What Node said last. It holds keys: no Debug.
#[derive(Default)]
struct Told {
    provider: Value,
    away_since: Option<u64>,
    /// The site and the key it did not accept.
    keys: Vec<(String, String)>,
    backup: Option<String>,
    check: Option<String>,
}

#[derive(Default)]
struct State {
    notices: Notices,
    /// What is stored of them; None: it was not read yet, and nothing is written or mailed before.
    stored: Option<Value>,
    is_read_only: bool,
    /// How many programs the system had ended, and when that was last one more.
    kills: (u64, u64),
    /// No letter before.
    mail_after: u64,
    /// What was mailed in this run and could not be noted (`Matter::key`).
    unnoted: BTreeSet<String>,
    /// Pictures gave way for nothing: no more do until the disk was well again.
    is_useless: bool,
    told: Told,
}

/// A letter that may go.
struct Letter {
    due: Due,
    is_noted: bool,
}

/// Whether an error says that nothing can be written: a read-only folder may not even let the database be opened.
fn is_read_only(error: &rusqlite::Error) -> bool {
    let code = error.sqlite_error_code();
    matches!(code, Some(ErrorCode::ReadOnly | ErrorCode::CannotOpen))
}

/// Who asks the provider when its account ends.
enum Asker {
    Here,
    Node,
}

/// What the machine itself says. A test has one of its own: a kiln worker's disk or memory is not its matter.
struct Machine {
    space: fn(&Path) -> Option<Space>,
    /// The folder with the container's memory figures.
    container: PathBuf,
}

pub struct NoticesHere {
    /// None: Node asks the provider, whatever its kind.
    provider: Option<Arc<Side>>,
    /// The portal's health, where it is looked at here; else Node says it.
    health: OnceLock<Arc<Health>>,
    security: Arc<Security>,
    /// None: they are Node's.
    jobs: Option<Arc<Jobs>>,
    node: Call,
    database: PathBuf,
    zone: Zone,
    /// The data folder's disk.
    data: Room,
    machine: Machine,
    news: Notify,
    state: Mutex<State>,
}

impl NoticesHere {
    pub fn new(
        provider: Option<Arc<Side>>,
        security: Arc<Security>,
        jobs: Option<Arc<Jobs>>,
        node: Call,
        database: PathBuf,
    ) -> Arc<NoticesHere> {
        let machine = Machine {
            space: disk::space,
            container: CONTAINER.into(),
        };
        NoticesHere::on(machine, provider, security, jobs, node, database)
    }

    fn on(
        machine: Machine,
        provider: Option<Arc<Side>>,
        security: Arc<Security>,
        jobs: Option<Arc<Jobs>>,
        node: Call,
        database: PathBuf,
    ) -> Arc<NoticesHere> {
        Arc::new(NoticesHere {
            provider,
            health: OnceLock::new(),
            security,
            jobs,
            node,
            database,
            zone: Zone::here(),
            data: Room::new(),
            machine,
            news: Notify::new(),
            state: Mutex::default(),
        })
    }

    pub fn use_health(&self, health: Arc<Health>) {
        let _ = self.health.set(health);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For the overview.
    pub fn shown(&self) -> Vec<Value> {
        self.state().notices.shown()
    }

    /// `POST /notices/told`: all that Node knows now, `{provider: {isXtream, ends, status, refusals, isBlocked},
    /// awaySince, keys: [{site, key}], jobs: {backup, integrity}}`. What is left out is well, or not known.
    pub fn told(&self, message: &Value) {
        let text = |value: &Value| value.as_str().map(String::from);
        let keys = message["keys"].as_array().into_iter().flatten();
        let keys = keys.filter_map(|one| text(&one["site"]).zip(text(&one["key"])));
        let told = Told {
            provider: message["provider"].clone(),
            away_since: message["awaySince"].as_u64(),
            keys: keys.collect(),
            backup: text(&message["jobs"]["backup"]),
            check: text(&message["jobs"]["integrity"]),
        };
        self.state().told = told;
        self.news.notify_one();
    }

    pub async fn keep(self: Arc<Self>) {
        let pace = Pace::at_start();
        tokio::time::sleep(pace.first).await;
        loop {
            self.look().await;
            tokio::time::sleep(pace.at_least).await;
            tokio::select! {
                () = tokio::time::sleep(pace.every.saturating_sub(pace.at_least)) => {}
                () = disk::PICTURES.filled() => {}
                () = self.news.notified() => {}
            }
        }
    }

    async fn look(self: &Arc<Self>) {
        let me = self.clone();
        let asker = tokio::task::spawn_blocking(move || me.who_asks()).await;
        match (asker, &self.provider) {
            (Ok(Some(Asker::Here)), Some(side)) => {
                side.ask_standing().await;
            }
            // What it says comes by `told`.
            (Ok(Some(Asker::Node)), _) => {
                let asked = json!({ "op": "expiry", "args": {} });
                let _ = (self.node)("/__front/provider", asked, Duration::from_secs(60)).await;
            }
            _ => {}
        }
        let me = self.clone();
        let due = tokio::task::spawn_blocking(move || {
            me.gather();
            me.claim()
        });
        let Ok(Some(Letter { due, is_noted })) = due.await else {
            return;
        };
        let settings = self.security.settings();
        let sent = crate::mail::tell_owner(&settings, &due.subject, &due.text).await;
        let is_sent = sent == Ok(true);
        if let Err(why) = &sent {
            log::say(
                Level::Warn,
                json!({ "event": "notice_not_mailed", "why": why }),
            );
        }
        let me = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            {
                let mut state = me.state();
                if is_noted {
                    state.notices.mailed(&due.keys, is_sent);
                } else if !is_sent {
                    state.unnoted.retain(|key| !due.keys.contains(key));
                }
                if !is_sent {
                    state.mail_after = now_ms() + MAIL_AGAIN_MS;
                }
            }
            me.store();
        })
        .await;
    }

    /// The letter that is due, noted as under way. None: there is none, nobody could get it, or it could not be noted.
    fn claim(&self) -> Option<Letter> {
        if !crate::mail::has_owner(&self.security.settings()) {
            return None;
        }
        let now = now_ms();
        let due = {
            let mut state = self.state();
            if now < state.mail_after {
                return None;
            }
            let is_new = |matter: &Matter| !state.unnoted.contains(&matter.key);
            let due = state.notices.letter_of(now, is_new)?;
            state.notices.sending(&due.keys, now);
            due
        };
        if self.store() {
            return Some(Letter {
                due,
                is_noted: true,
            });
        }
        let mut state = self.state();
        state.notices.mailed(&due.keys, false);
        let is_urgent =
            |matter: &Matter| UNNOTED.contains(&matter.id) && !state.unnoted.contains(&matter.key);
        let due = state.notices.letter_of(now, is_urgent)?;
        state.unnoted.extend(due.keys.iter().cloned());
        Some(Letter {
            due,
            is_noted: false,
        })
    }

    /// Whether Node asks the provider of the active profile.
    fn is_nodes(&self) -> bool {
        let side = self.provider.as_ref();
        side.is_none_or(|side| side.now() == Now::Node)
    }

    /// Reads what was stored, the first time, and says who is to ask for the account's end now, if anybody.
    fn who_asks(&self) -> Option<Asker> {
        // No lock is held while the database is waited for: the overview takes it.
        if self.state().stored.is_none() {
            let read = crate::db::open(&self.database).and_then(|c| note(&c, KEY));
            let mut state = self.state();
            match read {
                Ok(stored) => {
                    state.notices = Notices::read(&stored);
                    state.stored = Some(stored);
                }
                Err(error) => {
                    state.is_read_only = is_read_only(&error);
                    let error = error.to_string();
                    log::say(
                        Level::Warn,
                        json!({ "event": "notices_not_read", "error": error }),
                    );
                    return None;
                }
            }
        }
        let is_here = |side: &Arc<Side>| side.now() == Now::Xtream && !side.is_away();
        let mut state = self.state();
        let asker = if self.is_nodes() {
            let is_there = state.told.away_since.is_none();
            (state.told.provider["isXtream"] == true && is_there).then_some(Asker::Node)
        } else {
            let is_there = self.provider.as_ref().is_some_and(is_here);
            is_there.then_some(Asker::Here)
        };
        asker.filter(|_| state.notices.may_ask(now_ms()))
    }

    /// Takes in how things are now.
    fn gather(&self) {
        let settings = self.security.settings();
        let (full, is_useless) = self.disks(&settings);
        let memory = Memory::read(&self.machine.container);
        let failed = self.failed_jobs();
        let is_nodes = self.is_nodes();
        let side = self.provider.as_ref().filter(|_| !is_nodes);
        let profile = match side {
            Some(side) => side.asked().map(|asked| asked.id),
            None => {
                let c = crate::db::open(&self.database).ok();
                c.and_then(|c| crate::db::active_profile(&c)).flatten()
            }
        };
        let shown = self.health.get().map(|health| health.shown());
        let away_here = shown.map(|shown| (!shown.online).then_some(shown.since));
        let now = now_ms();

        let mut state = self.state();
        let (backup, check) =
            failed.unwrap_or_else(|| (state.told.backup.clone(), state.told.check.clone()));
        let is_damaged = [&backup, &check]
            .iter()
            .any(|why| why.as_deref().is_some_and(|why| why.starts_with(DAMAGED)));
        let last_backup = if is_damaged {
            drop(state);
            let folder = crate::jobs::backup_folder(&self.database, settings.text("backupFolder"));
            let newest = within("the backup folder", FOLDER_LIMIT, move || {
                crate::backup::newest_day(&folder)
            });
            state = self.state();
            newest.flatten()
        } else {
            None
        };
        let standing = match side {
            Some(side) => side.standing(),
            None => Standing::told(&state.told.provider),
        };
        let ends = standing.ends.map(|end| end.map(|end| end.day(&self.zone)));
        if memory.kills > state.kills.0 {
            state.kills = (memory.kills, now);
        }
        let is_recent = memory.kills > 0 && now.saturating_sub(state.kills.1) < DAY_MS;
        let facts = Facts {
            today: day_at(now, &self.zone),
            ends: state.notices.end_of(profile, ends),
            refused: standing.refused,
            is_nobody: side.is_some_and(|side| side.now() == Now::Nobody),
            away_since: away_here.unwrap_or(state.told.away_since),
            keys: refused_keys(&settings, &state.told.keys),
            full,
            is_useless,
            is_read_only: state.is_read_only,
            backup,
            check,
            last_backup,
            memory: Memory {
                kills: if is_recent { memory.kills } else { 0 },
                ..memory
            },
        };
        state.notices.take(matters(&facts, now), now);
        drop(state);
        self.store();
    }

    /// Writes what is not stored yet, and says whether all of it is. What cannot be written is tried again with the next
    /// look.
    fn store(&self) -> bool {
        let new = {
            let state = self.state();
            let new = state.notices.json();
            // While nothing can be written each look tries, to see when that is over.
            let is_new = |stored: &Value| *stored != new || state.is_read_only;
            let Some(stored) = &state.stored else {
                return false;
            };
            if !is_new(stored) {
                return true;
            }
            new
        };
        let written =
            crate::db::open(&self.database).and_then(|c| save_note(&c, KEY, &new, now_ms()));
        let mut state = self.state();
        let error = written.err();
        state.is_read_only = error.as_ref().is_some_and(is_read_only);
        let Some(error) = error else {
            state.stored = Some(new);
            return true;
        };
        let error = error.to_string();
        log::say(
            Level::Warn,
            json!({ "event": "notices_not_stored", "error": error }),
        );
        false
    }

    /// Why the last backup failed, and the last check of the data.
    fn failed_jobs(&self) -> Option<(Option<String>, Option<String>)> {
        let (_, list) = self
            .jobs
            .as_ref()?
            .answer_now("GET", "/jobs/list", &Value::Null)?;
        let error = |name: &str| {
            let jobs = list["items"].as_array()?;
            let job = jobs.iter().find(|job| job["name"] == name)?;
            job["lastError"].as_str().map(String::from)
        };
        Some((error("backup"), error("integrity")))
    }

    /// The disks that are nearly full, after the pictures gave way, and whether that made no room.
    fn disks(&self, settings: &Settings) -> (Vec<(&'static str, Space)>, bool) {
        let look = self.machine.space;
        let data = self.database.parent().unwrap_or(Path::new("."));
        let pictures = settings.text("imageCacheFolder");
        let pictures = portalcast_media::image_cache::folder(pictures, &self.database);
        // Not made yet: it will be in the data folder, or it is a share that is away.
        let mut space = look(&pictures).or_else(|| look(data));
        if let (true, Some(low)) = (disk::PICTURES.looked(space), space) {
            if !self.state().is_useless {
                self.make_room(&pictures, low);
                space = look(&pictures).or(space);
                disk::PICTURES.looked(space);
            }
        } else {
            self.state().is_useless = false;
        }
        let of_data = look(data);
        let mut full = Vec::new();
        if let (true, Some(space)) = (self.data.looked(of_data), of_data) {
            full.push(("the data folder", space));
        }
        // One disk is one matter.
        let is_other = disk::PICTURES.is_low()
            && is_other_disk(
                (space, || device_of(&pictures)),
                (of_data, || device_of(data)),
            );
        if let (true, Some(space)) = (is_other, space) {
            full.push(("the pictures", space));
        }
        (full, self.state().is_useless)
    }

    /// The least recently used pictures go. When that makes no room it is said once, and is not tried again.
    fn make_room(&self, pictures: &Path, low: Space) {
        let folder = pictures.to_path_buf();
        let gave = within("the pictures", PICTURES_LIMIT, move || {
            crate::cleanup::give_way(&folder, low.enough(), &|| disk::free_bytes(&folder))
        });
        let gave = gave.unwrap_or_default();
        self.state().is_useless = gave.is_useless;
        if gave.removed > 0 {
            log::say(
                Level::Warn,
                json!({
                    "event": "pictures_gave_way", "free": low.free, "removed_bytes": gave.removed,
                    "made_no_room": gave.is_useless,
                }),
            );
        }
    }
}

/// The sites that did not accept the key of the settings, asked from here or (`told`) by Node.
fn refused_keys(settings: &Settings, told: &[(String, String)]) -> Vec<&'static str> {
    use crate::{enrich_sources::OMDB, subtitle_search::OPEN_SUBTITLES_KEY, tmdb_http::TMDB};
    let is_no = |site: &str, key: &str| {
        let is_told = told
            .iter()
            .any(|(at, refused)| at == site && refused == key);
        !key.is_empty() && (is_told || is_refused(site, key))
    };
    let omdb = settings.list("omdbKeys");
    let sites = [
        ("TMDB", is_no(TMDB, settings.text("tmdbToken"))),
        ("OMDb", omdb.iter().any(|key| is_no(OMDB, key))),
        (
            "OpenSubtitles",
            is_no(OPEN_SUBTITLES_KEY, settings.text("openSubtitlesKey")),
        ),
    ];
    let sites = sites.into_iter().filter(|(_, is_refused)| *is_refused);
    sites.map(|(site, _)| site).collect()
}

/// The device a folder is on; None: not there, not known, or a share that does not answer.
fn device_of(folder: &Path) -> Option<u64> {
    let path = folder.to_path_buf();
    let what = format!("dev {}", folder.display());
    within(&what, Duration::from_secs(5), move || disk::device(&path)).flatten()
}

/// Whether the pictures are on another disk than the data: the sizes differ, or, as two disks may be of
/// one size, the devices and the free room do. (Parts of one disk, as btrfs subvolumes, have devices of
/// their own and the same room.)
fn is_other_disk(
    (pictures, device_of_pictures): (Option<Space>, impl FnOnce() -> Option<u64>),
    (data, device_of_data): (Option<Space>, impl FnOnce() -> Option<u64>),
) -> bool {
    if pictures.map(|space| space.total) != data.map(|space| space.total) {
        return true;
    }
    // Read one after the other, on a disk that is being written to.
    let is_same_room = match (pictures, data) {
        (Some(a), Some(b)) => a.free.abs_diff(b.free) <= a.total / 1000,
        _ => true,
    };
    !is_same_room
        && matches!((device_of_pictures(), device_of_data()), (Some(a), Some(b)) if a != b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_side::Asks;
    use portalcast_base::testing::TempFolder;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    const SCHEMA: &str = include_str!("../schema/schema.sql");

    #[test]
    fn two_disks_of_one_size_are_two() {
        let disk = |total, free| Some(Space { total, free });
        let other = |a, on_a, b, on_b| is_other_disk((a, move || on_a), (b, move || on_b));
        assert!(other(disk(9000, 100), Some(1), disk(9000, 200), Some(2)));
        // btrfs subvolumes: two devices, one disk.
        assert!(!other(disk(9000, 100), Some(1), disk(9000, 105), Some(2)));
        assert!(!other(disk(9000, 100), Some(1), disk(9000, 200), Some(1)));
        assert!(!other(disk(9000, 100), None, disk(9000, 200), Some(1)));
        assert!(other(disk(200, 1), Some(1), disk(100, 1), Some(1)));
    }

    /// `asks`: Rust asks the provider. `asked`: how often Node was asked for something.
    fn here(database: &Path, asks: bool, asked: &Arc<AtomicUsize>) -> Arc<NoticesHere> {
        let c = crate::db::for_tests(database);
        let settings = Settings::load(&c, None).unwrap();
        let security = Arc::new(Security::new(settings));
        let side = asks.then(|| {
            let asks = Asks {
                accounts: true,
                playlists: true,
            };
            Side::new(database.to_path_buf(), [7; 32], security.clone(), asks)
        });
        let asked = asked.clone();
        let node: Call = Arc::new(move |path, _, _| {
            assert_eq!(path, "/__front/provider");
            asked.fetch_add(1, SeqCst);
            Box::pin(async { Ok(Value::Null) })
        });
        let machine = Machine {
            space: |_| None,
            container: database.with_file_name("no-container"),
        };
        NoticesHere::on(machine, side, security, None, node, database.to_path_buf())
    }

    fn of(here: &NoticesHere, id: &str) -> Option<Value> {
        let shown = here.shown();
        shown.into_iter().find(|notice| notice["id"] == id)
    }

    fn save(c: &rusqlite::Connection, key: &str, value: &Value) {
        c.execute(
            "INSERT OR REPLACE INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, '', '')",
            [format!("setting:{key}"), json!({ "v": value }).to_string()],
        )
        .unwrap();
    }

    /// Nobody asks the provider here: that is shown, and the next start knows since when.
    #[tokio::test]
    async fn what_is_found_is_shown_and_kept() {
        let folder = TempFolder::new("notices");
        let database = folder.0.join("database.db");
        let conn = crate::db::for_tests(&database);
        conn.execute_batch(SCHEMA).unwrap();
        let first = here(&database, true, &Arc::default());
        assert!(first.shown().is_empty());
        first.look().await;
        let found = of(&first, "profile").unwrap();
        let stored = note(&conn, KEY).unwrap();
        assert_eq!(stored["matters"]["profile"]["mailed"], false, "{stored}");
        tokio::time::sleep(Duration::from_millis(5)).await;
        let second = here(&database, true, &Arc::default());
        second.look().await;
        assert_eq!(of(&second, "profile"), Some(found));
    }

    /// Where Node asks the provider and TMDB and runs the jobs, what it says counts, until it says something else.
    #[tokio::test]
    async fn what_only_node_knows_counts() {
        let folder = TempFolder::new("notices-told");
        let database = folder.0.join("database.db");
        let conn = crate::db::for_tests(&database);
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(
            "INSERT INTO config_profiles (id, name, config, isActive, createdAt, updatedAt) VALUES (1, 'P', '{}', 1, '', '')",
        )
        .unwrap();
        save(&conn, "tmdbToken", &json!("a-token"));
        let asked = Arc::default();
        let here = here(&database, false, &asked);
        let soon = crate::time::iso(now_ms() + 2 * DAY_MS)[..10].to_string();
        here.told(&json!({
            "provider": { "isXtream": true, "ends": soon },
            "keys": [{ "site": "tmdb", "key": "a-token" }, { "site": "omdb", "key": "not in the settings" }],
            "jobs": { "backup": "not enough room" },
        }));
        here.look().await;
        assert!(of(&here, "subscription").is_some(), "{:?}", here.shown());
        assert_eq!(
            of(&here, "key").unwrap()["what"],
            "TMDB does not accept its key"
        );
        assert!(of(&here, "backup").is_some());
        assert_eq!(asked.load(SeqCst), 1);
        here.told(&json!({ "provider": { "isXtream": true, "refusals": 3 }, "awaySince": 5 }));
        here.look().await;
        for gone in ["key", "backup"] {
            assert_eq!(of(&here, gone), None);
        }
        // The end is remembered, and nobody is asked a second time that day.
        assert!(of(&here, "subscription").is_some());
        assert_eq!(
            of(&here, "account").unwrap()["what"],
            "The provider does not accept this account"
        );
        assert_eq!(asked.load(SeqCst), 1);
    }

    /// A restart would mail again what could not be noted.
    #[tokio::test]
    async fn nothing_is_mailed_that_cannot_be_noted() {
        let folder = TempFolder::new("notices-noted");
        let database = folder.0.join("database.db");
        let conn = crate::db::for_tests(&database);
        conn.execute_batch(SCHEMA).unwrap();
        save(&conn, "smtpHost", &json!("127.0.0.1"));
        save(&conn, "adminEmail", &json!("a@x.org"));
        let here = here(&database, false, &Arc::default());
        here.told(&json!({ "provider": { "isBlocked": true } }));
        here.who_asks();
        here.gather();
        let full = "CREATE TRIGGER full BEFORE INSERT ON system_config BEGIN SELECT RAISE(ABORT, 'disk full'); END";
        conn.execute_batch(full).unwrap();
        assert!(here.claim().is_none());
        conn.execute_batch("DROP TRIGGER full").unwrap();
        let letter = here.claim().expect("a letter");
        let due = &letter.due;
        assert!(letter.is_noted && due.keys == ["account"], "{due:?}");
        assert!(due.subject.ends_with("blocked"), "{due:?}");
        let stored = note(&conn, KEY).unwrap();
        let account = &stored["matters"]["account"];
        assert!(account["sending"].is_u64(), "{stored}");
        assert_eq!(account["mailed"], false, "not before it was sent");
        assert!(here.claim().is_none(), "once");
    }

    /// The reason that nothing can be noted is mailed all the same: once in this run, and without the rest.
    #[tokio::test]
    async fn a_database_that_cannot_be_written_is_mailed_once() {
        let folder = TempFolder::new("notices-unnoted");
        let database = folder.0.join("database.db");
        let conn = crate::db::for_tests(&database);
        conn.execute_batch(SCHEMA).unwrap();
        save(&conn, "smtpHost", &json!("127.0.0.1"));
        save(&conn, "adminEmail", &json!("a@x.org"));
        let here = here(&database, false, &Arc::default());
        here.told(&json!({ "provider": { "isBlocked": true } }));
        here.who_asks();
        let full = "CREATE TRIGGER full BEFORE INSERT ON system_config BEGIN SELECT RAISE(ABORT, 'disk full'); END";
        conn.execute_batch(full).unwrap();
        here.state().is_read_only = true;
        here.gather();
        let letter = here.claim().expect("a letter");
        assert!(!letter.is_noted);
        assert_eq!(letter.due.keys, ["read-only"]);
        assert!(here.claim().is_none(), "once");
    }

    #[test]
    fn a_refused_key_counts_while_it_is_in_the_settings() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let has = |key: &str| {
            save(&conn, "tmdbToken", &json!(key));
            refused_keys(&Settings::load(&conn, None).unwrap(), &[])
        };
        portalcast_base::refused_keys::note(crate::tmdb_http::TMDB, "an-old-token", true);
        assert_eq!(has("an-old-token"), ["TMDB"]);
        assert!(has("a-new-token").is_empty());
    }
}
