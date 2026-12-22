//! The nightly database backup, run by jobs.rs (`RUST_LEAVE=jobs`: by Node, over the control socket). A consistent copy made with SQLite's VACUUM INTO (safe while
//! the server writes), checked with `PRAGMA quick_check` before it counts: only a sound copy
//! replaces today's file and lets the oldest go. The last `keep` days are kept, as
//! `portalcast-YYYY-MM-DD.db`. secret.key is never copied (a backup beside its key would
//! expose every saved secret).

use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::time::Instant;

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

/// The copy's own check: "ok", or SQLite's first findings.
fn quick_check(path: &Path) -> Result<(), String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| e.to_string())?;
    let mut statement = conn
        .prepare("PRAGMA quick_check")
        .map_err(|e| e.to_string())?;
    let found: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .take(5)
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if found == ["ok"] {
        Ok(())
    } else {
        Err(found.join("; "))
    }
}

/// How long ago the newest daily copy in `folder` was made; None: there is none, or its time is ahead.
pub fn since_last(folder: &Path) -> Option<std::time::Duration> {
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

/// Copies the database into `folder`, checks the copy, keeps the last `keep` days. Returns
/// the summary Node logs and shows in Admin › Jobs.
pub fn run(database: &Path, folder: &Path, keep: usize, day: &str) -> Result<String, String> {
    if keep == 0 {
        return Ok("backups are off (keep = 0)".into());
    }
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let target = folder.join(format!("portalcast-{day}.db"));
    let temp = folder.join(format!("portalcast-{day}.db.partial"));
    let _ = std::fs::remove_file(&temp);

    let started = Instant::now();
    let conn = crate::db::open(database).map_err(|e| e.to_string())?;
    // VACUUM INTO refuses an existing file: a temporary name, swapped in once checked.
    conn.execute("VACUUM INTO ?1", [temp.to_string_lossy()])
        .map_err(|e| e.to_string())?;
    drop(conn);
    if let Err(problem) = quick_check(&temp) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!(
            "the copy failed its integrity check, earlier backups kept: {problem}"
        ));
    }
    std::fs::rename(&temp, &target).map_err(|e| e.to_string())?;
    let bytes = std::fs::metadata(&target).map_err(|e| e.to_string())?.len();

    let mut daily: Vec<String> = std::fs::read_dir(folder)
        .map_err(|e| e.to_string())?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| is_daily(name))
        .collect();
    daily.sort_unstable_by(|a, b| b.cmp(a));
    let mut removed = 0;
    for name in daily.iter().skip(keep) {
        match std::fs::remove_file(folder.join(name)) {
            Ok(()) => removed += 1,
            Err(e) => crate::front::log(
                serde_json::json!({ "event": "backup_remove_failed", "file": name, "error": e.to_string() }),
            ),
        }
    }
    Ok(format!(
        "{:.1} MB in {:.1} s, checked, {removed} old backup(s) removed",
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
        assert!(since_last(&dir).unwrap() < std::time::Duration::from_secs(60));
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
        let summary = run(&db, &folder, 2, "2026-12-04").unwrap();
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
            run(&db, &folder, 0, "2026-12-05").unwrap(),
            "backups are off (keep = 0)"
        );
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
