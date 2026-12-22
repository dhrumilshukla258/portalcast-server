//! The nightly clean-up. Node's jobs still say when (server.ts runDbCleanup and `page-cache`,
//! content/imageCache.ts evictImageCache; Admin › Jobs shows them) and ask over the control socket:
//!
//!   POST /cleanup/daily   {}             old guide rows, pairing codes, sign-ins, broken-stream rows
//!   POST /cleanup/pages   {}             expired page answers
//!   POST /cleanup/images  {folder, gb}   the least recently used images above the limit
//!   -> {summary}
//!
//! **Never more than Node's own clean-up deletes**, by the same ages (`DAILY`, `PAGES`), and less when the
//! clock may be wrong. A clock that is behind deletes less by itself. One that jumped ahead would make
//! everything old at once, so:
//! - Nothing is deleted unless the database says the server has been in use at this time: something was
//!   written in the last 2 days, and on 3 different days of the last 7 (`clock_is_trusted`). After a jump
//!   that is not so; a server that was off, or is new, has nothing pressing to delete and does it later.
//! - A table that `keeps_some` is left alone when every row of it would go. The others hold only what is
//!   worthless after minutes or made again when asked for.
//!
//! Progress, preferences and titles are not touched here: only a viewer and `sweepHiddenProgress` end
//! progress (docs/skill-content-lifecycle.md). security_events are purged by security.rs.

use crate::time::sequelize_date;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DAY_MS: u64 = 24 * 3_600_000;
/// Rows deleted in one transaction: others write in between.
const BATCH: usize = 200;
const PAUSE: Duration = Duration::from_millis(20);

struct Rule {
    table: &'static str,
    /// The dates that make a row old, any of them, and how long ago each has to be.
    past: &'static [(&'static str, u64)],
    /// Only these rows.
    only: &'static str,
    /// Never emptied.
    keeps_some: bool,
}

/// server.ts runDbCleanup, RefreshTokens.ts purgeRefreshTokens, StreamFailures.ts purgeStaleFailures.
const DAILY: [Rule; 4] = [
    Rule {
        table: "epg_cache",
        past: &[("updatedAt", 7 * DAY_MS)],
        only: "1",
        keeps_some: true,
    },
    // A code lives for minutes: all of them being old is the usual case.
    Rule {
        table: "device_codes",
        past: &[("expiresAt", 0)],
        only: "1",
        keeps_some: false,
    },
    Rule {
        table: "refresh_tokens",
        past: &[("expiresAt", 0), ("revokedAt", 7 * DAY_MS)],
        only: "1",
        keeps_some: true,
    },
    // Rows of hidden titles stay: they say why the title is hidden.
    Rule {
        table: "stream_failures",
        past: &[("updatedAt", 30 * DAY_MS)],
        only: "autoHidden = 0",
        keeps_some: true,
    },
];

/// server.ts `page-cache`.
const PAGES: [Rule; 1] = [Rule {
    table: "content_cache",
    past: &[("expiresAt", 0)],
    only: "1",
    keeps_some: false,
}];

impl Rule {
    /// The condition, its dates written in. One that is not text in the form Sequelize writes is never old.
    fn condition(&self, now_ms: u64) -> String {
        let old: Vec<String> = self
            .past
            .iter()
            .map(|(column, age)| {
                let limit = sequelize_date(now_ms.saturating_sub(*age));
                format!(
                    "({column} < '{limit}' AND typeof({column}) = 'text' AND {column} GLOB '[12][0-9][0-9][0-9]-*')"
                )
            })
            .collect();
        format!("{} AND ({})", self.only, old.join(" OR "))
    }
}

/// Where the server leaves traces of the days it was used.
const TRACES: [(&str, &str); 4] = [
    ("refresh_tokens", "createdAt"),
    ("user_progress", "updatedAt"),
    ("security_events", "createdAt"),
    ("epg_cache", "updatedAt"),
];

/// Whether the clock agrees with what the database says of the last days (see the top).
pub fn clock_is_trusted(conn: &Connection, now_ms: u64) -> rusqlite::Result<bool> {
    let now = sequelize_date(now_ms);
    let week = sequelize_date(now_ms.saturating_sub(7 * DAY_MS));
    let recent = sequelize_date(now_ms.saturating_sub(2 * DAY_MS));
    let mut days = BTreeSet::new();
    let mut is_recent = false;
    for (table, column) in TRACES {
        let mut stmt = conn.prepare(&format!(
            "SELECT substr({column}, 1, 10), max({column}) FROM {table} \
             WHERE typeof({column}) = 'text' AND {column} > ?1 AND {column} <= ?2 GROUP BY 1"
        ))?;
        let mut rows = stmt.query([&week, &now])?;
        while let Some(row) = rows.next()? {
            days.insert(row.get::<_, String>(0)?);
            is_recent |= row.get::<_, String>(1)? > recent;
        }
    }
    Ok(is_recent && days.len() >= 3)
}

