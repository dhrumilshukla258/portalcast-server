//! The server's local time, as Node's `Date` has it (jobs.ts nextDueFor uses `setHours` and `setDate`):
//! the zone comes from `TZ` and the system's zone files (on Windows from its registry), no crate.
//!
//! **Where the zone comes from**, as Node's ICU does:
//! - `TZ` set: a zone name (`Europe/London`, a leading `:` is dropped), read from the first of the system's
//!   zone folders that has it (`ZONEINFO`, `/usr/share/zoneinfo`, `/usr/share/lib/zoneinfo`,
//!   `/usr/lib/zoneinfo`, `/var/db/timezone/zoneinfo` (macOS), `/etc/zoneinfo`). `UTC`, an empty `TZ` and a
//!   name no folder has (a wrong one) are UTC, as in Node.
//! - `TZ` as a rule (`IST-5:30`, `EST5EDT,M3.2.0,M11.1.0`) that no folder has as a file: not known.
//! - `TZ` not set: the file `/etc/localtime`, else UTC. On Windows the PC's own zone (local_time/windows.rs).
//! - **Not known** (an `Err`, and Rust then runs no job, Node keeps them all): no zone folder at all for a
//!   zone that is not UTC: a container without `tzdata`, where Node's own ICU still knows the zone, and
//!   Windows with `TZ` set, which needs the folder of an IANA zone database in `ZONEINFO` (for example
//!   from the `tzdata` of any Linux, or the `tzdata` Python package).
//! - **Without Node** there is nobody to leave it to: what is not known is the PC's own zone on Windows, else its
//!   distance from UTC, else UTC. A line in the log says so once (`nearest`); a zone never keeps the server from starting.
//!
//! A zone file is TZif (version 1 to 4): its transitions, then the POSIX rule in its footer for the
//! years after the last one (modern files hold only a few transitions and rely on it).
//!
//! **The day's due time as JavaScript has it** (`next_daily`): `setHours(h, 0, 0, 0)` on the local day;
//! a time the clock skips (spring forward) is read with the offset from before the change (so 02:00 is
//! 03:00); a time that comes twice (fall back) is the first one. Past it, `setDate(getDate() + 1)` keeps
//! the *local time of day of that first answer*: after a skipped hour the next day is 03:00, as in Node.

use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
mod windows;

const DAY_S: i64 = 86_400;

// ── civil dates ─────────────────────────────────────────────────────────────────

/// Days since 1970-01-01 of a date (Howard Hinnant's days-from-civil); months outside 1..=12 roll over.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y + (m - 1).div_euclid(12);
    let m = (m - 1).rem_euclid(12) + 1;
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * m2 + 2) / 5;
    era * 146_097 + doe - 719_468 + d - 1
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn month_length(y: i64, m: i64) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// A local date and time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub milli: i64,
}

// ── POSIX rules (the footer of a zone file) ────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
enum Day {
    /// Month, week (5 = last), weekday (0 = Sunday).
    Month(i64, i64, i64),
    /// 1..=365, February 29 not counted.
    Julian(i64),
    /// 0..=365, February 29 counted.
    Zero(i64),
}

#[derive(Clone, Debug, PartialEq)]
struct Change {
    day: Day,
    /// Seconds after local midnight (may be negative or over 24 h).
    time: i64,
}

#[derive(Clone, Debug, PartialEq)]
struct Summer {
    /// Seconds east of UTC.
    offset: i64,
    start: Change,
    end: Change,
}

#[derive(Clone, Debug, PartialEq)]
struct Posix {
    offset: i64,
    summer: Option<Summer>,
}

