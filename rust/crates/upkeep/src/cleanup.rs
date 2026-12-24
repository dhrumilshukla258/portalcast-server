//! The nightly clean-up. Node's jobs still say when (server.ts runDbCleanup and `page-cache`,
//! content/imageCache.ts evictImageCache; Admin › Jobs shows them) and ask over the control socket:
//!
//!   POST /cleanup/daily   {}             old guide rows, pairing codes, sign-ins, broken-stream rows, security events
//!   POST /cleanup/pages   {}             expired page answers
//!   POST /cleanup/images  {folder, gb}   the least recently used images above the limit
//!   -> {summary}
//!
//! **Never more than Node's own clean-up deletes**, by the same ages (`DAILY`, `PAGES`), and less when the
//! clock may be wrong. A clock that is behind deletes less by itself. One that jumped ahead would make
//! everything old at once, so a table that `keeps_some`, whose rows cannot all be made again,
//! - waits until the database says the server was in use at this time: something was written yesterday,
//!   and on 3 different days of the last 7 (`clock_is_trusted`). After a jump of 2 days or more there is
//!   no yesterday, whatever is written afterwards. A server used now and then cleans up on another day.
//! - is left alone when every row of it would go.
//!
//! The other tables hold only what is worthless after minutes or made again when asked for: they are
//! cleaned whatever the clock says. A rule that fails does not stop the others, and is an error at the end.
//!
//! Of titles only the notes go what one that went was called (`title_was:<id>`, title_store.rs `note_was`): with what is kept for
//! the id, or after a year. Progress, preferences and titles are not touched here: only a viewer and `sweepHiddenProgress` end
//! progress (docs/skill-content-lifecycle.md).

#[cfg(test)]
use crate::clock_trust::TRACES;
use crate::clock_trust::clock_is_trusted;
use crate::time::sequelize_date;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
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
    /// Waits for a clock it can believe, and is never emptied.
    keeps_some: bool,
}

