//! The nightly database backup, run by jobs.rs (`RUST_LEAVE=jobs`: by Node, over the control socket). A consistent copy made with SQLite's VACUUM INTO (safe while
//! the server writes), checked with `PRAGMA quick_check` before it counts: only a sound copy
//! replaces today's file and lets the oldest go. The last `keep` days are kept, as
//! `portalcast-YYYY-MM-DD.db`. secret.key is never copied (a backup beside its key would
//! expose every saved secret). A copy the disk has no room for is not begun: it would take the last of it from the
//! server that goes on writing. Nor is a copy of a damaged database: SQLite can make one that looks sound and lacks
//! what was lost, and it would push a good one out of the rotation.

use crate::disk::Space;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::path::Path;
use std::time::{Duration, Instant};

fn is_daily(name: &str) -> bool {
    // ^portalcast-\d{4}-\d{2}-\d{2}\.db$
    let Some(day) = name
        .strip_prefix("portalcast-")
        .and_then(|r| r.strip_suffix(".db"))
    else {
        return false;
    };
    let b = day.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// How an error begins that says that the database itself is damaged.
pub const DAMAGED: &str = "the database is damaged";
/// How one begins that says that the disk has no room for a copy.
pub const NO_ROOM: &str = "not enough room";

/// An error of the database, in words.
fn said(error: &rusqlite::Error) -> String {
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            format!("{DAMAGED}: {error}")
        }
        _ => error.to_string(),
    }
}

/// Whether a finding is about a value that breaks a table's own rule (older versions wrote such rows): the file is
/// sound all the same, and nothing is lost.
fn is_of_a_rule(finding: &str) -> bool {
    const BEGINNINGS: [&str; 5] = [
        "NULL value in ",
        "NUMERIC value in ",
        "TEXT value in ",
        "CHECK constraint failed in ",
        "non-unique entry in index ",
    ];
    BEGINNINGS.iter().any(|begins| finding.starts_with(begins))
        || (finding.starts_with("non-") && finding.contains(" value in "))
}

/// What SQLite finds wrong with a file itself, its first findings; None: it is sound. Values that break a rule are a
/// line in the log.
pub fn findings(path: &Path) -> rusqlite::Result<Option<String>> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    // Enough that rows which break a rule hide no damage.
    let mut statement = conn.prepare("PRAGMA quick_check(10000)")?;
    let mut rows = statement.query([])?;
    let (mut damage, mut of_rules) = (Vec::new(), Vec::new());
    while let Some(row) = rows.next()? {
        let finding: String = row.get(0)?;
        if is_of_a_rule(&finding) {
            of_rules.push(finding);
        } else if finding != "ok" && damage.len() < 5 {
            damage.push(finding);
        }
    }
    if let Some(first) = of_rules.first() {
        crate::log(serde_json::json!({
            "event": "database_values_break_rules", "count": of_rules.len(), "first": first,
        }));
    }
    Ok((!damage.is_empty()).then(|| damage.join("; ")))
}

/// The copy's own check: "ok", or SQLite's first findings.
fn quick_check(path: &Path) -> Result<(), String> {
    match findings(path) {
        Ok(None) => Ok(()),
        Ok(Some(found)) => Err(found),
        Err(error) => Err(error.to_string()),
    }
}

/// The day in the name of the newest daily copy in `folder`. Each was sound when it was made.
pub fn newest_day(folder: &Path) -> Option<String> {
    let names = std::fs::read_dir(folder).ok()?.flatten();
    let names = names.filter_map(|entry| entry.file_name().into_string().ok());
    let newest = names.filter(|name| is_daily(name)).max()?;
    Some(newest["portalcast-".len()..newest.len() - ".db".len()].to_string())
}

/// Whether the live database is sound. Reads all of it, and holds nobody up. Err: `DAMAGED` and what was found, or
/// why it could not be looked at.
pub fn is_sound(database: &Path) -> Result<(), String> {
    match findings(database) {
        Ok(None) => Ok(()),
        Ok(Some(found)) => Err(format!("{DAMAGED}: {found}")),
        Err(error) => Err(said(&error)),
    }
}

/// What a copy leaves free for the server, which goes on writing.
const LEFT_FREE: u64 = 100 << 20;