/// What one rule did.
#[derive(Debug, PartialEq)]
struct Done {
    before: i64,
    /// Rows old enough.
    past: usize,
    deleted: usize,
    after: i64,
}

fn count(conn: &Connection, table: &str) -> rusqlite::Result<i64> {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
}

fn apply(conn: &mut Connection, rule: &Rule, now_ms: u64) -> rusqlite::Result<Done> {
    let (table, condition) = (rule.table, rule.condition(now_ms));
    let before = count(conn, table)?;
    // Found in one reading: a page's dates lie behind its whole text.
    let past: Vec<i64> = conn
        .prepare(&format!("SELECT rowid FROM {table} WHERE {condition}"))?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut deleted = 0;
    let is_all = i64::try_from(past.len()).is_ok_and(|n| n >= before);
    if !(rule.keeps_some && is_all) {
        // Looked at again: a row may have been written anew since.
        let sql = format!("DELETE FROM {table} WHERE rowid = ?1 AND {condition}");
        for (i, batch) in past.chunks(BATCH).enumerate() {
            if i > 0 {
                std::thread::sleep(PAUSE);
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut delete = tx.prepare_cached(&sql)?;
                for row in batch {
                    deleted += delete.execute(params![row])?;
                }
            }
            tx.commit()?;
        }
    }
    Ok(Done {
        before,
        past: past.len(),
        deleted,
        after: count(conn, table)?,
    })
}

/// Applies the rules; one that fails does not stop the others. The summary says what each did.
fn run(conn: &mut Connection, rules: &[Rule], now_ms: u64) -> Result<String, String> {
    if !clock_is_trusted(conn, now_ms).map_err(|e| e.to_string())? {
        crate::front::log(json!({ "event": "cleanup_waits", "reason": "clock" }));
        return Ok(
            "nothing removed: too little was stored in the last days to be sure of the clock"
                .into(),
        );
    }
    let mut said = Vec::new();
    for rule in rules {
        let table = rule.table;
        match apply(conn, rule, now_ms) {
            Ok(done) => {
                crate::front::log(json!({
                    "event": "cleanup",
                    "table": table,
                    "before": done.before,
                    "past": done.past,
                    "deleted": done.deleted,
                    "after": done.after,
                }));
                let of = if done.deleted < done.past {
                    format!(" of {} old", done.past)
                } else {
                    String::new()
                };
                said.push(format!("{table}: {}{of} removed", done.deleted));
            }
            Err(error) => {
                let error = error.to_string();
                crate::front::log(
                    json!({ "event": "cleanup_failed", "table": table, "error": error }),
                );
                said.push(format!("{table}: failed"));
            }
        }
    }
    Ok(said.join(", "))
}

// ── the image folder ────────────────────────────────────────────────────────────

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
/// The two sizes kept (imageCache.ts STORED_DIRS), and those that no longer are.
const KEPT: [&str; 2] = ["w500", "w1280"];
const RETIRED: [&str; 9] = [
    "w45", "w92", "w154", "w185", "w300", "w342", "w780", "h632", "original",
];

fn is_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The name without the end of a download that broke off (`.<pid>.<ms>[-<n>].part`).
fn finished(name: &str) -> &str {
    let is_count = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    let broke_off = || {
        let (rest, at) = name.strip_suffix(".part")?.rsplit_once('.')?;
        let (rest, pid) = rest.rsplit_once('.')?;
        (is_count(at) && is_count(pid)).then_some(rest)
    };
    broke_off().unwrap_or(name)
}

/// imageCache.ts FILE_RE: `[A-Za-z0-9_-]{4,80}\.(jpg|jpeg|png|svg|webp)`.
fn is_tmdb_name(name: &str) -> bool {
    finished(name).split_once('.').is_some_and(|(stem, kind)| {
        (4..=80).contains(&stem.len())
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            && matches!(kind, "jpg" | "jpeg" | "png" | "svg" | "webp")
    })
}

