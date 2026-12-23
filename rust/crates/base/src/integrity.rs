//! The nightly data check (src/services/integrity.ts): counts what should never exist, on its own
//! read-only connection, and keeps the report Admin › Overview shows. First of all whether the file itself is sound
//! (SQLite's quick_check): in a damaged one nothing is counted or repaired, and the owner is told (owner_notices.rs).
//!
//! **The repairs stay Node's**: it owns those tables (content/tags.ts removeOrphanTags, content/people.ts
//! mergeNameOnlyPeople). When the counts say something is repairable, `repair` asks Node
//! (front.rs start_jobs), and the counts are read again, exactly as Node's job does.

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// The same five queries as integrity.ts COUNTS, in its order.
const COUNTS: [(&str, &str); 5] = [
    (
        "repeatedTags",
        "SELECT
      (SELECT COUNT(*) - COUNT(DISTINCT contentId || '|' || value) FROM content_genres)
    + (SELECT COUNT(*) - COUNT(DISTINCT contentId || '|' || value) FROM content_countries)
    + (SELECT COUNT(*) - COUNT(DISTINCT contentId || '|' || value) FROM content_themes) AS n",
    ),
    (
        "repeatedCredits",
        "SELECT COUNT(*) - (SELECT COUNT(*) FROM (SELECT 1 FROM title_people GROUP BY titleKey, kind, personId, IFNULL(role, ''))) AS n FROM title_people",
    ),
    (
        "orphanTags",
        "SELECT
      (SELECT COUNT(*) FROM content_genres WHERE contentId NOT IN (SELECT id FROM content_meta))
    + (SELECT COUNT(*) FROM content_countries WHERE contentId NOT IN (SELECT id FROM content_meta))
    + (SELECT COUNT(*) FROM content_themes WHERE contentId NOT IN (SELECT id FROM content_meta)) AS n",
    ),
    (
        "nameOnlyDuplicates",
        "SELECT COUNT(*) AS n FROM people a
    WHERE a.tmdbPersonId IS NULL AND instr(trim(a.name), ' ') > 0
      AND (SELECT COUNT(*) FROM people b WHERE b.name = a.name AND b.tmdbPersonId IS NOT NULL) = 1",
    ),
    (
        "splitTitles",
        "SELECT COUNT(*) AS n FROM (SELECT 1 FROM content_meta WHERE tmdbId IS NOT NULL
    GROUP BY type, tmdbId HAVING COUNT(DISTINCT COALESCE(groupKey, id)) > 1)",
    ),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub repeated_tags: i64,
    pub repeated_credits: i64,
    pub orphan_tags: i64,
    pub name_only_duplicates: i64,
    pub split_titles: i64,
}

/// What the repairs did (Node's answer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Repaired {
    pub orphan_tags: i64,
    pub name_only_duplicates: i64,
}

/// Which repairs Node is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Repair {
    pub orphan_tags: bool,
    pub name_only_duplicates: bool,
}

/// The last run, as integrity.ts IntegrityReport.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub at: String,
    pub issues: i64,
    pub counts: Counts,
    pub repaired: Repaired,
}

impl Report {
    /// The JSON Node's report has, keys in its order.
    pub fn to_json(&self) -> Value {
        json!({
            "at": self.at,
            "issues": self.issues,
            "counts": {
                "repeatedTags": self.counts.repeated_tags,
                "repeatedCredits": self.counts.repeated_credits,
                "orphanTags": self.counts.orphan_tags,
                "nameOnlyDuplicates": self.counts.name_only_duplicates,
                "splitTitles": self.counts.split_titles,
            },
            "repaired": {
                "orphanTags": self.repaired.orphan_tags,
                "nameOnlyDuplicates": self.repaired.name_only_duplicates,
            },
        })
    }
}

/// `Number(row?.n) || 0`: a value that is not a number is 0.
fn number(conn: &Connection, sql: &str) -> rusqlite::Result<i64> {
    let value: Option<rusqlite::types::Value> = conn
        .query_row(sql, [], |r| r.get(0))
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    Ok(match value {
        Some(rusqlite::types::Value::Integer(n)) => n,
        Some(rusqlite::types::Value::Real(x)) if x.is_finite() => x as i64,
        _ => 0,
    })
}

/// The counts, on a read-only connection of their own (a full scan never holds up the others).
pub fn read_counts(database: &Path) -> rusqlite::Result<Counts> {
    let conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    let mut n = [0i64; 5];
    for (slot, (_, sql)) in n.iter_mut().zip(COUNTS) {
        *slot = number(&conn, sql)?;
    }
    Ok(Counts {
        repeated_tags: n[0],
        repeated_credits: n[1],
        orphan_tags: n[2],
        name_only_duplicates: n[3],
        split_titles: n[4],
    })
}