/// Err: the disk of `folder` has no room for a copy and `LEFT_FREE`.
fn has_room(database: &Path, folder: &Path, space: Option<Space>) -> Result<(), String> {
    let mut log = database.as_os_str().to_owned();
    log.push("-wal");
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |about| about.len());
    let need = size(database) + size(Path::new(&log));
    match space {
        Some(space) if space.free < need + LEFT_FREE => Err(format!(
            "{NO_ROOM} in {}: {} MB are free, a copy takes {} MB",
            folder.display(),
            space.free >> 20,
            (need >> 20) + 1
        )),
        _ => Ok(()),
    }
}

/// How long ago the newest daily copy in `folder` was made; None: there is none, or its time is ahead.
pub fn since_last(folder: &Path) -> Option<Duration> {
    let daily = std::fs::read_dir(folder).ok()?.filter_map(|entry| {
        let entry = entry.ok()?;
        let is_daily = entry.file_name().to_str().is_some_and(is_daily);
        if !is_daily {
            return None;
        }
        entry.metadata().ok()?.modified().ok()
    });
    daily.max()?.elapsed().ok()
}

/// What the admin saved for `backupKeep`, read now: `Some(None)` when nothing was saved (the default
/// counts), None when that cannot be read. Without knowing it no old copy may go.
pub fn saved_keep(database: &Path) -> Option<Option<f64>> {
    let conn = crate::db::open(database).ok()?;
    let row = conn.query_row(
        "SELECT value FROM system_config WHERE key = 'setting:backupKeep'",
        [],
        |row| row.get::<_, Option<String>>(0),
    );
    match row {
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(None),
        Err(_) => None,
        Ok(text) => {
            let saved: serde_json::Value = serde_json::from_str(&text?).ok()?;
            Some(Some(saved.get("v")?.as_f64()?))
        }
    }
}

