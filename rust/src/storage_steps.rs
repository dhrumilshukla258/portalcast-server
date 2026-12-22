//! The one-time storage steps (src/db/storageMigrations.ts): each runs once per database, in this order, and is noted
//! in `system_config` (`storage_migrations`, a list of names both programs read). rust/tests/cases/storage-steps.json is
//! recorded from Node's start (gen-storage-steps.ts).
//!
//! - **No copy, no one-way step.** `run_steps` is told whether a copy of the database holds what the steps take away.
//!   Without one it stops before the first step that takes something, and the next start tries again.
//! - **A stop anywhere is harmless.** A step is noted after it is done, and each may run twice: what goes over many rows
//!   does so in turns that stand alone (the rows of a turn are taken over before they go, in one transaction), and what
//!   must not be half done (cast lists, unique indexes) is one transaction.
//! - **Bounded memory.** Rows stay in SQLite; one value at a time is packed. Changed pages beyond the cache go to the
//!   write-ahead log.
//!
//! Not as Node, on purpose:
//! - A credit that a title's old list names twice is taken once; Node's step fails on it at every start.
//! - `vacuum` leaves a file that would give back less than a tenth, and builds the new one on disk, not in memory. It
//!   takes nothing away and needs no copy.
//! - An index that is unique already is not made again.

#![allow(dead_code)] // wired by the lead

use crate::list_store::pack;
use crate::people_jobs::merge_name_only;
use crate::time::{iso, sequelize_date};
use rusqlite::{Connection, OptionalExtension, Params, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::time::Instant;

pub const STEPS_KEY: &str = "storage_migrations";
/// Rows one transaction deletes or changes.
const TURN: i64 = 5000;
/// Text one transaction packs.
const TURN_BYTES: usize = 16 * 1024 * 1024;

struct Step {
    name: &'static str,
    /// It takes rows or tables away.
    is_one_way: bool,
    /// What it did, for the log.
    run: fn(&mut Connection, u64) -> rusqlite::Result<String>,
}

const fn one_way(
    name: &'static str,
    run: fn(&mut Connection, u64) -> rusqlite::Result<String>,
) -> Step {
    Step {
        name,
        is_one_way: true,
        run,
    }
}

static STEPS: [Step; 12] = [
    one_way("episode-index", episode_index),
    one_way("trailer-keys", trailer_keys),
    one_way("dead-cache-keys", dead_cache_keys),
    one_way("raw-tmdb-answers", raw_tmdb_answers),
    one_way("expired-page-answers", expired_page_answers),
    one_way("unused-tables", unused_tables),
    one_way("compress-cache", compress_cache),
    one_way("people", people),
    one_way("unique-tags", unique_tags),
    one_way("unique-credits", unique_credits),
    one_way("merge-name-only-people", merge_people),
    Step {
        name: "vacuum",
        is_one_way: false,
        run: vacuum,
    },
];

/// What a run did.
#[derive(Debug, Default)]
pub struct Report {
    /// Each step that is done now and was not before.
    pub done: Vec<&'static str>,
    /// Why the rest wait for the next start.
    pub stopped: Option<String>,
}

/// Whether `table` is there.
pub fn has_table(c: &Connection, table: &str) -> rusqlite::Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)";
    c.query_row(sql, [table], |r| r.get(0))
}

/// A row of `system_config`, written or replaced.
pub fn save_note(c: &Connection, key: &str, value: &Value, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
        params![key, value.to_string(), sequelize_date(now)],
    )?;
    Ok(())
}

/// A row of `system_config` as JSON; null: there is none that reads.
pub fn note(c: &Connection, key: &str) -> rusqlite::Result<Value> {
    if !has_table(c, "system_config")? {
        return Ok(Value::Null);
    }
    let sql = "SELECT value FROM system_config WHERE key = ?1";
    let row = c.query_row(sql, [key], |r| r.get::<_, Option<String>>(0));
    let text = row.optional()?.flatten();
    Ok(text
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default())
}

/// The names noted as done, also ones this version does not know: they stay noted.
fn noted(c: &Connection) -> rusqlite::Result<Vec<String>> {
    let names = match note(c, STEPS_KEY)? {
        Value::Array(names) => names,
        _ => Vec::new(),
    };
    let name = |name: Value| name.as_str().map(String::from);
    Ok(names.into_iter().filter_map(name).collect())
}