struct Cursor<'a> {
    text: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        let is = self.peek() == Some(c);
        if is {
            self.at += 1;
        }
        is
    }

    fn number(&mut self) -> Option<i64> {
        let from = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        std::str::from_utf8(&self.text[from..self.at])
            .ok()?
            .parse()
            .ok()
    }

    fn name(&mut self) -> Option<()> {
        if self.eat(b'<') {
            while self.peek()? != b'>' {
                self.at += 1;
            }
            self.at += 1;
            return Some(());
        }
        let from = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.at += 1;
        }
        (self.at - from >= 3).then_some(())
    }

    /// `[+-]hh[:mm[:ss]]` in seconds.
    fn clock(&mut self) -> Option<i64> {
        let sign = if self.eat(b'-') {
            -1
        } else {
            self.eat(b'+');
            1
        };
        let mut secs = self.number()? * 3600;
        if self.eat(b':') {
            secs += self.number()? * 60;
            if self.eat(b':') {
                secs += self.number()?;
            }
        }
        Some(sign * secs)
    }

    fn change(&mut self) -> Option<Change> {
        let day = if self.eat(b'M') {
            let m = self.number()?;
            self.eat(b'.').then_some(())?;
            let w = self.number()?;
            self.eat(b'.').then_some(())?;
            let d = self.number()?;
            ((1..=12).contains(&m) && (1..=5).contains(&w) && (0..=6).contains(&d))
                .then_some(Day::Month(m, w, d))?
        } else if self.eat(b'J') {
            let n = self.number()?;
            (1..=365).contains(&n).then_some(Day::Julian(n))?
        } else {
            let n = self.number()?;
            (0..=365).contains(&n).then_some(Day::Zero(n))?
        };
        let time = if self.eat(b'/') { self.clock()? } else { 7200 };
        Some(Change { day, time })
    }
}

impl Posix {
    fn parse(text: &str) -> Option<Posix> {
        let mut c = Cursor {
            text: text.as_bytes(),
            at: 0,
        };
        c.name()?;
        let offset = -c.clock()?;
        if c.peek().is_none() {
            return Some(Posix {
                offset,
                summer: None,
            });
        }
        c.name()?;
        let summer_offset = if matches!(c.peek(), Some(b',') | None) {
            offset + 3600
        } else {
            -c.clock()?
        };
        let (start, end) = if c.eat(b',') {
            let start = c.change()?;
            c.eat(b',').then_some(())?;
            (start, c.change()?)
        } else {
            // POSIX's own default: the United States' rule.
            (
                Change {
                    day: Day::Month(3, 2, 0),
                    time: 7200,
                },
                Change {
                    day: Day::Month(11, 1, 0),
                    time: 7200,
                },
            )
        };
        c.peek().is_none().then_some(Posix {
            offset,
            summer: Some(Summer {
                offset: summer_offset,
                start,
                end,
            }),
        })
    }

    /// A change's local seconds since 1970 in a year.
    fn local_seconds(change: &Change, year: i64) -> i64 {
        let jan1 = days_from_civil(year, 1, 1);
        let day = match change.day {
            Day::Julian(n) => jan1 + n - 1 + i64::from(is_leap(year) && n >= 60),
            Day::Zero(n) => jan1 + n,
            Day::Month(m, w, d) => {
                let first = days_from_civil(year, m, 1);
                let weekday = (first + 4).rem_euclid(7);
                let mut day = first + (d - weekday).rem_euclid(7) + (w - 1) * 7;
                while day >= first + month_length(year, m) {
                    day -= 7;
                }
                day
            }
        };
        day * DAY_S + change.time
    }

    fn offset_at(&self, utc: i64) -> i64 {
        let year = civil_from_days((utc + self.offset).div_euclid(DAY_S)).0;
        self.in_year(utc, year)
    }

    /// The same by the changes of this year.
    fn in_year(&self, utc: i64, year: i64) -> i64 {
        let Some(summer) = &self.summer else {
            return self.offset;
        };
        let start = Self::local_seconds(&summer.start, year) - self.offset;
        let end = Self::local_seconds(&summer.end, year) - summer.offset;
        let is_summer = if start < end {
            start <= utc && utc < end
        } else {
            !(end <= utc && utc < start)
        };
        if is_summer {
            summer.offset
        } else {
            self.offset
        }
    }
}

// ── the zone ────────────────────────────────────────────────────────────────────

/// A time zone: what the clock on the wall says at each moment.
#[derive(Clone, Debug)]
pub struct Zone {
    /// Seconds since 1970 of each change, ascending.
    changes: Vec<i64>,
    /// Which of `kinds` holds from each change.
    which: Vec<usize>,
    /// Seconds east of UTC; the first is the one before any change.
    kinds: Vec<i64>,
    /// The rule for the time after the last change.
    rule: Option<Posix>,
}