/// Half a copy that a stop or a crash left behind, of any day.
fn remove_partial(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let day = name.to_str().and_then(|n| n.strip_suffix(".partial"));
        if day.is_some_and(is_daily) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Copies the database into `folder`, checks the copy, keeps the last `keep` days, or, when None, all of
/// them. Returns the summary shown in Admin › Jobs. One runs at a time (jobs.rs).
pub fn run(
    database: &Path,
    folder: &Path,
    keep: Option<usize>,
    day: &str,
) -> Result<String, String> {
    if keep == Some(0) {
        return Ok("backups are off (keep = 0)".into());
    }
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    remove_partial(folder);
    has_room(database, folder, crate::disk::space(folder))?;
    is_sound(database)?;
    let copied = copy(database, folder, keep, day);
    if copied.is_err() {
        remove_partial(folder);
    }
    copied
}

fn copy(database: &Path, folder: &Path, keep: Option<usize>, day: &str) -> Result<String, String> {
    let target = folder.join(format!("portalcast-{day}.db"));
    let temp = folder.join(format!("portalcast-{day}.db.partial"));

    let started = Instant::now();
    let conn = crate::db::open(database).map_err(|e| e.to_string())?;
    // VACUUM INTO refuses an existing file: a temporary name, swapped in once checked.
    conn.execute("VACUUM INTO ?1", [temp.to_string_lossy()])
        .map_err(|e| said(&e))?;
    drop(conn);
    quick_check(&temp).map_err(|problem| {
        format!("the copy failed its integrity check, earlier backups kept: {problem}")
    })?;
    // On the disk before it takes the place of the day's earlier one.
    let written = std::fs::OpenOptions::new().write(true).open(&temp);
    let synced = written.and_then(|file| file.sync_all());
    synced.map_err(|e| e.to_string())?;
    std::fs::rename(&temp, &target).map_err(|e| e.to_string())?;
    let bytes = std::fs::metadata(&target).map_err(|e| e.to_string())?.len();

    let mut daily: Vec<String> = std::fs::read_dir(folder)
        .map_err(|e| e.to_string())?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| is_daily(name))
        .collect();
    daily.sort_unstable_by(|a, b| b.cmp(a));
    let mut removed = 0;
    for name in daily.iter().skip(keep.unwrap_or(usize::MAX)) {
        match std::fs::remove_file(folder.join(name)) {
            Ok(()) => removed += 1,
            Err(e) => crate::log(
                serde_json::json!({ "event": "backup_remove_failed", "file": name, "error": e.to_string() }),
            ),
        }
    }
    let old = match keep {
        Some(_) => format!("{removed} old backup(s) removed"),
        None => "none removed: how many to keep could not be read".into(),
    };
    Ok(format!(
        "{:.1} MB in {:.1} s, checked, {old}",
        bytes as f64 / 1_048_576.0,
        started.elapsed().as_secs_f64()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = crate::db::test_folder().join(format!("pc-backup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_newest_daily_copy_has_an_age() {
        let dir = scratch("age");
        assert!(since_last(&dir.join("none")).is_none());
        std::fs::write(dir.join("portalcast-before-x-2026-12-04.db"), "x").unwrap();
        std::fs::write(dir.join("portalcast-2026-12-04.db.partial"), "x").unwrap();
        assert!(since_last(&dir).is_none());
        std::fs::write(dir.join("portalcast-2026-12-04.db"), "x").unwrap();
        assert!(since_last(&dir).unwrap() < Duration::from_secs(60));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daily_names() {
        assert!(is_daily("portalcast-2026-12-04.db"));
        assert!(!is_daily("portalcast-before-x-2026-12-04.db"));
        assert!(!is_daily("portalcast-2026-12-04.db.partial"));
        assert!(!is_daily("portalcast-2026-1-04.db"));
    }

    #[test]
    fn a_checked_copy_is_kept_and_the_oldest_go() {
        let dir = scratch("keep");
        let db = dir.join("database.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (42);")
            .unwrap();
        drop(conn);
        let folder = dir.join("backups");
        std::fs::create_dir_all(&folder).unwrap();
        for day in ["2026-11-30", "2026-12-01", "2026-12-02"] {
            std::fs::write(folder.join(format!("portalcast-{day}.db")), b"old").unwrap();
        }
        std::fs::write(folder.join("portalcast-before-x-2026-01-01.db"), b"kept").unwrap();
        // Left by a run that was stopped, days ago.
        std::fs::write(folder.join("portalcast-2026-12-01.db.partial"), b"half").unwrap();
        // How many to keep is not known: none goes.
        let summary = run(&db, &folder, None, "2026-12-03").unwrap();
        assert!(summary.contains("checked, none removed"), "{summary}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 5);
        std::fs::remove_file(folder.join("portalcast-2026-12-03.db")).unwrap();
        let summary = run(&db, &folder, Some(2), "2026-12-04").unwrap();
        assert!(
            summary.ends_with("checked, 2 old backup(s) removed"),
            "{summary}"
        );
        let mut names: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "portalcast-2026-12-02.db",
                "portalcast-2026-12-04.db",
                "portalcast-before-x-2026-01-01.db"
            ]
        );
        let copy = Connection::open(folder.join("portalcast-2026-12-04.db")).unwrap();
        let x: i64 = copy.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(x, 42);
        assert_eq!(
            run(&db, &folder, Some(0), "2026-12-05").unwrap(),
            "backups are off (keep = 0)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_copy_leaves_nothing_and_takes_nothing() {
        let dir = scratch("failed");
        let db = dir.join("database.db");
        std::fs::write(
            &db,
            "this is no database, however long it goes on".repeat(100),
        )
        .unwrap();
        let folder = dir.join("backups");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("portalcast-2026-12-02.db"), b"old").unwrap();
        std::fs::write(folder.join("portalcast-2026-12-03.db.partial"), b"half").unwrap();
        assert!(run(&db, &folder, Some(1), "2026-12-04").is_err());
        let names: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["portalcast-2026-12-02.db"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn how_many_to_keep_is_read_or_unknown() {
        let dir = scratch("saved");
        let db = dir.join("database.db");
        let conn = Connection::open(&db).unwrap();
        assert_eq!(saved_keep(&db), None, "no table");
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        assert_eq!(saved_keep(&db), Some(None));
        for (saved, want) in [
            (r#"{"v":30}"#, Some(Some(30.0))),
            (r#"{"v":0}"#, Some(Some(0.0))),
            (r#"{"v":"many"}"#, None),
            ("{", None),
        ] {
            conn.execute(
                "INSERT OR REPLACE INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:backupKeep', ?1, '', '')",
                [saved],
            )
            .unwrap();
            assert_eq!(saved_keep(&db), want, "{saved}");
        }
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rows from before a column had its rule: the file is sound, and backups go on.
    #[test]
    fn a_value_that_breaks_a_rule_is_no_damage() {
        let dir = scratch("rules");
        let db = dir.join("database.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE t (x TEXT, y INTEGER CHECK (y > 0)); PRAGMA ignore_check_constraints=ON;
             INSERT INTO t VALUES (NULL, 1), ('a', -1);
             PRAGMA writable_schema=ON;
             UPDATE sqlite_schema SET sql = replace(sql, 'x TEXT', 'x TEXT NOT NULL') WHERE name = 't';",
        )
        .unwrap();
        drop(conn);
        // SQLite does say something of it.
        let conn = Connection::open(&db).unwrap();
        let said: String = conn
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .unwrap();
        assert!(is_of_a_rule(&said), "{said}");
        drop(conn);
        assert_eq!(is_sound(&db), Ok(()));
        let made = run(&db, &dir.join("backups"), Some(1), "2026-12-04");
        assert!(made.is_ok(), "{made:?}");
        for damage in [
            "*** in database main ***\nPage 7: never used",
            "row 5 missing from index i",
            "wrong # of entries in index i",
        ] {
            assert!(!is_of_a_rule(damage), "{damage}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Damage a copy does not show: a page the file has and nobody knows of.
    #[test]
    fn a_damaged_database_is_not_copied_even_when_the_copy_looks_sound() {
        let dir = scratch("looks-sound");
        let db = dir.join("database.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA page_size=4096; CREATE TABLE t (x); INSERT INTO t VALUES (1);")
            .unwrap();
        drop(conn);
        let mut bytes = std::fs::read(&db).unwrap();
        bytes.extend([0; 4096]);
        let pages = u32::try_from(bytes.len() / 4096).unwrap();
        bytes[28..32].copy_from_slice(&pages.to_be_bytes());
        std::fs::write(&db, bytes).unwrap();
        let conn = Connection::open(&db).unwrap();
        let copy = dir.join("copy.db");
        conn.execute("VACUUM INTO ?1", [copy.to_string_lossy()])
            .unwrap();
        drop(conn);
        assert_eq!(quick_check(&copy), Ok(()), "the copy looks sound");

        let folder = dir.join("backups");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("portalcast-2026-12-02.db"), b"old").unwrap();
        let why = run(&db, &folder, Some(1), "2026-12-04").unwrap_err();
        assert!(why.starts_with(DAMAGED), "{why}");
        assert_eq!(newest_day(&folder).as_deref(), Some("2026-12-02"));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_database_takes_no_sound_copy_away() {
        let dir = scratch("damaged");
        let db = dir.join("database.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA page_size=4096; CREATE TABLE t (x);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100)
             INSERT INTO t SELECT hex(randomblob(1500)) FROM n;",
        )
        .unwrap();
        drop(conn);
        assert_eq!(is_sound(&db), Ok(()));
        let mut bytes = std::fs::read(&db).unwrap();
        let middle = bytes.len() / 2 / 4096 * 4096;
        bytes[middle..middle + 5 * 4096].fill(0x5a);
        std::fs::write(&db, bytes).unwrap();
        assert!(is_sound(&db).unwrap_err().starts_with(DAMAGED));
        let folder = dir.join("backups");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("portalcast-2026-12-02.db"), b"old").unwrap();
        let why = run(&db, &folder, Some(1), "2026-12-04").unwrap_err();
        assert!(why.starts_with(DAMAGED), "{why}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_without_room_is_not_begun() {
        let dir = scratch("room");
        let db = dir.join("database.db");
        std::fs::write(&db, vec![0; 3 << 20]).unwrap();
        let of = |free: u64| {
            Some(Space {
                free: free << 20,
                total: 1 << 40,
            })
        };
        // 3 MB for the copy, and 100 stay free.
        assert_eq!(has_room(&db, &dir, of(103)), Ok(()));
        let why = has_room(&db, &dir, of(102)).unwrap_err();
        assert!(why.starts_with("not enough room in "), "{why}");
        assert_eq!(has_room(&db, &dir, None), Ok(()), "not known: it is tried");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_copy_is_refused() {
        let dir = scratch("check");
        let bad = dir.join("bad.db");
        let conn = Connection::open(&bad).unwrap();
        conn.execute_batch("PRAGMA page_size=4096; CREATE TABLE t (x); CREATE INDEX i ON t (x);")
            .unwrap();
        conn.execute_batch("BEGIN").unwrap();
        for n in 0..2000 {
            conn.execute("INSERT INTO t VALUES (?1)", [n]).unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
        drop(conn);
        // Overwrite pages in the middle of the file.
        let mut bytes = std::fs::read(&bad).unwrap();
        let len = bytes.len();
        for b in &mut bytes[len / 2..len / 2 + 8192] {
            *b = 0x5a;
        }
        std::fs::write(&bad, bytes).unwrap();
        assert!(quick_check(&bad).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
