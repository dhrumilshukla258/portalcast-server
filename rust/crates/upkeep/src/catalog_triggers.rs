//! Change capture for the catalog snapshot (src/content/catalog/changes.ts): SQLite triggers on every
//! catalog table log the changed key in `catalog_changes`, in the same transaction as the write, so no
//! writer has to report a change. One row per key with its latest sequence number; the highest number
//! is the catalog's version.
//!
//! The texts are Node's, letter for letter, so either side finds the other's triggers in place. What is
//! done differently: all of them are dropped and made in one transaction (Node: one statement at a
//! time, and a write in between is logged by none), and nothing is written when they are all there.
//!
//! A trigger deletes the key's row and inserts a new one; it never relies on a conflict clause: SQLite
//! applies the outer statement's inside its triggers.

#![allow(dead_code)] // wired by the lead

use rusqlite::{Connection, TransactionBehavior};
use std::collections::HashMap;

struct Source {
    table: &'static str,
    /// Its name in the log.
    tbl: &'static str,
    /// The key, with `@` for NEW or OLD.
    key: &'static str,
    /// Which rows count, the same way.
    when: Option<&'static str>,
}

const fn source(table: &'static str, tbl: &'static str, key: &'static str) -> Source {
    Source {
        table,
        tbl,
        key,
        when: None,
    }
}

/// changes.ts SOURCES.
const SOURCES: [Source; 10] = [
    source("content_meta", "title", "@.id"),
    source("content_genres", "tags", "@.contentId"),
    source("content_countries", "tags", "@.contentId"),
    source("content_themes", "tags", "@.contentId"),
    source("people", "person", "CAST(@.id AS TEXT)"),
    source("title_people", "credits", "@.titleKey"),
    // Which guide a channel shows (guide_choice.rs) is in no catalog answer.
    Source {
        table: "content_overrides",
        tbl: "override",
        key: "@.item_key",
        when: Some("@.item_key NOT GLOB 'guide_*'"),
    },
    source("genre_overrides", "genre_override", "@.genre_key"),
    source("genres", "genres", "@.id"),
    // Only the category lists, not every cached portal answer.
    Source {
        table: "xtream_cache",
        tbl: "list",
        key: "@.key",
        when: Some("@.key GLOB 'vod_streams_*' OR @.key GLOB 'series_list_*'"),
    },
];

/// changes.ts NOT_SERVED: columns no answer shows. An update of only these is no change.
fn not_served(table: &str) -> &'static [&'static str] {
    match table {
        "content_meta" => &[
            "updatedAt",
            "backdropCheckedAt",
            "omdbCheckedAt",
            "ratingsCheckedAt",
            "detailsCheckedAt",
        ],
        "content_overrides" | "genre_overrides" | "genres" => &["updatedAt"],
        "xtream_cache" => &["expiresAt"],
        _ => &[],
    }
}

/// The log's own table, as Node makes it.
const LOG: &str = "CREATE TABLE IF NOT EXISTS `catalog_changes` (`seq` INTEGER PRIMARY KEY AUTOINCREMENT, `tbl` TEXT NOT NULL, `key` TEXT NOT NULL, `at` INTEGER NOT NULL, UNIQUE (`tbl`, `key`))";
const NOW: &str = "CAST(strftime('%s','now') AS INTEGER) * 1000";

#[derive(Clone, Copy, PartialEq)]
enum Event {
    Insert,
    Update,
    Delete,
}

const EVENTS: [(Event, &str, &str); 3] = [
    (Event::Insert, "INSERT", "insert"),
    (Event::Update, "UPDATE", "update"),
    (Event::Delete, "DELETE", "delete"),
];

/// True when an update changed a column that counts. Read from the table, so a column added later counts.
fn changed(conn: &Connection, table: &str) -> rusqlite::Result<Option<String>> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info(`{table}`)"))?;
    let names = statement.query_map([], |row| row.get::<_, String>(1))?;
    let mut parts = Vec::new();
    for name in names {
        let name = name?;
        if !not_served(table).contains(&name.as_str()) {
            let quoted = format!("\"{}\"", name.replace('"', "\"\""));
            parts.push(format!("OLD.{quoted} IS NOT NEW.{quoted}"));
        }
    }
    Ok((!parts.is_empty()).then(|| format!("({})", parts.join(" OR "))))
}

/// The two statements that log `key`.
fn log(tbl: &str, key: &str, also: Option<&str>) -> String {
    let also = also.map_or(String::new(), |also| format!(" AND {also}"));
    format!(
        "DELETE FROM catalog_changes WHERE tbl = '{tbl}' AND key = {key}{also}; \
         INSERT INTO catalog_changes (tbl, key, at) SELECT '{tbl}', {key}, {NOW} WHERE {key} IS NOT NULL{also};"
    )
}

/// Every trigger: its name, and its text as SQLite keeps it.
fn texts(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut all = Vec::with_capacity(SOURCES.len() * EVENTS.len());
    for source in &SOURCES {
        let changed = changed(conn, source.table)?;
        for (event, word, small) in EVENTS {
            let row = if event == Event::Delete { "OLD" } else { "NEW" };
            let key = source.key.replace('@', row);
            let mut body = log(source.tbl, &key, None);
            if event == Event::Update {
                // Both keys, only when the key itself changed.
                let old = source.key.replace('@', "OLD");
                body.push(' ');
                body.push_str(&log(source.tbl, &old, Some(&format!("{old} IS NOT {key}"))));
            }
            let mut conditions = Vec::new();
            if let Some(when) = source.when {
                conditions.push(format!("({})", when.replace('@', row)));
            }
            if event == Event::Update {
                conditions.extend(changed.clone());
            }
            let when = if conditions.is_empty() {
                String::new()
            } else {
                format!(" WHEN {}", conditions.join(" AND "))
            };
            let table = source.table;
            let name = format!("trg_catalog_{table}_{small}");
            let text = format!(
                "CREATE TRIGGER `{name}` AFTER {word} ON `{table}` FOR EACH ROW{when} BEGIN {body} END"
            );
            all.push((name, text));
        }
    }
    Ok(all)
}

