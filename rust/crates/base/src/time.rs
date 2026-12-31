//! Wall-clock times as the Node server writes them.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since 1970, as JavaScript's `Date.now()`.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A request reads the clock when it comes and may then wait: what another one noted meanwhile is this far ahead at most.
const AHEAD_MS: u64 = 60_000;

/// Whether `at` is less than `span` before `now`. A time still to come (the clock was set back since) is
/// not recent: what was kept then is read again, and what waits is due.
pub fn is_within(now: u64, at: u64, span: u64) -> bool {
    at <= now.saturating_add(AHEAD_MS) && now.saturating_sub(at) < span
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

/// Milliseconds since 1970 for a date in exactly the form sequelize_date writes; None for any
/// other text (left to Node, whose Date parsing is wider).
pub fn parse_sequelize_date(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    if b.len() != 30 || !text.is_ascii() || &text[23..] != " +00:00" {
        return None;
    }
    let shape_ok = b.iter().enumerate().all(|(i, c)| match i {
        4 | 7 => *c == b'-',
        10 => *c == b' ',
        13 | 16 => *c == b':',
        19 => *c == b'.',
        0..=22 => c.is_ascii_digit(),
        _ => true,
    });
    if !shape_ok {
        return None;
    }
    let n = |a: usize, z: usize| text[a..z].parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, s, ms) = (n(11, 13)?, n(14, 16)?, n(17, 19)?, n(20, 23)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    // Howard Hinnant's days-from-civil.
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * m2 + 2) / 5 + d - 1;
    let days = era * 146_097 + doe - 719_468;
    let total = ((days * 86_400 + h * 3600 + mi * 60 + s) * 1000) + ms;
    let back = u64::try_from(total).ok()?;
    // A day that does not exist (31 November) would not read back the same.
    (sequelize_date(back) == text).then_some(back)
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
    fn a_time_to_come_is_not_recent() {
        assert!(is_within(100, 100, 10) && is_within(109, 100, 10));
        assert!(!is_within(110, 100, 10));
        // Noted by a request that came a little later, and with a clock that was ahead.
        assert!(is_within(99, 100, 10) && is_within(100, 100 + AHEAD_MS, 10));
        assert!(!is_within(99, 100 + AHEAD_MS, 10));
    }

    #[test]
    fn sequelize_dates_read_back() {
        for ms in [0, 1_733_331_143_123, 4_102_444_800_000] {
            assert_eq!(parse_sequelize_date(&sequelize_date(ms)), Some(ms));
        }
        assert_eq!(parse_sequelize_date("2026-11-31 10:00:00.000 +00:00"), None);
        assert_eq!(parse_sequelize_date("2026-12-04T10:00:00.000Z"), None);
        assert_eq!(parse_sequelize_date("2026-12-04 10:00:00.000 +01:00"), None);
    }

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