/// The SHA-1 of a portal image's address.
fn is_relay_name(name: &str) -> bool {
    let name = finished(name);
    name.len() == 40 && is_hex(name)
}

struct Image {
    path: PathBuf,
    size: u64,
    used: SystemTime,
}

/// The names in a folder; none when it cannot be read.
fn names(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

fn images_in(folder: &Path, is_ours: fn(&str) -> bool, found: &mut Vec<Image>) {
    for name in names(folder).iter().filter(|name| is_ours(name)) {
        let path = folder.join(name);
        // Gone meanwhile: no matter.
        let Ok(about) = std::fs::metadata(&path) else {
            continue;
        };
        if let (true, Ok(used)) = (about.is_file(), about.modified()) {
            let size = about.len();
            found.push(Image { path, size, used });
        }
    }
}

/// evictImageCache: copies in sizes no longer kept go, then the least recently used images until the
/// folder is under 90 % of its limit. Only files with the names this server gives are counted and
/// removed (Node takes any file in the folder's folders), so a setting that names another folder loses
/// nothing there. It goes by size, not by age: a wrong clock changes the order at most.
fn trim_images(folder: &Path, gb: f64) -> Result<String, String> {
    let limit = gb * GB;
    if !(limit > 0.0 && limit.is_finite()) {
        return Ok("image cache is off".into());
    }
    if !folder.is_absolute() {
        return Err("the image folder is not a whole path".into());
    }
    let mut repeats = 0;
    for size in RETIRED {
        let folder = folder.join(size);
        for name in names(&folder).iter().filter(|name| is_tmdb_name(name)) {
            repeats += u64::from(std::fs::remove_file(folder.join(name)).is_ok());
        }
        // Only when nothing else is in it.
        let _ = std::fs::remove_dir(&folder);
    }
    let mut images = Vec::new();
    for size in KEPT {
        images_in(&folder.join(size), is_tmdb_name, &mut images);
    }
    let relay = folder.join("relay");
    for part in names(&relay).iter().filter(|p| p.len() == 2 && is_hex(p)) {
        images_in(&relay.join(part), is_relay_name, &mut images);
    }
    let mut total: u64 = images.iter().map(|image| image.size).sum();
    let note = if repeats > 0 {
        format!("{repeats} repeated copies removed; ")
    } else {
        String::new()
    };
    if total as f64 <= limit {
        let used = total as f64 / GB;
        return Ok(format!("{note}{used:.2} GB of {gb} GB used"));
    }
    images.sort_by_key(|image| image.used);
    let mut removed = 0;
    for image in &images {
        if total as f64 <= limit * 0.9 {
            break;
        }
        if std::fs::remove_file(&image.path).is_ok() {
            total -= image.size;
            removed += 1;
        }
    }
    let left = total as f64 / GB;
    Ok(format!("{note}{removed} images removed, {left:.2} GB left"))
}

/// One of the control socket's `/cleanup/...` calls, for a blocking thread. None: not one of them, or
/// not a message of its form.
pub fn answer(path: &str, message: &Value, database: &Path) -> Option<Result<String, String>> {
    let rules: &[Rule] = match path {
        "/cleanup/daily" => &DAILY,
        "/cleanup/pages" => &PAGES,
        "/cleanup/images" => {
            let folder = Path::new(message.get("folder")?.as_str()?);
            return Some(trim_images(folder, message.get("gb")?.as_f64()?));
        }
        _ => return None,
    };
    let conn = crate::db::open(database).map_err(|e| e.to_string());
    Some(conn.and_then(|mut conn| run(&mut conn, rules, crate::time::now_ms())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;

    fn recorded() -> Value {
        let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let text = std::fs::read_to_string(cases.join("small-routes.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn database(tables: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        fill(&conn, tables);
        conn
    }

    /// The rows left of each table, by the first column of its key.
    fn left(conn: &Connection, of: &Value) -> Value {
        let mut out = serde_json::Map::new();
        for (table, keys) in of.as_object().unwrap() {
            let key = keys["key"].as_str().unwrap();
            let sql = format!("SELECT CAST({key} AS TEXT) FROM {table} ORDER BY 1");
            let mut stmt = conn.prepare(&sql).unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            let rows: Vec<String> = rows.map(Result::unwrap).collect();
            out.insert(table.clone(), json!({ "key": key, "rows": rows }));
        }
        Value::Object(out)
    }

    const ALL: [&[Rule]; 2] = [&DAILY, &PAGES];

    #[test]
    fn what_goes_is_what_node_deletes() {
        let data = &recorded()["cleanup"];
        let now = data["now"].as_u64().unwrap();
        let mut conn = database(&data["tables"]);
        for rules in ALL {
            run(&mut conn, rules, now).unwrap();
        }
        assert_eq!(left(&conn, &data["left"]), data["left"]);
        let again = run(&mut conn, &DAILY, now).unwrap();
        assert!(again.starts_with("epg_cache: 0 removed"), "{again}");
    }

    #[test]
    fn a_clock_that_jumps_deletes_nothing() {
        let data = &recorded()["cleanup"];
        let now = data["now"].as_u64().unwrap();
        let mut conn = database(&data["tables"]);
        let all = left(&conn, &data["left"]);
        // Ahead by days or years, or back to where an unset clock starts.
        for clock in [now + 3 * DAY_MS, now + 40 * DAY_MS, now + 3650 * DAY_MS, 0] {
            for rules in ALL {
                let said = run(&mut conn, rules, clock).unwrap();
                assert!(said.starts_with("nothing removed"), "{said}");
            }
        }
        assert_eq!(left(&conn, &data["left"]), all);
    }

    /// Even when the wrong clock has been written with for days, no sign-in table is emptied.
    #[test]
    fn a_wrong_clock_that_stays_leaves_what_cannot_be_made_again() {
        let data = &recorded()["cleanup"];
        let clock = data["now"].as_u64().unwrap() + 3650 * DAY_MS;
        let mut conn = database(&data["tables"]);
        for day in 0..4 {
            let at = sequelize_date(clock - day * DAY_MS);
            conn.execute(
                "INSERT INTO security_events (kind, ip, createdAt) VALUES ('x', '', ?1)",
                [at],
            )
            .unwrap();
        }
        run(&mut conn, &DAILY, clock).unwrap();
        for rule in DAILY.iter().filter(|rule| rule.keeps_some) {
            assert!(count(&conn, rule.table).unwrap() > 0, "{}", rule.table);
        }
    }

    #[test]
    fn images_go_as_node_removes_them() {
        for (n, case) in recorded()["images"].as_array().unwrap().iter().enumerate() {
            let folder = std::env::temp_dir().join(format!("pc-trim-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            let files = case["files"].as_array().unwrap();
            for file in files {
                let path = folder.join(file[0].as_str().unwrap());
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let size = usize::try_from(file[1].as_u64().unwrap()).unwrap();
                std::fs::write(&path, vec![0; size]).unwrap();
                let age = Duration::from_secs(60 * file[2].as_u64().unwrap());
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(SystemTime::now() - age).unwrap();
            }
            let said = trim_images(&folder, case["gb"].as_f64().unwrap()).unwrap();
            assert_eq!(said, case["summary"].as_str().unwrap());
            let kept: Vec<&Value> = files
                .iter()
                .map(|file| &file[0])
                .filter(|name| folder.join(name.as_str().unwrap()).exists())
                .collect();
            assert_eq!(json!(kept), case["left"], "{said}");
            let _ = std::fs::remove_dir_all(&folder);
        }
    }

    #[test]
    fn files_of_others_stay() {
        let folder = std::env::temp_dir().join(format!("pc-trim-others-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let theirs = [
            "holiday.jpg",
            "2019/beach.jpg",
            "original/My Photo 1.jpg",
            "w500/notes.txt",
            "relay/ab/letter",
        ];
        for name in theirs.iter().chain(&["w500/abcdefgh.jpg"]) {
            let path = folder.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; 4096]).unwrap();
        }
        let said = trim_images(&folder, 1000.0 / GB).unwrap();
        assert_eq!(said, "1 images removed, 0.00 GB left");
        for name in theirs {
            assert!(folder.join(name).exists(), "{name}");
        }
        assert!(trim_images(Path::new("images"), 1.0).is_err());
        assert_eq!(trim_images(&folder, 0.0).unwrap(), "image cache is off");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_broken_off_download_is_known_by_its_name() {
        assert!(is_tmdb_name("abCD_-1.jpg.12.1797933600250-3.part"));
        assert!(is_tmdb_name("abCD_-1.webp"));
        assert!(!is_tmdb_name("abc.jpg") && !is_tmdb_name("abcd.jpg.part"));
        assert!(is_relay_name(&format!("{}.7.8.part", "0a".repeat(20))));
        assert!(!is_relay_name(&"0A".repeat(20)));
    }
}