fn due(c: &Connection) -> rusqlite::Result<Vec<&'static Step>> {
    let noted = noted(c)?;
    let is_due = |step: &&Step| !noted.iter().any(|name| name == step.name);
    Ok(STEPS.iter().filter(is_due).collect())
}

/// The steps this database has not had, in their order. Also before its tables are complete.
pub fn steps_due(c: &Connection) -> rusqlite::Result<Vec<&'static str>> {
    Ok(due(c)?.into_iter().map(|step| step.name).collect())
}

/// Whether one of them takes something away.
pub fn is_copy_needed(c: &Connection) -> rusqlite::Result<bool> {
    Ok(due(c)?.into_iter().any(|step| step.is_one_way))
}

/// Runs the steps that are due. The schema is complete, and nobody else has the database open. `copy`: Ok when a copy
/// holds all that the steps take away, or there is nothing to take; Err: why there is none.
pub fn run_steps(c: &mut Connection, copy: &Result<(), String>, now: u64) -> Report {
    let mut report = Report::default();
    let (steps, mut noted) = match due(c).and_then(|steps| Ok((steps, noted(c)?))) {
        Ok(read) => read,
        Err(error) => {
            report.stopped = Some(format!("which steps are done cannot be read: {error}"));
            return report;
        }
    };
    for step in steps {
        if step.is_one_way
            && let Err(why) = copy
        {
            report.stopped = Some(format!("{} needs a copy of the database: {why}", step.name));
            return report;
        }
        let begun = Instant::now();
        let ran = (step.run)(c, now).and_then(|what| {
            noted.push(step.name.into());
            save_note(c, STEPS_KEY, &json!(noted), now)?;
            Ok(what)
        });
        match ran {
            Ok(what) => {
                let ms = begun.elapsed().as_millis() as u64;
                crate::front::log(json!({
                    "event": "storage_step", "step": step.name, "did": what, "ms": ms,
                }));
                report.done.push(step.name);
            }
            Err(error) => {
                report.stopped = Some(format!("{}: {error}", step.name));
                return report;
            }
        }
    }
    report
}

// ── pieces of steps ─────────────────────────────────────────────────────────────

fn writing(c: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    c.transaction_with_behavior(TransactionBehavior::Immediate)
}

/// Deletes what `condition` names, in turns. How many.
fn delete(
    c: &Connection,
    table: &str,
    condition: &str,
    values: impl Params + Clone,
) -> rusqlite::Result<usize> {
    let sql = format!(
        "DELETE FROM `{table}` WHERE rowid IN (SELECT rowid FROM `{table}` WHERE {condition} LIMIT {TURN})"
    );
    let mut statement = c.prepare(&sql)?;
    let mut all = 0;
    loop {
        match statement.execute(values.clone())? {
            0 => return Ok(all),
            count => all += count,
        }
    }
}

fn count(c: &Connection, table: &str) -> rusqlite::Result<i64> {
    c.query_row(&format!("SELECT count(*) FROM `{table}`"), [], |r| r.get(0))
}

fn is_unique(c: &Connection, table: &str, index: &str) -> rusqlite::Result<bool> {
    let sql =
        "SELECT EXISTS (SELECT 1 FROM pragma_index_list(?1) WHERE name = ?2 AND \"unique\" = 1)";
    c.query_row(sql, [table, index], |r| r.get(0))
}

// ── the steps ───────────────────────────────────────────────────────────────────

/// `ep_info_*` (three small numbers each) become rows of `episode_index`. Only plain numbers whose value names a series.
fn episode_index(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    let mut removed = 0;
    loop {
        let t = writing(c)?;
        let last: Option<String> = t.query_row(
            &format!(
                "SELECT max(key) FROM (SELECT key FROM xtream_cache WHERE key GLOB 'ep_info_*' ORDER BY key LIMIT {TURN})"
            ),
            [],
            |r| r.get(0),
        )?;
        let Some(last) = last else {
            break;
        };
        t.execute(
            "INSERT OR REPLACE INTO episode_index (episodeId, seriesId, episode)
             SELECT CAST(substr(key, 9) AS INTEGER),
                    CAST(json_extract(value, '$.movieId') AS INTEGER),
                    CAST(json_extract(value, '$.seriesNum') AS INTEGER)
             FROM xtream_cache
             WHERE key GLOB 'ep_info_[0-9]*' AND key <= ?1 AND NOT substr(key, 9) GLOB '*[^0-9]*'
               AND typeof(value) = 'text' AND json_valid(value)
               AND json_extract(value, '$.movieId') IS NOT NULL
             ORDER BY key",
            [&last],
        )?;
        removed += t.execute(
            "DELETE FROM xtream_cache WHERE key GLOB 'ep_info_*' AND key <= ?1",
            [&last],
        )?;
        t.commit()?;
    }
    let indexed = count(c, "episode_index")?;
    Ok(format!(
        "{indexed} episodes indexed, {removed} ep_info rows removed"
    ))
}