/// The job: count, repair what is safe (Node does), count again. Returns the one-line summary and the
/// report. `now` is milliseconds since 1970.
pub fn run(
    database: &Path,
    now: u64,
    repair: &dyn Fn(Repair) -> Result<Repaired, String>,
) -> Result<(String, Report), String> {
    crate::backup::is_sound(database)?;
    let before = read_counts(database).map_err(|e| e.to_string())?;
    let mut repaired = Repaired::default();
    if before.orphan_tags > 0 || before.name_only_duplicates > 0 {
        let done = repair(Repair {
            orphan_tags: before.orphan_tags > 0,
            name_only_duplicates: before.name_only_duplicates > 0,
        })?;
        repaired = Repaired {
            orphan_tags: if before.orphan_tags > 0 {
                done.orphan_tags
            } else {
                0
            },
            name_only_duplicates: if before.name_only_duplicates > 0 {
                done.name_only_duplicates
            } else {
                0
            },
        };
    }
    let after = if repaired.orphan_tags != 0 || repaired.name_only_duplicates != 0 {
        read_counts(database).map_err(|e| e.to_string())?
    } else {
        before
    };
    let issues = after.repeated_tags
        + after.repeated_credits
        + after.orphan_tags
        + after.name_only_duplicates;
    let summary = format!(
        "{issues} problem(s) left; repaired {} orphan tags, {} duplicate persons; repeated tags {}, repeated credits {}, split titles {} (by design)",
        repaired.orphan_tags,
        repaired.name_only_duplicates,
        after.repeated_tags,
        after.repeated_credits,
        after.split_titles
    );
    let report = Report {
        at: crate::time::iso(now),
        issues,
        counts: after,
        repaired,
    };
    if issues > 0 {
        crate::log(json!({ "event": "integrity", "summary": summary }));
    }
    Ok((summary, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::fill;

    fn recorded() -> Value {
        let path = crate::testing::cases().join("jobs.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Replays what Node's own job gave: the rows before, its summary and report, and the rows after
    /// its repairs (Node's part is played by putting the recorded rows back).
    #[test]
    fn the_report_equals_nodes() {
        let recorded = recorded();
        let cases = recorded["integrity"].as_array().unwrap();
        assert!(cases.len() >= 4);
        for (n, case) in cases.iter().enumerate() {
            let dir =
                crate::db::test_folder().join(format!("pc-integrity-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("database.db");
            let conn = crate::db::for_tests(&file);
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            // The cases with repeats come from a database the unique indexes were missing in.
            conn.execute_batch(
                "DROP INDEX idx_content_genres_value_contentId; DROP INDEX idx_content_countries_value_contentId; \
                 DROP INDEX idx_content_themes_value_contentId; DROP INDEX idx_title_people_title;",
            )
            .unwrap();
            fill(&conn, &case["before"]);
            let asked = std::cell::Cell::new(None);
            let play_node = |what: Repair| {
                asked.set(Some((what.orphan_tags, what.name_only_duplicates)));
                for table in case["after"].as_object().unwrap().keys() {
                    conn.execute_batch(&format!("DELETE FROM `{table}`"))
                        .unwrap();
                }
                fill(&conn, &case["after"]);
                let r = &case["repaired"];
                Ok(Repaired {
                    orphan_tags: r["orphanTags"].as_i64().unwrap(),
                    name_only_duplicates: r["nameOnlyDuplicates"].as_i64().unwrap(),
                })
            };
            let (summary, report) = run(&file, 1_766_398_800_000, &play_node).unwrap();
            assert_eq!(
                summary,
                case["summary"].as_str().unwrap(),
                "{}",
                case["name"]
            );
            let mut json = report.to_json();
            json["at"] = Value::Null;
            assert_eq!(json, case["report"], "{}", case["name"]);
            assert_eq!(asked.get().is_some(), case["asked"].as_bool().unwrap());
            drop(conn);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn nothing_is_repaired_in_a_damaged_database() {
        let dir =
            crate::db::test_folder().join(format!("pc-integrity-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("database.db");
        let conn = crate::db::for_tests(&file);
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        // Something to repair, and a table nobody counts, over many pages.
        conn.execute_batch(
            "PRAGMA foreign_keys=OFF; INSERT INTO content_genres (contentId, value) VALUES ('gone', 'Drama');
             CREATE TABLE much (x);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
             INSERT INTO much SELECT hex(randomblob(2000)) FROM n;",
        )
        .unwrap();
        drop(conn);
        let mut bytes = std::fs::read(&file).unwrap();
        let end = bytes.len();
        bytes[end - 40_000..end - 20_000].fill(0x5a);
        std::fs::write(&file, bytes).unwrap();
        let said = run(&file, 0, &|_| Err("asked to repair".into())).unwrap_err();
        assert!(said.starts_with(crate::backup::DAMAGED), "{said}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_repair_fails_the_job() {
        let dir =
            crate::db::test_folder().join(format!("pc-integrity-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("database.db");
        let conn = crate::db::for_tests(&file);
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys=OFF; INSERT INTO content_genres (contentId, value) VALUES ('gone', 'Drama');")
            .unwrap();
        let said = run(&file, 0, &|_| Err("Node is not there".into()));
        assert_eq!(said.unwrap_err(), "Node is not there");
        // Nothing to repair: Node is not asked.
        conn.execute_batch("DELETE FROM content_genres").unwrap();
        let (summary, report) = run(&file, 0, &|_| Err("asked".into())).unwrap();
        assert!(
            summary.starts_with("0 problem(s) left; repaired 0 orphan tags, 0 duplicate persons;")
        );
        assert_eq!(report.at, "1970-01-01T00:00:00.000Z");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
