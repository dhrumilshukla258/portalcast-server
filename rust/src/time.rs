//! Wall-clock times as the Node server writes them.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since 1970, as JavaScript's `Date.now()`.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// (year, month, day, hour, minute, second, millisecond) in UTC.
fn civil(ms: u64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let secs = (ms / 1000) as i64;
    let milli = (ms % 1000) as u32;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, rem / 3600, rem / 60 % 60, rem % 60, milli)
}

/// Sequelize's SQLite DATE text: `2026-12-04 16:49:03.123 +00:00` (UTC, its default zone).
/// Stored dates are compared as text, so the format must be exactly this.
pub fn sequelize_date(ms: u64) -> String {
    let (y, mo, d, h, mi, s, ml) = civil(ms);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{ml:03} +00:00")
}

/// JavaScript's `Date.prototype.toISOString()`: `2026-12-04T16:49:03.123Z`.
pub fn iso(ms: u64) -> String {
    let (y, mo, d, h, mi, s, ml) = civil(ms);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ml:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_as_node_writes_them() {
        // new Date(1764867000123).toISOString() === "2025-12-04T16:50:00.123Z"
        assert_eq!(iso(1_764_867_000_123), "2025-12-04T16:50:00.123Z");
        assert_eq!(
            sequelize_date(1_764_867_000_123),
            "2025-12-04 16:50:00.123 +00:00"
        );
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        // A leap day.
        assert_eq!(iso(1_709_208_000_000), "2024-02-29T12:00:00.000Z");
    }
}