/// The triggers that are missing or not as they should be; empty: every change is logged. Only reads.
pub fn wrong_triggers(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut statement =
        conn.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger'")?;
    let there: HashMap<String, String> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let wanted = texts(conn)?;
    Ok(wanted
        .into_iter()
        .filter(|(name, text)| there.get(name) != Some(text))
        .map(|(name, _)| name)
        .collect())
}

fn has_log(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'catalog_changes'",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|n| n > 0)
}

/// Makes the log and its triggers, or removes both. All or nothing: no other write falls between a
/// trigger's removal and its return, and after an error everything is as it was.
pub fn install_triggers(c: &mut Connection, on: bool) -> rusqlite::Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if on && has_log(&tx)? && wrong_triggers(&tx)?.is_empty() {
        return Ok(());
    }
    for source in &SOURCES {
        for (_, _, small) in EVENTS {
            let table = source.table;
            tx.execute_batch(&format!(
                "DROP TRIGGER IF EXISTS `trg_catalog_{table}_{small}`"
            ))?;
        }
    }
    if on {
        tx.execute_batch(LOG)?;
        for (_, text) in texts(&tx)? {
            tx.execute_batch(&text)?;
        }
    } else {
        tx.execute_batch("DROP TABLE IF EXISTS `catalog_changes`")?;
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        let report = crate::schema::prepare(&conn);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        conn
    }

    fn recorded() -> Value {
        serde_json::from_str(include_str!("../../../tests/cases/catalog-keeper.json")).unwrap()
    }

    fn triggers(conn: &Connection) -> Vec<(String, String)> {
        let mut statement = conn
            .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
            .unwrap();
        let rows = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?)));
        rows.unwrap().map(Result::unwrap).collect()
    }

    #[test]
    fn the_texts_are_nodes() {
        let mut conn = database();
        assert_eq!(wrong_triggers(&conn).unwrap().len(), 30);
        install_triggers(&mut conn, true).unwrap();
        let data = recorded();
        let want: Vec<(String, String)> = data["triggers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                let text = |k: &str| t[k].as_str().unwrap().to_string();
                (text("name"), text("sql"))
            })
            .collect();
        assert_eq!(want.len(), 30);
        assert_eq!(triggers(&conn), want);
        let table: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'catalog_changes'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(Some(table.as_str()), data["logTable"].as_str());
        assert!(wrong_triggers(&conn).unwrap().is_empty());
    }

    /// The version is what every app fetches its screens again for.
    #[test]
    fn a_chosen_guide_is_no_change_of_the_catalog() {
        let mut conn = database();
        install_triggers(&mut conn, true).unwrap();
        let logged = |c: &Connection| {
            c.query_row("SELECT COUNT(*) FROM catalog_changes", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        crate::override_store::choose_guide(&conn, "1", Some("2"), 5).unwrap();
        crate::override_store::choose_guide(&conn, "1", None, 6).unwrap();
        assert!(crate::override_store::own_guide(&conn, "1").unwrap());
        assert_eq!(logged(&conn), 0);
        conn.execute_batch(
            "INSERT INTO content_overrides (item_key, item_type, createdAt, updatedAt) VALUES ('channel_1', 'channel', '', '')",
        )
        .unwrap();
        assert_eq!(logged(&conn), 1);
    }

    #[test]
    fn made_again_only_when_one_is_wrong_and_the_log_stays() {
        let mut conn = database();
        install_triggers(&mut conn, true).unwrap();
        conn.execute_batch("INSERT INTO people (id, name) VALUES (1, 'Ann')")
            .unwrap();
        let schema = |c: &Connection| {
            c.query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let before = schema(&conn);
        install_triggers(&mut conn, true).unwrap();
        assert_eq!(schema(&conn), before, "nothing written");
        conn.execute_batch(
            "DROP TRIGGER trg_catalog_people_update; DROP TRIGGER trg_catalog_genres_insert; \
             CREATE TRIGGER trg_catalog_genres_insert AFTER INSERT ON genres BEGIN SELECT 1; END;",
        )
        .unwrap();
        assert_eq!(
            wrong_triggers(&conn).unwrap(),
            ["trg_catalog_people_update", "trg_catalog_genres_insert"]
        );
        install_triggers(&mut conn, true).unwrap();
        assert!(wrong_triggers(&conn).unwrap().is_empty());
        let logged: i64 = conn
            .query_row("SELECT MAX(seq) FROM catalog_changes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(logged, 1);
        // A new column is one that counts: the trigger that does not know it is wrong.
        conn.execute_batch("ALTER TABLE people ADD COLUMN shoeSize INTEGER")
            .unwrap();
        assert_eq!(
            wrong_triggers(&conn).unwrap(),
            ["trg_catalog_people_update"]
        );
    }

    #[test]
    fn off_removes_everything_and_a_failure_changes_nothing() {
        let mut conn = database();
        install_triggers(&mut conn, true).unwrap();
        install_triggers(&mut conn, false).unwrap();
        assert!(triggers(&conn).is_empty());
        assert!(!has_log(&conn).unwrap());
        install_triggers(&mut conn, true).unwrap();
        // A table that is gone takes its own triggers along; the others stay.
        conn.execute_batch("DROP TABLE title_people").unwrap();
        assert!(install_triggers(&mut conn, true).is_err());
        assert_eq!(triggers(&conn).len(), 27);
        assert!(has_log(&conn).unwrap());
    }
}
