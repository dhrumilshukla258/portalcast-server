//! What the tests of several areas share. Only for tests: the feature `testing`.

use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::Value;
use std::panic::resume_unwind;
use std::path::PathBuf;

/// Where the recorded cases lie (rust/tests/cases), for every crate.
pub fn cases() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/cases"))
}

/// Runs `work(0)` to `work(parts - 1)` at the same time, each in a thread and a runtime of its own, for replays
/// that mostly wait. Gives what each part gives, in order; a part that fails fails the test.
pub fn side_by_side<T, F>(parts: usize, work: impl Fn(usize) -> F + Sync) -> Vec<T>
where
    T: Send,
    F: Future<Output = T>,
{
    std::thread::scope(|scope| {
        let work = &work;
        let run = move |part: usize| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(work(part))
        };
        let running: Vec<_> = (0..parts)
            .map(|part| scope.spawn(move || run(part)))
            .collect();
        running
            .into_iter()
            .map(|part| part.join().unwrap_or_else(|failed| resume_unwind(failed)))
            .collect()
    })
}

fn sql(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::String(s) => Sql::Text(s.clone()),
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Sql::Real(n.as_f64().unwrap()), Sql::Integer),
        // A Buffer as JSON.stringify writes it.
        _ => Sql::Blob(
            v["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_u64().unwrap() as u8)
                .collect(),
        ),
    }
}

/// Rows of Node's tables, as `{table: [row, ...]}`, put into a database made from the schema.
pub fn fill(conn: &Connection, tables: &Value) {
    conn.execute_batch("PRAGMA foreign_keys=OFF; BEGIN")
        .unwrap();
    for (table, rows) in tables.as_object().unwrap() {
        // Dates a recording leaves out, which the schema wants.
        let dated = conn
            .prepare(&format!("SELECT createdAt, updatedAt FROM `{table}`"))
            .is_ok();
        for row in rows.as_array().unwrap() {
            let mut row = row.as_object().unwrap().clone();
            for date in ["createdAt", "updatedAt"].iter().filter(|_| dated) {
                row.entry(*date).or_insert_with(|| "".into());
            }
            let names: Vec<String> = row.keys().map(|k| format!("`{k}`")).collect();
            let marks = vec!["?"; row.len()].join(", ");
            conn.execute(
                &format!(
                    "INSERT INTO `{table}` ({}) VALUES ({marks})",
                    names.join(", ")
                ),
                rusqlite::params_from_iter(row.values().map(sql)),
            )
            .unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
}

/// Where two answers part, with a little of both.
pub fn difference(got: &str, want: &str) -> String {
    let same = got
        .chars()
        .zip(want.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let part = |s: &str| -> String { s.chars().skip(same.saturating_sub(80)).take(240).collect() };
    format!("at {same}\n   got {}\n  Node {}", part(got), part(want))
}

/// A folder of this test's own, removed at its end.
pub struct TempFolder(pub PathBuf);

impl TempFolder {
    pub fn new(name: &str) -> Self {
        let folder =
            crate::db::test_folder().join(format!("pc-images-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        TempFolder(folder)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
