//! The database Node and Rust share (src/infra/paths.ts). Rust sets up its schema before Node
//! starts (schema.rs), opens it with Node's connection settings and writes the tables whose
//! area has moved here (today: security_events).

use rusqlite::{Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The database file, resolved as src/infra/paths.ts does: `SQLITE_DB_PATH` (a file, or a
/// folder holding database.db), else an existing database.db / database.sqlite in the working
/// folder, else database.db there.
pub fn database_path() -> PathBuf {
    if let Some(raw) = std::env::var_os("SQLITE_DB_PATH").filter(|v| !v.is_empty()) {
        let resolved = std::path::absolute(Path::new(&raw)).unwrap_or_else(|_| PathBuf::from(&raw));
        if resolved.is_dir() {
            return resolved.join("database.db");
        }
        return resolved;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    for name in ["database.db", "database.sqlite"] {
        let candidate = cwd.join(name);
        if candidate.exists() {
            return candidate;
        }
    }
    cwd.join("database.db")
}

/// Opens the database with Node's per-connection settings: a 5 s busy wait (Node writes too),
/// a 32 MB page cache, a 256 MB memory map, NORMAL sync under WAL and in-memory temp tables.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(
        "PRAGMA cache_size=-32768; PRAGMA mmap_size=268435456; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;",
    )?;
    Ok(conn)
}

/// The active profile's id, as overrides.ts and storage.ts read it.
pub fn active_profile(conn: &Connection) -> Option<Option<i64>> {
    conn.query_row(
        "SELECT id FROM config_profiles WHERE isActive = 1 LIMIT 1",
        [],
        |r| r.get(0),
    )
    .optional()
    .ok()
}

/// A test's database: it need not survive a crash, so no write waits for the disk.
#[cfg(any(test, feature = "testing"))]
pub fn for_tests(path: impl AsRef<Path>) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA synchronous=OFF").unwrap();
    conn
}

/// Where tests make their folders: in memory where the system has such a place, so that hundreds of
/// small databases reach no disk.
#[cfg(any(test, feature = "testing"))]
pub fn test_folder() -> PathBuf {
    let memory = PathBuf::from("/dev/shm");
    if memory.is_dir() {
        memory
    } else {
        std::env::temp_dir()
    }
}
