//! Whether the clock agrees with what the database says of the last days (the nightly clean-up in
//! cleanup.rs, and the library, which removes nothing on a clock that may be wrong).

use crate::time::sequelize_date;
use rusqlite::Connection;
use std::collections::BTreeSet;

const DAY_MS: u64 = 24 * 3_600_000;

/// Where the server leaves traces of the days it was used.
pub const TRACES: [(&str, &str); 4] = [
    ("refresh_tokens", "createdAt"),
    ("user_progress", "updatedAt"),
    ("security_events", "createdAt"),
    ("epg_cache", "updatedAt"),
];

/// Whether the clock agrees with what the database says of the last days: something was written yesterday,
/// and on 3 different days of the last 7.
pub fn clock_is_trusted(conn: &Connection, now_ms: u64) -> rusqlite::Result<bool> {
    let now = sequelize_date(now_ms);
    let week = sequelize_date(now_ms.saturating_sub(7 * DAY_MS));
    let yesterday = sequelize_date(now_ms.saturating_sub(DAY_MS));
    let mut days = BTreeSet::new();
    for (table, column) in TRACES {
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT substr({column}, 1, 10) FROM {table} \
             WHERE typeof({column}) = 'text' AND {column} > ?1 AND {column} <= ?2"
        ))?;
        let mut rows = stmt.query([&week, &now])?;
        while let Some(row) = rows.next()? {
            days.insert(row.get::<_, String>(0)?);
        }
    }
    Ok(days.contains(&yesterday[..10]) && days.len() >= 3)
}