/// Trailers move from the raw TMDB answers to the titles: the enrichment's answer first, else the title page's.
fn trailer_keys(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    let update = |kind: &str, from: usize, answer: &str, page: &str| {
        let key = |prefix: &str| format!("'{prefix}' || substr(id, {from})");
        let pick = |prefix: &str| {
            format!(
                "(SELECT json_extract(value, '$.trailerKey') FROM xtream_cache WHERE key = {} AND typeof(value) = 'text' AND json_valid(value))",
                key(prefix)
            )
        };
        format!(
            "UPDATE content_meta SET trailerKey = COALESCE({}, {})
             WHERE rowid > ?1 AND rowid <= ?2 AND +type = '{kind}' AND trailerKey IS NULL AND +id GLOB '{kind}_[0-9]*'
               AND EXISTS (SELECT 1 FROM xtream_cache WHERE key IN ({}, {}))",
            pick(answer),
            pick(page),
            key(answer),
            key(page)
        )
    };
    let movies = update("movie", 7, "tmdb_movie_", "tmdb_web_movie_");
    let series = update("series", 8, "tmdb_tv_", "tmdb_web_series_");
    let mut done = i64::MIN;
    loop {
        let t = writing(c)?;
        let last: Option<i64> = t.query_row(
            &format!(
                "SELECT max(rowid) FROM (SELECT rowid FROM content_meta WHERE rowid > ?1 ORDER BY rowid LIMIT {TURN})"
            ),
            [done],
            |r| r.get(0),
        )?;
        let Some(last) = last else {
            break;
        };
        t.execute(&movies, [done, last])?;
        t.execute(&series, [done, last])?;
        t.commit()?;
        done = last;
    }
    let sql = "SELECT count(*) FROM content_meta WHERE trailerKey IS NOT NULL";
    let count: i64 = c.query_row(sql, [], |r| r.get(0))?;
    Ok(format!("{count} titles have a trailer"))
}

/// Cache rows nobody reads any more.
fn dead_cache_keys(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    let mut removed = 0;
    for keys in ["vod_cmd_*", "ep_cmd_*", "vod_info_*", "tmdb_web_*"] {
        removed += delete(c, "xtream_cache", &format!("key GLOB '{keys}'"), [])?;
    }
    Ok(format!("{removed} rows removed"))
}

/// Raw TMDB answers of titles whose facts `content_meta` holds. "Not found" stays, so it is not asked again, and so do
/// the seasons (`tmdb_tv_season_*`).
fn raw_tmdb_answers(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    let mut removed = 0;
    for (prefix, from, kind) in [("tmdb_movie_", 12, "movie"), ("tmdb_tv_", 9, "series")] {
        let condition = format!(
            "key GLOB '{prefix}[0-9]*' AND NOT substr(key, {from}) GLOB '*[^0-9]*'
               AND NOT (typeof(value) = 'text' AND value LIKE '%\"_not_found\"%')
               AND EXISTS (SELECT 1 FROM content_meta c WHERE c.id = '{kind}_' || substr(xtream_cache.key, {from}) AND c.enrichedAt IS NOT NULL)"
        );
        removed += delete(c, "xtream_cache", &condition, [])?;
    }
    Ok(format!("{removed} rows removed"))
}

/// Whole-page answers past their time. The time is compared as text in the form Node gives it here, which takes all of
/// today's as well.
fn expired_page_answers(c: &mut Connection, now: u64) -> rusqlite::Result<String> {
    let removed = delete(c, "content_cache", "expiresAt < ?1", [iso(now)])?;
    Ok(format!("{removed} rows removed"))
}