impl Zone {
    pub fn utc() -> Zone {
        Zone {
            changes: Vec::new(),
            which: Vec::new(),
            kinds: vec![0],
            rule: None,
        }
    }

    /// A zone from its changes: `before` holds until the first, then each `(at, offset)`. For tests.
    #[cfg(any(test, feature = "testing"))]
    pub fn from_changes(before: i64, changes: &[(i64, i64)]) -> Zone {
        let mut kinds = vec![before];
        let mut which = Vec::new();
        for (_, offset) in changes {
            let at = kinds.iter().position(|k| k == offset).unwrap_or_else(|| {
                kinds.push(*offset);
                kinds.len() - 1
            });
            which.push(at);
        }
        Zone {
            changes: changes.iter().map(|(at, _)| *at).collect(),
            which,
            kinds,
            rule: None,
        }
    }

    /// The contents of a TZif file.
    pub fn from_tzif(bytes: &[u8]) -> Option<Zone> {
        fn be(bytes: &[u8], at: usize, n: usize) -> Option<i64> {
            let part = bytes.get(at..at + n)?;
            let mut v = if part[0] & 0x80 != 0 { -1i64 } else { 0 };
            for b in part {
                v = (v << 8) | i64::from(*b);
            }
            Some(v)
        }
        if bytes.get(..4)? != b"TZif" {
            return None;
        }
        let version = *bytes.get(4)?;
        let counts = |start: usize| -> Option<[usize; 6]> {
            let mut c = [0usize; 6];
            for (i, slot) in c.iter_mut().enumerate() {
                *slot = usize::try_from(be(bytes, start + 20 + i * 4, 4)?).ok()?;
            }
            Some(c)
        };
        // utc flags, standard flags, leap seconds, changes, kinds, abbreviation letters.
        let size = |c: &[usize; 6], time: usize| {
            c[3] * time + c[3] + c[4] * 6 + c[5] + c[2] * (time + 4) + c[1] + c[0]
        };
        let first = counts(0)?;
        let (start, c, time) = if version >= b'2' {
            let start = 44 + size(&first, 4);
            (start, counts(start)?, 8)
        } else {
            (0, first, 4)
        };
        let mut at = start + 44;
        let mut changes = Vec::with_capacity(c[3]);
        for i in 0..c[3] {
            changes.push(be(bytes, at + i * time, time)?);
        }
        at += c[3] * time;
        let which: Vec<usize> = bytes
            .get(at..at + c[3])?
            .iter()
            .map(|b| usize::from(*b))
            .collect();
        at += c[3];
        let mut kinds = Vec::with_capacity(c[4]);
        for i in 0..c[4] {
            kinds.push(be(bytes, at + i * 6, 4)?);
        }
        at += c[4] * 6 + c[5] + c[2] * (time + 4) + c[1] + c[0];
        if kinds.is_empty() || which.iter().any(|k| *k >= kinds.len()) {
            return None;
        }
        let rule = if version >= b'2' && bytes.get(at) == Some(&b'\n') {
            let rest = &bytes[at + 1..];
            let end = rest.iter().position(|b| *b == b'\n')?;
            let text = std::str::from_utf8(&rest[..end]).ok()?;
            if text.is_empty() {
                None
            } else {
                Some(Posix::parse(text)?)
            }
        } else {
            None
        };
        Some(Zone {
            changes,
            which,
            kinds,
            rule,
        })
    }

    /// The zone of a name in one of the folders; None when none has it.
    pub fn named(name: &str, folders: &[PathBuf]) -> Option<Zone> {
        let name = name.strip_prefix(':').unwrap_or(name);
        let plain = !name.is_empty()
            && !name.starts_with('/')
            && name.split('/').all(|part| {
                !part.is_empty()
                    && part != ".."
                    && part != "."
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
            });
        if !plain {
            return None;
        }
        folders.iter().find_map(|folder| {
            let bytes = std::fs::read(folder.join(name)).ok()?;
            Zone::from_tzif(&bytes)
        })
    }

