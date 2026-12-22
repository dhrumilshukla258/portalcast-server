//! The database schema, set up here before Node starts (plan, Phase 1). It reaches the state
//! Node's initDB (src/db/index.ts) settles on, recorded in rust/schema/schema.sql by
//! gen-schema.ts from Node itself:
//!
//! - WAL journal (a property of the file).
//! - `user_progress` from before profiles (no `profileId`) is dropped, as Node drops it.
//! - Missing tables are created with Node's exact statements.
//! - Missing columns are added as Node's ensureColumns adds them: `ALTER TABLE .. ADD COLUMN`
//!   with the column's type only.
//! - Missing indexes are created; the indexes Node retired are dropped.
//!
//! Each step stands alone, as in Node: one that fails (a UNIQUE index over duplicate rows) is
//! logged and the rest still run. Node still runs its own steps after this for now; finding
//! nothing left to do, it logs no "Migration: added" lines.

use rusqlite::Connection;
use std::collections::HashSet;

const SCHEMA: &str = include_str!("../../../schema/schema.sql");

/// Indexes Node drops (src/db/index.ts: duplicates of the idx_* ones, or not worth their writes).
const RETIRED_INDEXES: [&str; 9] = [
    "content_meta_group_key",
    "content_meta_enriched_at",
    "content_meta_is_representative",
    "content_genres_value",
    "content_countries_value",
    "content_themes_value",
    "content_genres_is_representative",
    "content_countries_is_representative",
    "content_themes_is_representative",
];

/// What one run did, for the log and the tests.
#[derive(Default, Debug)]
pub struct Report {
    pub changes: Vec<String>,
    pub failures: Vec<String>,
}

struct Statement<'a> {
    kind: &'a str,
    name: String,
    sql: &'a str,
}

/// The statements of schema.sql: `CREATE TABLE` / `CREATE [UNIQUE] INDEX`, one per line.
fn statements() -> Vec<Statement<'static>> {
    SCHEMA
        .lines()
        .filter(|line| line.starts_with("CREATE "))
        .filter_map(|line| {
            let sql = line.strip_suffix(';').unwrap_or(line);
            let kind = if sql.starts_with("CREATE TABLE") {
                "table"
            } else {
                "index"
            };
            let name = sql.split('`').nth(1)?.to_string();
            Some(Statement { kind, name, sql })
        })
        .collect()
}

fn names(conn: &Connection, kind: &str) -> rusqlite::Result<HashSet<String>> {
    let mut statement = conn.prepare("SELECT name FROM sqlite_master WHERE type = ?1")?;
    let rows = statement.query_map([kind], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// (name, declared type) of each column, in order.
fn columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<(String, String)>> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info(`{table}`)"))?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
    })?;
    rows.collect()
}

/// `CREATE INDEX x` -> `CREATE INDEX IF NOT EXISTS x` (Node's own wording for its indexes).
fn if_not_exists(sql: &str) -> String {
    if sql.contains(" IF NOT EXISTS ") {
        return sql.to_string();
    }
    for prefix in ["CREATE UNIQUE INDEX ", "CREATE INDEX "] {
        if let Some(rest) = sql.strip_prefix(prefix) {
            return format!("{prefix}IF NOT EXISTS {rest}");
        }
    }
    sql.to_string()
}