/// server.ts runDbCleanup, RefreshTokens.ts purgeRefreshTokens, StreamFailures.ts purgeStaleFailures.
const DAILY: [Rule; 8] = [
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
        past: &[("expiresAt", 7 * DAY_MS), ("revokedAt", 60 * DAY_MS)],
        only: "1",
        keeps_some: true,
    },
    // A rotated one stays longer: an app that lost the answer and was off so long still gets it (auth.rs).
    Rule {
        table: "refresh_tokens",
        past: &[("revokedAt", 7 * DAY_MS)],
        only: "revokedReason IS NOT 'rotated'",
        keeps_some: true,
    },
    // Rows of hidden titles stay: they say why the title is hidden.
    Rule {
        table: "stream_failures",
        past: &[("updatedAt", 30 * DAY_MS)],
        only: "autoHidden = 0",
        keeps_some: true,
    },
    // SecurityEvents.ts purgeOld.
    Rule {
        table: "security_events",
        past: &[("createdAt", 30 * DAY_MS)],
        only: "1",
        keeps_some: true,
    },
    // metaEnrichment.ts purgeWas: nothing is kept for the id any more, or the title went a year ago.
    Rule {
        table: "system_config",
        past: &[("updatedAt", 0)],
        only: "key GLOB 'title_was:*' AND NOT EXISTS (SELECT 1 FROM system_config k WHERE k.key = 'kept_title:' || substr(system_config.key, 11))
            AND NOT EXISTS (SELECT 1 FROM xtream_cache x WHERE x.key = CASE WHEN system_config.key GLOB 'title_was:series_*'
                THEN 'tmdb_tv_' || substr(system_config.key, 18) ELSE 'tmdb_movie_' || substr(system_config.key, 17) END)",
        keeps_some: false,
    },
    Rule {
        table: "system_config",
        past: &[("updatedAt", 365 * DAY_MS)],
        only: "key GLOB 'title_was:*'",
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

/// Applies the rules, all of them. The summary says what each did; it is an error when one failed.
fn run(conn: &mut Connection, rules: &[Rule], now_ms: u64) -> Result<String, String> {
    let is_trusted = clock_is_trusted(conn, now_ms);
    let mut has_failed = false;
    let mut said = Vec::new();
    for rule in rules {
        let table = rule.table;
        let done = match &is_trusted {
            Ok(false) if rule.keeps_some => {
                crate::log::log(
                    json!({ "event": "cleanup_waits", "table": table, "reason": "clock" }),
                );
                said.push(format!("{table}: waits until the clock is sure"));
                continue;
            }
            Err(error) if rule.keeps_some => Err(error.to_string()),
            _ => apply(conn, rule, now_ms).map_err(|e| e.to_string()),
        };
        match done {
            Ok(done) => {
                crate::log::log(json!({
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
                has_failed = true;
                crate::log::log(
                    json!({ "event": "cleanup_failed", "table": table, "error": error }),
                );
                said.push(format!("{table}: failed"));
            }
        }
    }
    let said = said.join(", ");
    if has_failed { Err(said) } else { Ok(said) }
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

/// imageCache.ts isTmdbName: TMDB's names are 27 letters and digits, small and capital. A photo's name
/// (`IMG_2041.jpg`), a UUID or a checksum is not one.
fn is_tmdb_name(name: &str) -> bool {
    finished(name).split_once('.').is_some_and(|(stem, kind)| {
        (20..=40).contains(&stem.len())
            && stem.bytes().all(|b| b.is_ascii_alphanumeric())
            && stem.bytes().any(|b| b.is_ascii_uppercase())
            && stem.bytes().any(|b| b.is_ascii_lowercase())
            && matches!(kind, "jpg" | "jpeg" | "png" | "svg" | "webp")
    })
}

/// The SHA-1 of a portal image's address.
fn is_relay_name(name: &str) -> bool {
    let name = finished(name);
    name.len() == 40 && is_hex(name)
}

/// A picture of My Library (image_cache.rs `Key::local`).
fn is_local_name(name: &str) -> bool {
    let hash = finished(name).strip_suffix(".jpg");
    hash.is_some_and(|hash| hash.len() == 40 && is_hex(hash))
}

struct Image {
    path: PathBuf,
    size: u64,
    used: SystemTime,
}

/// Whether it is a folder itself, not a link to one: what a link leads to is not this server's.
fn is_own_folder(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder).is_ok_and(|about| about.is_dir())
}

/// The names in a folder; none when it cannot be read, or is a link.
fn names(folder: &Path) -> Vec<String> {
    if !is_own_folder(folder) {
        return Vec::new();
    }
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// This server's images in a folder; links are not followed.
fn images_in(folder: &Path, is_ours: fn(&str) -> bool) -> Vec<Image> {
    let mut found = Vec::new();
    for name in names(folder).iter().filter(|name| is_ours(name)) {
        let path = folder.join(name);
        // Gone meanwhile: no matter.
        let Ok(about) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if let (true, Ok(used)) = (about.is_file(), about.modified()) {
            let size = about.len();
            found.push(Image { path, size, used });
        }
    }
    found
}

fn kept_images(folder: &Path) -> Vec<Image> {
    let of = |size: &&str| images_in(&folder.join(size), is_tmdb_name);
    KEPT.iter().flat_map(of).collect()
}

/// The images named by a hash, in folders by its first two digits.
fn hashed_images(folder: &Path) -> Vec<Image> {
    type IsOurs = fn(&str) -> bool;
    let kinds: [(&str, IsOurs); 2] = [("relay", is_relay_name), ("local", is_local_name)];
    let mut found = Vec::new();
    for (kind, is_ours) in kinds {
        let of_kind = folder.join(kind);
        let parts = names(&of_kind).into_iter();
        for part in parts.filter(|part| part.len() == 2 && is_hex(part)) {
            found.extend(images_in(&of_kind.join(part), is_ours));
        }
    }
    found
}

/// What `give_way` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gave {
    /// The files' bytes.
    pub removed: u64,
    /// The disk had no more room after it: whatever fills it is not these images (a snapshot that keeps them, a quota,
    /// a folder that is elsewhere). More would go for nothing.
    pub is_useless: bool,
}

/// As much goes at once, before it is looked whether that helped.
const AT_ONCE: u64 = 64 << 20;

/// The disk is nearly full: the least recently used images go until `enough` bytes are free, whatever the limit. Each
/// can be fetched again. Only files `trim_images` would take. `free`: what is free now; None: nothing goes.
pub fn give_way(folder: &Path, enough: u64, free: &dyn Fn() -> Option<u64>) -> Gave {
    let mut gave = Gave::default();
    if !folder.is_absolute() {
        return gave;
    }
    let mut images = kept_images(folder);
    images.extend(hashed_images(folder));
    images.sort_by_key(|image| image.used);
    let mut images = images.iter().peekable();
    let mut before = free();
    while let Some(there_is) = before.filter(|free| *free < enough && images.peek().is_some()) {
        let wanted = (enough - there_is).min(AT_ONCE);
        let mut removed = 0;
        while removed < wanted
            && let Some(image) = images.next()
        {
            if std::fs::remove_file(&image.path).is_ok() {
                removed += image.size;
            }
        }
        gave.removed += removed;
        before = free();
        if removed > 0 && before.is_some_and(|now| now <= there_is) {
            gave.is_useless = true;
            break;
        }
    }
    gave
}

/// evictImageCache: copies in sizes no longer kept go, then the least recently used images until the
/// folder is under 90 % of its limit. Only files of its own folders with the names this server gives are
/// counted and removed, on both sides, so a setting that names a folder of someone's photos loses nothing
/// there. It goes by size, not by age: a wrong clock changes the order at most.
fn trim_images(folder: &Path, gb: f64) -> Result<String, String> {
    let limit = gb * GB;
    if !(limit > 0.0 && limit.is_finite()) {
        return Ok("image cache is off".into());
    }
    if !folder.is_absolute() {
        return Err("the image folder is not a whole path".into());
    }
    let relay = folder.join("relay");
    let retired = RETIRED.map(|size| {
        (
            folder.join(size),
            images_in(&folder.join(size), is_tmdb_name),
        )
    });
    let mut images = kept_images(folder);
    // Nothing here is this server's: not even an empty folder goes.
    let is_ours = is_own_folder(&relay)
        || !images.is_empty()
        || retired.iter().any(|(_, old)| !old.is_empty());
    let mut repeats = 0;
    if is_ours {
        for (folder, old) in &retired {
            for image in old {
                repeats += u64::from(std::fs::remove_file(&image.path).is_ok());
            }
            // Only when nothing else is in it.
            if is_own_folder(folder) {
                let _ = std::fs::remove_dir(folder);
            }
        }
    }
    images.extend(hashed_images(folder));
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
        let cases = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(cases.join("small-routes.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn database(tables: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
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

    /// How many rows the tables have that wait for the clock.
    fn kept(conn: &Connection) -> Vec<i64> {
        let rules = DAILY.iter().filter(|rule| rule.keeps_some);
        rules.map(|rule| count(conn, rule.table).unwrap()).collect()
    }

    fn used_at(conn: &Connection, ms: u64) {
        conn.execute(
            "INSERT INTO security_events (kind, ip, createdAt) VALUES ('x', '', ?1)",
            [sequelize_date(ms)],
        )
        .unwrap();
    }

    #[test]
    fn a_clock_that_jumps_deletes_nothing_that_is_missed() {
        let data = &recorded()["cleanup"];
        let now = data["now"].as_u64().unwrap();
        // Ahead by days or years, or back to where an unset clock starts.
        for clock in [2, 3, 4, 5, 40, 3650]
            .map(|days| now + days * DAY_MS)
            .into_iter()
            .chain([0])
        {
            let mut conn = database(&data["tables"]);
            used_at(&conn, now);
            for is_used in [false, true] {
                // Something was written since the jump, too.
                if is_used {
                    used_at(&conn, clock);
                }
                let all = kept(&conn);
                let said = run(&mut conn, &DAILY, clock).unwrap();
                assert!(said.starts_with("epg_cache: waits"), "{said}");
                assert!(said.contains("refresh_tokens: waits"), "{said}");
                assert_eq!(kept(&conn), all);
            }
        }
    }

    #[test]
    fn security_events_go_after_30_days_once_the_clock_is_sure() {
        let data = &recorded()["cleanup"];
        let now = data["now"].as_u64().unwrap();
        let mut conn = database(&data["tables"]);
        for days in [0, 1, 2, 29, 31, 40] {
            used_at(&conn, now - days * DAY_MS);
        }
        let events = |conn: &Connection| count(conn, "security_events").unwrap();
        let said = run(&mut conn, &DAILY, now + 60 * DAY_MS).unwrap();
        assert!(said.contains("security_events: waits"), "{said}");
        assert_eq!(events(&conn), 6);
        run(&mut conn, &DAILY, now).unwrap();
        assert_eq!(events(&conn), 4);
    }

    #[test]
    fn a_name_goes_with_what_is_kept_for_its_id_or_after_a_year() {
        let data = &recorded()["cleanup"];
        let now = data["now"].as_u64().unwrap();
        let mut conn = database(&data["tables"]);
        conn.execute_batch("DELETE FROM system_config; DELETE FROM xtream_cache")
            .unwrap();
        for (key, days) in [
            ("title_was:movie_1", 1),
            ("title_was:series_1", 1),
            ("title_was:movie_2", 1),
            ("title_was:movie_3", 1),
            ("title_was:movie_4", 366),
            ("kept_title:movie_3", 400),
            ("title_merges", 400),
        ] {
            let sql = "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, '{}', ?2, ?2)";
            conn.execute(sql, [key, &sequelize_date(now - days * DAY_MS)])
                .unwrap();
        }
        for key in ["tmdb_movie_1", "tmdb_tv_1", "tmdb_tv_2", "tmdb_movie_4"] {
            conn.execute(
                "INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?1, '{}', '')",
                [key],
            )
            .unwrap();
        }
        run(&mut conn, &DAILY, now).unwrap();
        let left = left(&conn, &json!({ "system_config": { "key": "key" } }));
        let want = [
            "kept_title:movie_3",
            "title_merges",
            "title_was:movie_1",
            "title_was:movie_3",
            "title_was:series_1",
        ];
        assert_eq!(left["system_config"]["rows"], json!(want));
    }

    #[test]
    fn a_server_used_now_and_then_still_drops_what_is_worthless() {
        let data = &recorded()["cleanup"];
        let now = data["now"].as_u64().unwrap();
        let mut conn = database(&data["tables"]);
        for (table, _) in TRACES {
            conn.execute(&format!("DELETE FROM {table}"), []).unwrap();
        }
        assert!(!clock_is_trusted(&conn, now).unwrap());
        run(&mut conn, &DAILY, now).unwrap();
        run(&mut conn, &PAGES, now).unwrap();
        let (left, want) = (left(&conn, &data["left"]), &data["left"]);
        assert_eq!(left["content_cache"], want["content_cache"]);
        assert_eq!(left["device_codes"], want["device_codes"]);
    }

    #[test]
    fn a_rule_that_fails_is_an_error_after_the_others() {
        let data = &recorded()["cleanup"];
        let now = data["now"].as_u64().unwrap();
        let mut conn = database(&data["tables"]);
        conn.execute_batch("DROP TABLE device_codes").unwrap();
        let said = run(&mut conn, &DAILY, now).unwrap_err();
        assert!(said.contains("device_codes: failed"), "{said}");
        assert!(said.contains("epg_cache: 2 removed"), "{said}");
        let left = left(&conn, &json!({ "stream_failures": { "key": "id" } }));
        assert_eq!(left["stream_failures"], data["left"]["stream_failures"]);
        // The clock cannot be asked: what waits for it is not touched.
        conn.execute_batch("DROP TABLE user_progress").unwrap();
        let before = kept(&conn);
        assert!(run(&mut conn, &DAILY, now).is_err());
        assert_eq!(kept(&conn), before);
    }

    /// Even when the wrong clock has been written with for days, no sign-in table is emptied.
    #[test]
    fn a_wrong_clock_that_stays_leaves_what_cannot_be_made_again() {
        let data = &recorded()["cleanup"];
        let clock = data["now"].as_u64().unwrap() + 3650 * DAY_MS;
        let mut conn = database(&data["tables"]);
        for day in 0..4 {
            used_at(&conn, clock - day * DAY_MS);
        }
        assert!(clock_is_trusted(&conn, clock).unwrap());
        let row = "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('title_merges', '[]', '', '')";
        conn.execute(row, []).unwrap();
        run(&mut conn, &DAILY, clock).unwrap();
        assert!(kept(&conn).iter().all(|rows| *rows > 0));
    }

    #[test]
    fn images_go_as_node_removes_them() {
        for (n, case) in recorded()["images"].as_array().unwrap().iter().enumerate() {
            let folder =
                crate::db::test_folder().join(format!("pc-trim-{n}-{}", std::process::id()));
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

    /// A name as TMDB gives them.
    const OURS: &str = "kqjL17yufvn9OVLyXYpvtyrFfak.jpg";

    fn put(folder: &Path, name: &str) {
        let path = folder.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0; 4096]).unwrap();
    }

    fn fresh(name: &str) -> PathBuf {
        let folder =
            crate::db::test_folder().join(format!("pc-trim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn photos_in_the_same_folders_stay() {
        let folder = fresh("photos");
        let theirs = [
            "holiday.jpg",
            "2019/beach.jpg",
            "original/IMG_2041.jpg",
            "original/My Photo 1.jpg",
            "original/3F2504E0-4F89-41D3-9A0C-0305E82C3301.jpg",
            "w500/d41d8cd98f00b204e9800998ecf8427e.jpg",
            "w500/notes.txt",
            "relay/ab/letter",
        ];
        for name in theirs {
            put(&folder, name);
        }
        put(&folder, &format!("w500/{OURS}"));
        put(&folder, &format!("original/{OURS}"));
        let said = trim_images(&folder, 1000.0 / GB).unwrap();
        assert_eq!(
            said,
            "1 repeated copies removed; 1 images removed, 0.00 GB left"
        );
        for name in theirs {
            assert!(folder.join(name).exists(), "{name}");
        }
        assert!(trim_images(Path::new("images"), 1.0).is_err());
        assert_eq!(trim_images(&folder, 0.0).unwrap(), "image cache is off");
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// Node leaves these; they are made again from the original.
    #[test]
    fn copies_of_the_librarys_pictures_count_and_go_too() {
        let folder = fresh("library");
        let copy = |n: &str| format!("local/{n}/{}.jpg", n.repeat(20));
        let (old, new) = (copy("0a"), copy("0b"));
        for (name, minutes) in [(&old, 60), (&new, 10)] {
            put(&folder, name);
            let file = std::fs::File::options()
                .write(true)
                .open(folder.join(name))
                .unwrap();
            let age = Duration::from_secs(60 * minutes);
            file.set_modified(SystemTime::now() - age).unwrap();
        }
        put(&folder, "local/0a/holiday.jpg");
        let said = trim_images(&folder, 6000.0 / GB).unwrap();
        assert_eq!(said, "1 images removed, 0.00 GB left");
        assert!(!folder.join(&old).exists() && folder.join(&new).exists());
        assert!(folder.join("local/0a/holiday.jpg").exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn images_give_way_oldest_first_and_nothing_else_does() {
        let folder = fresh("full");
        let relay = format!("relay/0a/{}", "0a".repeat(20));
        let (old, new) = (format!("w1280/{OURS}"), format!("w500/{OURS}"));
        for (name, minutes) in [
            ("w500/holiday.jpg", 90),
            (relay.as_str(), 60),
            (old.as_str(), 30),
            (new.as_str(), 10),
        ] {
            put(&folder, name);
            let path = folder.join(name);
            let file = std::fs::File::options().write(true).open(path).unwrap();
            let age = Duration::from_secs(60 * minutes);
            file.set_modified(SystemTime::now() - age).unwrap();
        }
        // A disk of 20,000 bytes with these four; each has 4096.
        let used = || {
            let all = ["w500/holiday.jpg", &relay, &old, &new];
            let there = all.iter().filter(|name| folder.join(name).exists());
            there.count() as u64 * 4096
        };
        let free = || Some(20_000 - used());
        let gave = give_way(&folder, 11_000, &free);
        assert_eq!((gave.removed, gave.is_useless), (8192, false));
        assert!(folder.join("w500/holiday.jpg").exists());
        assert!(!folder.join(&relay).exists() && !folder.join(&old).exists());
        assert!(folder.join(&new).exists());
        assert_eq!(give_way(&folder, 11_000, &free), Gave::default());
        assert_eq!(give_way(&folder, u64::MAX, &|| None), Gave::default());
        let elsewhere = Path::new("images");
        assert_eq!(give_way(elsewhere, u64::MAX, &free), Gave::default());
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// What fills the disk is something else: not all pictures go for nothing.
    #[test]
    fn images_stay_when_their_going_makes_no_room() {
        let folder = fresh("useless");
        let relay = |n: u8| format!("relay/0a/{}", format!("0{n}").repeat(20));
        for n in 0..5 {
            put(&folder, &relay(n));
        }
        let gave = give_way(&folder, 5000, &|| Some(1000));
        assert_eq!((gave.removed, gave.is_useless), (4096, true));
        let left = (0..5).filter(|n| folder.join(relay(*n)).exists());
        assert_eq!(left.count(), 4);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_folder_without_our_images_is_left_as_it_is() {
        let folder = fresh("foreign");
        std::fs::create_dir_all(folder.join("original")).unwrap();
        put(&folder, "w500/IMG_2041.jpg");
        let said = trim_images(&folder, 1.0).unwrap();
        assert_eq!(said, "0.00 GB of 1 GB used");
        assert!(folder.join("original").exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        use std::os::unix::fs::symlink;
        let (folder, theirs) = (fresh("links"), fresh("linked"));
        put(&theirs, OURS);
        put(&theirs, &"0a".repeat(20));
        put(&folder, "relay/ab/letter");
        std::fs::create_dir_all(folder.join("w1280")).unwrap();
        symlink(&theirs, folder.join("w500")).unwrap();
        symlink(&theirs, folder.join("original")).unwrap();
        symlink(&theirs, folder.join("relay/0a")).unwrap();
        symlink(theirs.join(OURS), folder.join("w1280").join(OURS)).unwrap();
        let said = trim_images(&folder, 1.0 / GB).unwrap();
        assert!(said.starts_with("0.00 GB of"), "{said}");
        assert_eq!(names(&theirs).len(), 2);
        for link in ["w500", "original", "relay/0a"] {
            assert!(folder.join(link).exists(), "{link}");
        }
        assert!(folder.join("w1280").join(OURS).exists());
        for folder in [folder, theirs] {
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    #[test]
    fn a_broken_off_download_is_known_by_its_name() {
        assert!(is_tmdb_name(OURS));
        assert!(is_tmdb_name(&format!("{OURS}.12.1797933600250-3.part")));
        assert!(!is_tmdb_name(&format!("{OURS}.part")));
        assert!(is_relay_name(&format!("{}.7.8.part", "0a".repeat(20))));
        assert!(!is_relay_name(&"0A".repeat(20)));
    }
}