    /// Where Node's zone comes from (see the top). Err: Rust cannot tell what Node's time is; never without Node.
    pub fn system() -> Result<Zone, String> {
        let found = Zone::of(std::env::var("TZ").ok().as_deref(), &zone_folders());
        Zone::or_nearest(found, crate::env_file::is_alone(), |why| {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                let event = serde_json::json!({ "event": "time_zone_unknown", "why": why });
                crate::log::say(crate::log::Level::Warn, event);
            });
            Zone::nearest()
        })
    }

    fn or_nearest(
        found: Result<Zone, String>,
        is_alone: bool,
        nearest: impl FnOnce(&str) -> Zone,
    ) -> Result<Zone, String> {
        match found {
            Err(why) if is_alone => Ok(nearest(&why)),
            found => found,
        }
    }

    /// The server's zone, for anything done at an hour of its day.
    pub fn here() -> Zone {
        Zone::system().unwrap_or_else(|_| Zone::nearest())
    }

    /// Only for when the right one is not known: UTC, but on Windows. The server's own is `here`.
    pub fn nearest() -> Zone {
        #[cfg(windows)]
        if let Some(zone) = windows::of_this_pc()
            .ok()
            .or_else(windows::by_bias_of_this_pc)
        {
            return zone;
        }
        Zone::utc()
    }

    /// The same with another `TZ` than this program's, and other folders.
    pub fn of(tz: Option<&str>, folders: &[PathBuf]) -> Result<Zone, String> {
        #[cfg(windows)]
        if tz.is_none() {
            return windows::of_this_pc();
        }
        Zone::from_environment(tz, folders, Path::new("/etc/localtime"))
    }

    pub fn from_environment(
        tz: Option<&str>,
        folders: &[PathBuf],
        localtime: &Path,
    ) -> Result<Zone, String> {
        let Some(tz) = tz else {
            if cfg!(windows) {
                return Err("Windows has no such file".into());
            }
            return Ok(std::fs::read(localtime)
                .ok()
                .and_then(|bytes| Zone::from_tzif(&bytes))
                .unwrap_or_else(Zone::utc));
        };
        let name = tz.strip_prefix(':').unwrap_or(tz);
        if name.is_empty() || matches!(name, "UTC" | "Etc/UTC" | "UCT" | "Z" | "Zulu") {
            return Ok(Zone::utc());
        }
        if let Some(zone) = Zone::named(name, folders) {
            return Ok(zone);
        }
        if name.contains(|c: char| c.is_ascii_digit() || matches!(c, ':' | ',' | '<')) {
            return Err(format!("{name} is not the name of a zone"));
        }
        // A folder that exists and does not have the name: a wrong name, which is UTC for Node too.
        // No folder at all: Node's own ICU may know it and this cannot.
        if folders.iter().any(|f| f.is_dir()) {
            Ok(Zone::utc())
        } else {
            Err(format!(
                "no zone files to read {name} from: install tzdata or set ZONEINFO"
            ))
        }
    }

    /// Seconds east of UTC at a moment (seconds since 1970).
    pub fn offset(&self, utc: i64) -> i64 {
        let Some(last) = self.changes.last() else {
            return self
                .rule
                .as_ref()
                .map_or(self.kinds[0], |r| r.offset_at(utc));
        };
        if utc < self.changes[0] {
            return self.kinds[0];
        }
        if utc >= *last
            && let Some(rule) = &self.rule
        {
            return rule.offset_at(utc);
        }
        let n = self.changes.partition_point(|c| *c <= utc);
        self.kinds[self.which[n - 1]]
    }

    /// The local date and time at a moment (milliseconds since 1970).
    pub fn fields(&self, utc_ms: i64) -> Local {
        let secs = utc_ms.div_euclid(1000);
        let milli = utc_ms.rem_euclid(1000);
        let local = secs + self.offset(secs);
        let (year, month, day) = civil_from_days(local.div_euclid(DAY_S));
        let of_day = local.rem_euclid(DAY_S);
        Local {
            year,
            month,
            day,
            hour: of_day / 3600,
            minute: of_day / 60 % 60,
            second: of_day % 60,
            milli,
        }
    }

    /// The moment (milliseconds) for a local date and time, as JavaScript reads it: a time that comes
    /// twice is the first, a time that is skipped is read with the offset from before.
    pub fn to_utc(&self, local: Local) -> i64 {
        let days = days_from_civil(local.year, local.month, local.day);
        let secs = days * DAY_S + local.hour * 3600 + local.minute * 60 + local.second;
        self.resolve(secs) * 1000 + local.milli
    }

    fn resolve(&self, local_secs: i64) -> i64 {
        let before = self.offset(local_secs - DAY_S);
        let after = self.offset(local_secs + DAY_S);
        [before, after]
            .into_iter()
            .map(|o| local_secs - o)
            .filter(|u| self.offset(*u) == local_secs - *u)
            .min()
            // Skipped: the offset from before the change.
            .unwrap_or(local_secs - before)
    }

    /// jobs.ts `nextDueFor` for a job that runs every day at `hour`: the next time the local clock says
    /// `hour`:00 after `from` (milliseconds since 1970).
    pub fn next_daily(&self, hour: i64, from: i64) -> i64 {
        let now = self.fields(from);
        let first = self.to_utc(Local {
            hour,
            minute: 0,
            second: 0,
            milli: 0,
            ..now
        });
        if first > from {
            return first;
        }
        // setDate(getDate() + 1): the day after, at the local time of day the first answer has.
        let kept = self.fields(first);
        self.to_utc(Local {
            day: kept.day + 1,
            ..kept
        })
    }
}