/// Brings the database to schema.sql's state.
pub fn prepare(conn: &Connection) -> Report {
    let mut report = Report::default();
    let mut step = |what: String, result: rusqlite::Result<()>| match result {
        Ok(()) => report.changes.push(what),
        Err(error) => report.failures.push(format!("{what}: {error}")),
    };

    if let Err(error) = conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())) {
        step("journal_mode=WAL".into(), Err(error));
    }

    // Watch history from before profiles cannot be kept (its key has no profile).
    if let Ok(cols) = columns(conn, "user_progress")
        && !cols.is_empty()
        && !cols.iter().any(|(name, _)| name == "profileId")
    {
        step(
            "dropped user_progress without profileId (watch history from before profiles)".into(),
            conn.execute_batch("DROP TABLE `user_progress`"),
        );
    }

    let statements = statements();
    let tables = names(conn, "table").unwrap_or_default();
    // The reference: schema.sql in memory, for each table's columns and types.
    let reference = Connection::open_in_memory().and_then(|r| {
        for s in statements.iter().filter(|s| s.kind == "table") {
            r.execute_batch(s.sql)?;
        }
        Ok(r)
    });
    let reference = match reference {
        Ok(r) => r,
        Err(error) => {
            report.failures.push(format!("schema.sql: {error}"));
            return report;
        }
    };

    for s in statements.iter().filter(|s| s.kind == "table") {
        if !tables.contains(&s.name) {
            step(
                format!("created table {}", s.name),
                conn.execute_batch(s.sql),
            );
            continue;
        }
        let have: HashSet<String> = match columns(conn, &s.name) {
            Ok(cols) => cols.into_iter().map(|(name, _)| name).collect(),
            Err(error) => {
                step(format!("read columns of {}", s.name), Err(error));
                continue;
            }
        };
        for (name, kind) in columns(&reference, &s.name).unwrap_or_default() {
            if have.contains(&name) {
                continue;
            }
            step(
                format!("added {}.{name}", s.name),
                conn.execute_batch(&format!(
                    "ALTER TABLE `{}` ADD COLUMN `{name}` {kind};",
                    s.name
                )),
            );
        }
    }

    let indexes = names(conn, "index").unwrap_or_default();
    for s in statements.iter().filter(|s| s.kind == "index") {
        if !indexes.contains(&s.name) {
            step(
                format!("created index {}", s.name),
                conn.execute_batch(&if_not_exists(s.sql)),
            );
        }
    }
    for name in RETIRED_INDEXES {
        if indexes.contains(name) {
            step(
                format!("dropped index {name}"),
                conn.execute_batch(&format!("DROP INDEX IF EXISTS `{name}`")),
            );
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// The schema as `type name -> sql`, for comparing two databases.
    fn dump(conn: &Connection) -> rusqlite::Result<HashMap<String, String>> {
        let mut statement = conn.prepare(
        "SELECT type || ' ' || name, sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'",
    )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect()
    }

    fn reference() -> HashMap<String, String> {
        statements()
            .into_iter()
            .map(|s| (format!("{} {}", s.kind, s.name), s.sql.to_string()))
            .collect()
    }

    #[test]
    fn an_empty_database_gets_nodes_schema_and_a_second_run_changes_nothing() {
        let conn = Connection::open_in_memory().unwrap();
        let first = prepare(&conn);
        assert!(first.failures.is_empty(), "{:?}", first.failures);
        let mut got = dump(&conn).unwrap();
        // CREATE INDEX statements run with IF NOT EXISTS; SQLite stores them as given.
        for sql in got.values_mut() {
            *sql = sql.replace(" IF NOT EXISTS ", " ");
        }
        let mut want = reference();
        for sql in want.values_mut() {
            *sql = sql.replace(" IF NOT EXISTS ", " ");
        }
        assert_eq!(got, want);
        let second = prepare(&conn);
        assert!(
            second.changes.is_empty() && second.failures.is_empty(),
            "{second:?}"
        );
    }

    #[test]
    fn an_older_database_gets_its_missing_columns_and_indexes() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE `users` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `email` VARCHAR(255));
             INSERT INTO `users` (`email`) VALUES ('a@example.com');
             CREATE TABLE `content_meta` (`id` VARCHAR(255) PRIMARY KEY, `type` VARCHAR(255), `groupKey` VARCHAR(255), `enrichedAt` DATETIME);
             CREATE INDEX `content_meta_group_key` ON `content_meta` (`groupKey`);
             CREATE TABLE `user_progress` (`userId` INTEGER, `mediaId` VARCHAR(255));",
        )
        .unwrap();
        let report = prepare(&conn);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert!(
            report
                .changes
                .contains(&"added users.jellyfinUserId".to_string()),
            "{:?}",
            report.changes
        );
        assert!(
            report
                .changes
                .contains(&"dropped index content_meta_group_key".to_string())
        );
        assert!(
            report
                .changes
                .iter()
                .any(|c| c.starts_with("dropped user_progress"))
        );
        // Rows stay; added columns carry the reference's types.
        let email: String = conn
            .query_row("SELECT email FROM users", [], |r| r.get(0))
            .unwrap();
        assert_eq!(email, "a@example.com");
        let reference = Connection::open_in_memory().unwrap();
        prepare(&reference);
        let got: HashMap<_, _> = columns(&conn, "users").unwrap().into_iter().collect();
        for (name, kind) in columns(&reference, "users").unwrap() {
            assert_eq!(got.get(&name), Some(&kind), "users.{name}");
        }
        assert!(
            names(&conn, "index")
                .unwrap()
                .contains("idx_content_meta_groupKey")
        );
        assert!(prepare(&conn).changes.is_empty());
    }

    #[test]
    fn a_failing_step_does_not_stop_the_others() {
        let conn = Connection::open_in_memory().unwrap();
        prepare(&conn);
        conn.execute_batch(
            "DROP INDEX `idx_content_genres_value_contentId`;
             INSERT INTO content_meta (id, createdAt, updatedAt) VALUES ('m1', '', '');
             INSERT INTO content_genres (contentId, value) VALUES ('m1', 'Drama'), ('m1', 'Drama');
             DROP INDEX `idx_people_name`;",
        )
        .unwrap();
        let report = prepare(&conn);
        assert_eq!(report.failures.len(), 1, "{report:?}");
        assert!(report.failures[0].contains("idx_content_genres_value_contentId"));
        assert_eq!(
            report.changes,
            vec!["created index idx_people_name".to_string()]
        );
    }

    /// Prepares a copy of a real database: `PORTALCAST_SCHEMA_COPY=<file> cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn prepare_a_database_copy() {
        let path = std::env::var("PORTALCAST_SCHEMA_COPY").expect("PORTALCAST_SCHEMA_COPY");
        let conn = crate::db::open(std::path::Path::new(&path)).unwrap();
        let report = prepare(&conn);
        println!("{report:#?}");
        assert!(report.failures.is_empty());
    }
}