/// Tables no version reads any more.
pub const UNUSED_TABLES: [&str; 3] = ["content_meta_backup", "strm_movies", "strm_series"];

fn unused_tables(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    for table in UNUSED_TABLES {
        c.execute_batch(&format!("DROP TABLE IF EXISTS `{table}`"))?;
    }
    Ok(format!("{} dropped", UNUSED_TABLES.join(", ")))
}

/// Cache values over 2 KB are packed (list_store.rs reads both forms).
fn compress_cache(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    let (mut count, mut before, mut after) = (0u64, 0usize, 0usize);
    let mut done = i64::MIN;
    let mut is_more = true;
    while is_more {
        let t = writing(c)?;
        let mut taken = 0;
        while taken < TURN_BYTES {
            let next = t
                .prepare_cached(
                    "SELECT rowid, value FROM xtream_cache
                     WHERE rowid > ?1 AND typeof(value) = 'text' AND length(value) >= 2048 ORDER BY rowid LIMIT 1",
                )?
                .query_row([done], |r| {
                    let text = String::from_utf8_lossy(r.get_ref(1)?.as_bytes()?).into_owned();
                    Ok((r.get::<_, i64>(0)?, text))
                })
                .optional()?;
            let Some((row, text)) = next else {
                is_more = false;
                break;
            };
            let packed = pack(&text);
            t.prepare_cached("UPDATE xtream_cache SET value = ?1 WHERE rowid = ?2")?
                .execute(params![packed, row])?;
            done = row;
            taken += text.len();
            after += packed.len();
            count += 1;
        }
        before += taken;
        t.commit()?;
    }
    Ok(format!(
        "{count} values compressed, {} MB to {} MB",
        before / 1_048_576,
        after / 1_048_576
    ))
}

/// The table before `people` and `title_people`: a row per person and copy of a title.
pub const OLD_CAST: &str = "content_people";

/// Each person once, and one cast list per title. All of it or nothing.
fn people(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    if !has_table(c, OLD_CAST)? {
        return Ok(format!("no {OLD_CAST} table"));
    }
    let t = writing(c)?;
    // The indexes make seconds of minutes; they go with the table.
    t.execute_batch(
        "CREATE INDEX IF NOT EXISTS tmp_content_people_person ON content_people (tmdbPersonId, id);
         CREATE INDEX IF NOT EXISTS tmp_content_people_content ON content_people (contentId);
         -- The latest name and photo of each TMDB person; names from NFO files by name.
         INSERT OR IGNORE INTO people (tmdbPersonId, name, photo)
         SELECT tmdbPersonId, name,
                CASE WHEN photo LIKE 'https://image.tmdb.org/t/p/w185/%' THEN substr(photo, 32) ELSE photo END
         FROM content_people WHERE id IN (SELECT max(id) FROM content_people WHERE tmdbPersonId IS NOT NULL GROUP BY tmdbPersonId);
         INSERT INTO people (tmdbPersonId, name, photo)
         SELECT NULL, cp.name, max(cp.photo) FROM content_people cp
         WHERE cp.tmdbPersonId IS NULL AND NOT EXISTS (SELECT 1 FROM people p WHERE p.tmdbPersonId IS NULL AND p.name = cp.name)
         GROUP BY cp.name;
         -- One list per title, from one copy that has people.
         DROP TABLE IF EXISTS temp.people_src;
         CREATE TEMP TABLE people_src AS
         SELECT CASE WHEN m.tmdbId IS NOT NULL THEN m.type || ':' || m.tmdbId ELSE m.id END AS titleKey, min(m.id) AS contentId
         FROM content_meta m WHERE m.id IN (SELECT DISTINCT contentId FROM content_people)
         GROUP BY 1;
         INSERT OR IGNORE INTO title_people (titleKey, personId, kind, role, sortOrder)
         SELECT s.titleKey, p.id, cp.kind, cp.role, cp.sortOrder
         FROM people_src s JOIN content_people cp ON cp.contentId = s.contentId
         JOIN people p ON p.tmdbPersonId = cp.tmdbPersonId
         WHERE cp.tmdbPersonId IS NOT NULL;
         INSERT OR IGNORE INTO title_people (titleKey, personId, kind, role, sortOrder)
         SELECT s.titleKey, p.id, cp.kind, cp.role, cp.sortOrder
         FROM people_src s JOIN content_people cp ON cp.contentId = s.contentId
         JOIN people p ON p.tmdbPersonId IS NULL AND p.name = cp.name
         WHERE cp.tmdbPersonId IS NULL;
         DROP TABLE temp.people_src;",
    )?;
    let before = count(&t, OLD_CAST)?;
    t.execute_batch("DROP TABLE content_people")?;
    let (persons, links) = (count(&t, "people")?, count(&t, "title_people")?);
    t.commit()?;
    Ok(format!(
        "{before} rows became {persons} persons and {links} title links"
    ))
}