/// The folders zone files are looked for in, in order.
pub fn zone_folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Some(own) = std::env::var_os("ZONEINFO").filter(|v| !v.is_empty()) {
        folders.push(PathBuf::from(own));
    }
    for fixed in [
        "/usr/share/zoneinfo",
        "/usr/share/lib/zoneinfo",
        "/usr/lib/zoneinfo",
        "/var/db/timezone/zoneinfo",
        "/etc/zoneinfo",
    ] {
        folders.push(PathBuf::from(fixed));
    }
    folders
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const H: i64 = 3_600_000;

    fn at(y: i64, mo: i64, d: i64, h: i64, mi: i64) -> i64 {
        days_from_civil(y, mo, d) * 86_400_000 + h * H + mi * 60_000
    }

    fn local(y: i64, mo: i64, d: i64, h: i64) -> Local {
        Local {
            year: y,
            month: mo,
            day: d,
            hour: h,
            minute: 0,
            second: 0,
            milli: 0,
        }
    }

    /// New York as a rule alone, and London.
    fn zone_of(rule: &str, std: i64) -> Zone {
        Zone {
            changes: Vec::new(),
            which: Vec::new(),
            kinds: vec![std],
            rule: Some(Posix::parse(rule).unwrap()),
        }
    }

    #[test]
    fn posix_rules_read() {
        let p = Posix::parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        assert_eq!(p.offset, 3600);
        let s = p.summer.unwrap();
        assert_eq!(s.offset, 7200);
        assert_eq!(s.end.time, 10_800);
        assert_eq!(s.start.day, Day::Month(3, 5, 0));
        let p = Posix::parse("<+0530>-5:30").unwrap();
        assert_eq!((p.offset, p.summer), (19_800, None));
        let p = Posix::parse("<-0330>3:30<-0230>,M3.2.0,M11.1.0").unwrap();
        assert_eq!((p.offset, p.summer.unwrap().offset), (-12_600, -9_000));
        let p = Posix::parse("IST-1GMT0,M10.5.0,M3.5.0/1").unwrap();
        assert_eq!(p.summer.unwrap().offset, 0);
        assert!(Posix::parse("garbage").is_none());
        assert!(Posix::parse("EST5EDT,M13.1.0,M11.1.0").is_none());
    }

    #[test]
    fn a_rule_gives_the_clock_of_each_season() {
        let ny = zone_of("EST5EDT,M3.2.0,M11.1.0", -18_000);
        // 2026: March 8 and November 1.
        let off = |ms: i64| ny.offset(ms / 1000);
        assert_eq!(off(at(2026, 3, 8, 6, 59)), -18_000);
        assert_eq!(off(at(2026, 3, 8, 7, 0)), -14_400);
        assert_eq!(off(at(2026, 11, 1, 5, 59)), -14_400);
        assert_eq!(off(at(2026, 11, 1, 6, 0)), -18_000);
        // The south: summer over the new year.
        let sy = zone_of("AEST-10AEDT,M10.1.0,M4.1.0/3", 36_000);
        let off = |ms: i64| sy.offset(ms / 1000);
        assert_eq!(off(at(2026, 1, 1, 0, 0)), 39_600);
        assert_eq!(off(at(2026, 7, 1, 0, 0)), 36_000);
        assert_eq!(off(at(2026, 12, 31, 23, 0)), 39_600);
        // Lord Howe: half an hour of summer.
        let lh = zone_of("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0", 37_800);
        assert_eq!(lh.offset(at(2026, 1, 1, 0, 0) / 1000), 39_600);
        assert_eq!(lh.offset(at(2026, 7, 1, 0, 0) / 1000), 37_800);
    }

    #[test]
    fn the_hour_in_a_zone_with_a_gap_and_a_repeat() {
        let ny = zone_of("EST5EDT,M3.2.0,M11.1.0", -18_000);
        // March 8 2026 02:00 does not exist; read with the offset from before, it is 03:00 EDT.
        let skipped = ny.to_utc(local(2026, 3, 8, 2));
        assert_eq!(skipped, at(2026, 3, 8, 7, 0));
        assert_eq!(ny.fields(skipped).hour, 3);
        // November 1 01:00 comes twice: the first (EDT).
        assert_eq!(ny.to_utc(local(2026, 11, 1, 1)), at(2026, 11, 1, 5, 0));
        // An ordinary day.
        assert_eq!(ny.to_utc(local(2026, 6, 1, 4)), at(2026, 6, 1, 8, 0));
    }

    #[test]
    fn the_next_due_time_as_node_has_it() {
        let ny = zone_of("EST5EDT,M3.2.0,M11.1.0", -18_000);
        // Before 04:00: today. After: tomorrow.
        assert_eq!(ny.next_daily(4, at(2026, 6, 1, 7, 0)), at(2026, 6, 1, 8, 0));
        assert_eq!(ny.next_daily(4, at(2026, 6, 1, 8, 0)), at(2026, 6, 2, 8, 0));
        // Saturday March 7 05:00 EST for 02:00: Sunday's 02:00 is skipped, so 03:00 EDT.
        assert_eq!(
            ny.next_daily(2, at(2026, 3, 7, 10, 0)),
            at(2026, 3, 8, 7, 0)
        );
        // From Sunday 04:00 EDT (past the skipped 03:00): setDate keeps 03:00, Node's own habit.
        assert_eq!(ny.next_daily(2, at(2026, 3, 8, 8, 0)), at(2026, 3, 9, 7, 0));
        // The night the clock goes back: 01:00 comes twice, the first one counts.
        assert_eq!(
            ny.next_daily(1, at(2026, 10, 31, 12, 0)),
            at(2026, 11, 1, 5, 0)
        );
    }

    #[test]
    fn half_hour_zones() {
        let kolkata = Zone::from_changes(19_800, &[]);
        assert_eq!(
            kolkata.next_daily(4, at(2026, 12, 21, 20, 0)),
            at(2026, 12, 21, 22, 30)
        );
        assert_eq!(
            kolkata.next_daily(4, at(2026, 12, 22, 0, 0)),
            at(2026, 12, 22, 22, 30)
        );
        let kathmandu = Zone::from_changes(20_700, &[]);
        assert_eq!(
            kathmandu.next_daily(0, at(2026, 12, 22, 0, 0)),
            at(2026, 12, 22, 18, 15)
        );
        let st_johns = Zone::from_changes(-12_600, &[]);
        assert_eq!(
            st_johns.next_daily(4, at(2026, 12, 22, 0, 0)),
            at(2026, 12, 22, 7, 30)
        );
    }

    /// A TZif v2 file made by hand: one change (2026-03-08 07:00 UTC, EST to EDT) and a footer.
    fn tzif(footer: &str) -> Vec<u8> {
        let mut v = Vec::new();
        let header = |v: &mut Vec<u8>, time: usize| {
            v.extend_from_slice(b"TZif2");
            v.extend_from_slice(&[0; 15]);
            for n in [0u32, 0, 0, 1, 2, 8] {
                v.extend_from_slice(&n.to_be_bytes());
            }
            let _ = time;
        };
        let body = |v: &mut Vec<u8>, time: usize| {
            let change = at(2026, 3, 8, 7, 0) / 1000;
            if time == 4 {
                v.extend_from_slice(&(change as i32).to_be_bytes());
            } else {
                v.extend_from_slice(&change.to_be_bytes());
            }
            v.push(1);
            for (off, dst, ab) in [(-18_000i32, 0u8, 0u8), (-14_400, 1, 4)] {
                v.extend_from_slice(&off.to_be_bytes());
                v.push(dst);
                v.push(ab);
            }
            v.extend_from_slice(b"EST\0EDT\0");
        };
        header(&mut v, 4);
        body(&mut v, 4);
        header(&mut v, 8);
        body(&mut v, 8);
        v.extend_from_slice(format!("\n{footer}\n").as_bytes());
        v
    }

    #[test]
    fn a_zone_file_is_read() {
        let zone = Zone::from_tzif(&tzif("EST5EDT,M3.2.0,M11.1.0")).unwrap();
        let off = |ms: i64| zone.offset(ms / 1000);
        assert_eq!(off(at(2026, 1, 1, 0, 0)), -18_000);
        assert_eq!(off(at(2026, 3, 8, 7, 0)), -14_400);
        // After its last change the footer's rule says.
        assert_eq!(off(at(2026, 11, 1, 6, 0)), -18_000);
        assert_eq!(off(at(2027, 7, 1, 0, 0)), -14_400);
        // Without a footer the last change goes on.
        let flat = Zone::from_tzif(&tzif("")).unwrap();
        assert_eq!(flat.offset(at(2027, 1, 1, 0, 0) / 1000), -14_400);
        assert!(Zone::from_tzif(b"nothing").is_none());
        assert!(Zone::from_tzif(&tzif("EST5EDT")[..60]).is_none());
    }

    #[test]
    fn where_the_zone_comes_from() {
        let dir = crate::db::test_folder().join(format!("pc-zones-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("America")).unwrap();
        std::fs::write(dir.join("America/New_York"), tzif("EST5EDT,M3.2.0,M11.1.0")).unwrap();
        let folders = vec![dir.clone()];
        let nowhere = dir.join("no-localtime");
        let ny = |tz: Option<&str>| Zone::from_environment(tz, &folders, &nowhere);
        let summer = at(2026, 7, 1, 12, 0) / 1000;
        assert_eq!(
            ny(Some("America/New_York")).unwrap().offset(summer),
            -14_400
        );
        assert_eq!(
            ny(Some(":America/New_York")).unwrap().offset(summer),
            -14_400
        );
        // Wrong, empty, UTC and odd names: UTC.
        for tz in [
            "Nowhere/City",
            "",
            "UTC",
            "../etc/passwd",
            "/etc/localtime",
            "America//New_York",
        ] {
            assert_eq!(ny(Some(tz)).unwrap().offset(summer), 0, "{tz}");
        }
        // A rule is no name; what a folder has under such a name is.
        for tz in [
            "IST-5:30",
            "EST5EDT",
            "UTC+3",
            "<+03>-3",
            "CET-1CEST,M3.5.0,M10.5.0/3",
        ] {
            assert!(ny(Some(tz)).is_err(), "{tz}");
        }
        std::fs::write(dir.join("EST5EDT"), tzif("EST5EDT,M3.2.0,M11.1.0")).unwrap();
        assert_eq!(ny(Some("EST5EDT")).unwrap().offset(summer), -14_400);
        // The system's own file when TZ is missing (not on Windows).
        std::fs::write(dir.join("localtime"), tzif("EST5EDT,M3.2.0,M11.1.0")).unwrap();
        let own = Zone::from_environment(None, &folders, &dir.join("localtime"));
        if cfg!(windows) {
            assert!(own.is_err());
        } else {
            assert_eq!(own.unwrap().offset(summer), -14_400);
            assert_eq!(ny(None).unwrap().offset(summer), 0);
        }
        // No folder at all and a zone that is not UTC: not known.
        let none = vec![dir.join("not-there")];
        assert!(Zone::from_environment(Some("Asia/Kolkata"), &none, &nowhere).is_err());
        assert!(Zone::from_environment(Some("UTC"), &none, &nowhere).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `here` reads this program's own `TZ`, so it is asked in a program of its own: this test, started again.
    #[test]
    fn here_is_the_zone_the_server_was_given() {
        const AGAIN: &str = "PORTALCAST_TEST_ZONE_HERE";
        if std::env::var_os(AGAIN).is_some() {
            assert_eq!(Zone::here().offset(at(2026, 7, 1, 12, 0) / 1000), -14_400);
            return;
        }
        let dir = crate::db::test_folder().join(format!("pc-zone-here-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Test")).unwrap();
        std::fs::write(dir.join("Test/Here"), tzif("EST5EDT,M3.2.0,M11.1.0")).unwrap();
        let (_, module) = module_path!().split_once("::").unwrap();
        let ran = std::process::Command::new(std::env::current_exe().unwrap())
            .arg(format!("{module}::here_is_the_zone_the_server_was_given"))
            .args(["--exact", "--test-threads=1"])
            .env(AGAIN, "1")
            .env("TZ", "Test/Here")
            .env("ZONEINFO", &dir)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let said = String::from_utf8_lossy(&ran.stdout);
        assert!(ran.status.success(), "{said}");
        assert!(said.contains("1 passed"), "{said}");
    }

    #[test]
    fn without_node_there_is_always_a_zone() {
        let wrong = || Zone::from_environment(Some("IST-5:30"), &[], Path::new("none"));
        let near = |why: &str| {
            assert!(why.contains("IST-5:30"), "{why}");
            Zone::from_changes(3600, &[])
        };
        assert_eq!(
            Zone::or_nearest(wrong(), true, near).unwrap().offset(0),
            3600
        );
        assert!(Zone::or_nearest(wrong(), false, near).is_err());
        let found = Zone::or_nearest(Ok(Zone::utc()), true, near);
        assert_eq!(found.unwrap().offset(0), 0);
        let _ = Zone::nearest();
    }

    /// What Node's own `registerJob` / `nextDueFor` gave (rust/tests/cases/jobs.json), zone by zone: the
    /// zone is rebuilt from the changes ICU has for it, so this checks the arithmetic, not a zone file.
    #[test]
    fn next_due_times_equal_nodes() {
        let text = std::fs::read_to_string(crate::testing::cases().join("jobs.json")).unwrap();
        let recorded: Value = serde_json::from_str(&text).unwrap();
        let mut answered = 0;
        for zone in recorded["zones"].as_array().unwrap() {
            let changes: Vec<(i64, i64)> = zone["changes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| (c[0].as_i64().unwrap(), c[1].as_i64().unwrap()))
                .collect();
            let name = zone["name"].as_str().unwrap();
            let rebuilt = Zone::from_changes(zone["before"].as_i64().unwrap(), &changes);
            for case in zone["cases"].as_array().unwrap() {
                let (hour, from, next) = (
                    case[0].as_i64().unwrap(),
                    case[1].as_i64().unwrap(),
                    case[2].as_i64().unwrap(),
                );
                assert_eq!(rebuilt.next_daily(hour, from), next, "{name} {hour} {from}");
                answered += 1;
            }
            // The system's file, where this machine has one, must agree too.
            if let Some(file) = Zone::named(name, &zone_folders()) {
                for case in zone["cases"].as_array().unwrap() {
                    let (hour, from, next) = (
                        case[0].as_i64().unwrap(),
                        case[1].as_i64().unwrap(),
                        case[2].as_i64().unwrap(),
                    );
                    assert_eq!(
                        file.next_daily(hour, from),
                        next,
                        "file {name} {hour} {from}"
                    );
                }
            }
        }
        assert_eq!(answered, recorded["answered"].as_i64().unwrap());
        assert!(answered > 1000, "{answered}");
    }
}