/// A title carries each tag once: the first is kept, and the index refuses a second.
fn unique_tags(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    let mut removed = 0;
    for table in ["content_genres", "content_countries", "content_themes"] {
        let index = format!("idx_{table}_value_contentId");
        if is_unique(c, table, &index)? {
            // It lets rows without a value or a title repeat.
            removed += repeated_tags(c, table, "(value IS NULL OR contentId IS NULL) AND")?;
            continue;
        }
        let t = writing(c)?;
        removed += repeated_tags(&t, table, "")?;
        t.execute_batch(&format!(
            "DROP INDEX IF EXISTS `{index}`;
             CREATE UNIQUE INDEX `{index}` ON `{table}` (`value`, `contentId`);"
        ))?;
        t.commit()?;
    }
    Ok(format!(
        "{removed} repeated tag rows removed; tag indexes are unique"
    ))
}

fn repeated_tags(c: &Connection, table: &str, only: &str) -> rusqlite::Result<usize> {
    let sql = format!(
        "DELETE FROM `{table}` WHERE {only} EXISTS (SELECT 1 FROM `{table}` b
           WHERE b.contentId IS `{table}`.contentId AND b.value IS `{table}`.value AND b.rowid < `{table}`.rowid)"
    );
    c.execute(&sql, [])
}

/// A title names a person once per kind and role.
fn unique_credits(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    const INDEX: &str = "idx_title_people_title";
    if is_unique(c, "title_people", INDEX)? {
        return Ok("credits are unique already".into());
    }
    let t = writing(c)?;
    // Rows of one title are found by this one; the index that is replaced may be missing.
    t.execute_batch("CREATE INDEX tmp_title_people ON title_people (titleKey, personId)")?;
    let removed = t.execute(
        "DELETE FROM title_people WHERE EXISTS (SELECT 1 FROM title_people b
           WHERE b.titleKey = title_people.titleKey AND b.personId = title_people.personId AND b.kind = title_people.kind
             AND IFNULL(b.role, '') = IFNULL(title_people.role, '') AND b.rowid < title_people.rowid)",
        [],
    )?;
    t.execute_batch(&format!(
        "DROP INDEX tmp_title_people;
         DROP INDEX IF EXISTS `{INDEX}`;
         CREATE UNIQUE INDEX `{INDEX}` ON `title_people` (`titleKey`, `kind`, `personId`, IFNULL(`role`, ''));"
    ))?;
    t.commit()?;
    Ok(format!(
        "{removed} repeated credits removed; credit index is unique"
    ))
}

fn merge_people(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    let merged = merge_name_only(c)?;
    Ok(format!(
        "{merged} name-only persons merged into their TMDB person"
    ))
}

/// Gives the freed pages back to the disk.
fn vacuum(c: &mut Connection, _: u64) -> rusqlite::Result<String> {
    let number = |c: &Connection, name: &str| -> rusqlite::Result<i64> {
        c.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
    };
    let (before, free) = (number(c, "page_count")?, number(c, "freelist_count")?);
    let mb = |pages: i64, size: i64| pages * size / 1_048_576;
    let size = number(c, "page_size")?;
    if free * 10 < before {
        return Ok(format!(
            "{} MB, of which only {} MB are free: left as it is",
            mb(before, size),
            mb(free, size)
        ));
    }
    c.flush_prepared_statement_cache();
    c.execute_batch("PRAGMA temp_store=FILE")?;
    let done = c.execute_batch("VACUUM");
    c.execute_batch("PRAGMA temp_store=MEMORY")?;
    done?;
    // It went through the write-ahead log, which would keep that size.
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    let after = number(c, "page_count")?;
    Ok(format!(
        "file compacted: {} MB to {} MB",
        mb(before, size),
        mb(after, size)
    ))
}
