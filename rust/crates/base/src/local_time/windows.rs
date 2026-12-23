//! The zone of a Windows PC. Windows has no zone files; its registry has the rules, and `reg.exe` prints them:
//!
//! - which zone it is, and whether "adjust for daylight saving time automatically" is off (`CLOCK`);
//! - the zone's rule (`TZI`), and one for each year in which it was another (`Dynamic DST`). The first year's holds
//!   before it, the last year's after it, as Windows has it.
//!
//! `reg.exe` prints names, types and numbers the same in every language. Windows keeps the rules up to date. It gets
//! `LIMIT`; without the rules `Bias` says how far from UTC the PC is in winter (`by_bias`).

use super::{Change, DAY_S, Day, Posix, Summer, Zone, days_from_civil};
use std::collections::BTreeMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
const CLOCK: &str = r"HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation";
#[cfg(windows)]
const ZONES: &str = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Time Zones";

#[cfg(windows)]
const LIMIT: Duration = Duration::from_secs(5);

/// What Windows says of its clock, asked once.
#[cfg(windows)]
fn clock() -> Result<&'static str, String> {
    static SAID: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    let said = SAID.get_or_init(|| ask(&[CLOCK]));
    said.as_deref().map_err(Clone::clone)
}

/// This PC's zone, read once: a zone chosen later holds from the next start, as elsewhere.
#[cfg(windows)]
pub(super) fn of_this_pc() -> Result<Zone, String> {
    static KNOWN: std::sync::OnceLock<Result<Zone, String>> = std::sync::OnceLock::new();
    let read = || -> Result<Zone, String> {
        let clock = clock()?;
        let name = key_name(clock).ok_or("Windows does not say which time zone it is in")?;
        let rules = ask(&[&format!(r"{ZONES}\{name}"), "/s"])?;
        zone_from(clock, &rules)
            .ok_or_else(|| format!("the rules of the time zone {name} cannot be read"))
    };
    KNOWN.get_or_init(read).clone()
}

/// The nearest to it when that fails; None: not even that is known.
#[cfg(windows)]
pub(super) fn by_bias_of_this_pc() -> Option<Zone> {
    by_bias(clock().ok()?)
}

#[cfg(windows)]
fn ask(what: &[&str]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(std::path::Path::new(&root).join(r"System32\reg.exe"));
    command
        .arg("query")
        .args(what)
        .creation_flags(CREATE_NO_WINDOW);
    output_within(command, LIMIT).map_err(|why| format!("the registry's {}: {why}", what[0]))
}

/// What a program prints, if it ends well in this time. Else it is ended.
fn output_within(mut command: Command, limit: Duration) -> Result<String, String> {
    let until = Instant::now() + limit;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let mut from = child.stdout.take().ok_or("no output")?;
    let (tell, told) = std::sync::mpsc::channel();
    // Read beside the wait: a full pipe would hold the program up.
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let read = from.read_to_end(&mut all).map(|_| all);
        let _ = tell.send(read);
    });
    let mut ended = None;
    while ended.is_none() && Instant::now() < until {
        ended = child.try_wait().map_err(|e| e.to_string())?;
        if ended.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let Some(status) = ended else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("no answer in {} s", limit.as_secs()));
    };
    if !status.success() {
        return Err(status.to_string());
    }
    let left = until.saturating_duration_since(Instant::now());
    let all = told.recv_timeout(left.max(Duration::from_millis(100)));
    let all = all.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&all).into_owned())
}

/// `    name    type    value`, each line that is one. A key's own line begins at the edge.
fn values(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| {
        let mut parts = line.strip_prefix("    ")?.splitn(3, "    ");
        let (name, _kind, value) = (parts.next()?, parts.next()?, parts.next()?);
        Some((name, value.trim()))
    })
}

fn value<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    values(text)
        .find(|(known, _)| *known == name)
        .map(|(_, value)| value)
}

/// The zone's key in the registry: English on every PC.
fn key_name(clock: &str) -> Option<&str> {
    value(clock, "TimeZoneKeyName").filter(|name| !name.is_empty() && !name.contains(['\\', '/']))
}

/// A number as `reg.exe` prints it.
fn number(value: &str) -> Option<u32> {
    u32::from_str_radix(value.strip_prefix("0x")?, 16).ok()
}

/// The clock without summer time: `Bias`, minutes west of UTC.
fn by_bias(clock: &str) -> Option<Zone> {
    let west = i64::from(number(value(clock, "Bias")?)?.cast_signed());
    let is_right = west.abs() <= 24 * 60;
    is_right.then(|| {
        let rule = Posix {
            offset: -west * 60,
            summer: None,
        };
        by_year(&BTreeMap::new(), rule)
    })
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    let pairs = (0..hex.len()).step_by(2);
    pairs
        .map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok())
        .collect()
}

/// A day and time of the rule: eight numbers of two bytes (year, month, weekday, which of them in the month with 5 for
/// the last, hour, minute, second, thousandths). Some(None): there is none.
fn change(tzi: &[u8], from: usize) -> Option<Option<Change>> {
    let number = |i: usize| {
        let at = from + i * 2;
        let pair = tzi.get(at..at + 2)?;
        Some(i64::from(u16::from_le_bytes([pair[0], pair[1]])))
    };
    let (year, month, weekday, week) = (number(0)?, number(1)?, number(2)?, number(3)?);
    if month == 0 {
        return Some(None);
    }
    // With a year it would be one date, which no zone's rule has.
    let is_right = year == 0
        && (1..=12).contains(&month)
        && (0..=6).contains(&weekday)
        && (1..=5).contains(&week);
    // 23:59:59.999 stands for midnight.
    let second = number(6)? + i64::from(number(7)? >= 500);
    let time = number(4)? * 3600 + number(5)? * 60 + second;
    let day = Day::Month(month, week, weekday);
    is_right.then_some(Some(Change { day, time }))
}

/// `TZI`: minutes west of UTC, what winter and summer add to them, when winter begins, when summer begins.
fn rule(hex: &str) -> Option<Posix> {
    let tzi = bytes(hex)?;
    let minutes = |at: usize| {
        let four = tzi.get(at..at + 4)?.try_into().ok()?;
        Some(i64::from(i32::from_le_bytes(four)))
    };
    let (west, winter, summer) = (minutes(0)?, minutes(4)?, minutes(8)?);
    let changes = change(&tzi, 28)?.zip(change(&tzi, 12)?);
    Some(Posix {
        offset: -(west + winter) * 60,
        summer: changes.map(|(start, end)| Summer {
            offset: -(west + summer) * 60,
            start,
            end,
        }),
    })
}

fn zone_from(clock: &str, rules: &str) -> Option<Zone> {
    let own = rule(value(rules, "TZI")?)?;
    let is_always_winter = value(clock, "DynamicDaylightTimeDisabled")
        .and_then(number)
        .is_some_and(|value| value != 0);
    if is_always_winter {
        let offset = own.offset;
        return Some(by_year(
            &BTreeMap::new(),
            Posix {
                offset,
                summer: None,
            },
        ));
    }
    let mut years = BTreeMap::new();
    for (name, value) in values(rules) {
        if let Ok(year @ 1900..=2200) = name.parse::<i64>() {
            years.insert(year, rule(value)?);
        }
    }
    Some(by_year(&years, own))
}

/// Year after year by its own rule; `own` where there are no such years.
fn by_year(years: &BTreeMap<i64, Posix>, own: Posix) -> Zone {
    let ends = years.first_key_value().zip(years.last_key_value());
    let Some(((from, first), (to, last))) = ends else {
        return Zone {
            changes: Vec::new(),
            which: Vec::new(),
            kinds: vec![own.offset],
            rule: Some(own),
        };
    };
    let new_year = |year: i64| days_from_civil(year, 1, 1) * DAY_S;
    let at_new_year = |rule: &Posix, year: i64| rule.in_year(new_year(year) - rule.offset, year);
    let mut now = first.offset;
    // When, and seconds east of UTC from then on.
    let mut all: Vec<(i64, i64)> = Vec::new();
    let mut rule = first;
    for year in *from..=*to {
        rule = years.get(&year).unwrap_or(rule);
        let mut of_year = vec![(new_year(year) - now, at_new_year(rule, year))];
        if let Some(summer) = &rule.summer {
            let start = Posix::local_seconds(&summer.start, year) - rule.offset;
            let end = Posix::local_seconds(&summer.end, year) - summer.offset;
            let both = [(start, summer.offset), (end, rule.offset)];
            of_year.extend(if start < end {
                both
            } else {
                [both[1], both[0]]
            });
        }
        for (at, offset) in of_year {
            if offset != now {
                all.push((at, offset));
                now = offset;
            }
        }
    }
    // From here on the zone goes by its rule.
    all.push((new_year(to + 1) - now, at_new_year(last, to + 1)));

    let mut kinds = vec![first.offset];
    let mut kind_of = |offset: i64| {
        let known = kinds.iter().position(|kind| *kind == offset);
        known.unwrap_or_else(|| {
            kinds.push(offset);
            kinds.len() - 1
        })
    };
    let which = all.iter().map(|(_, offset)| kind_of(*offset)).collect();
    Zone {
        changes: all.iter().map(|(at, _)| *at).collect(),
        which,
        kinds,
        rule: Some(last.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `reg query` prints it on Windows 11.
    const EASTERN_CLOCK: &str = r"
HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\TimeZoneInformation
    Bias    REG_DWORD    0x12c
    DaylightName    REG_SZ    @tzres.dll,-111
    DynamicDaylightTimeDisabled    REG_DWORD    0x0
    TimeZoneKeyName    REG_SZ    Eastern Standard Time
    ActiveTimeBias    REG_DWORD    0x12c
";
    const EASTERN: &str = r"
HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Time Zones\Eastern Standard Time
    Display    REG_SZ    (UTC-05:00) Eastern Time (US & Canada)
    Std    REG_SZ    Eastern Standard Time
    TZI    REG_BINARY    2C01000000000000C4FFFFFF00000B0000000100020000000000000000000300000002000200000000000000

HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Time Zones\Eastern Standard Time\Dynamic DST
    2006    REG_BINARY    2C01000000000000C4FFFFFF00000A0000000500020000000000000000000400000001000200000000000000
    2007    REG_BINARY    2C01000000000000C4FFFFFF00000B0000000100020000000000000000000300000002000200000000000000
    FirstEntry    REG_DWORD    0x7d6
    LastEntry    REG_DWORD    0x7d7
";
    const JORDAN: &str = r"
    TZI    REG_BINARY    4CFFFFFF00000000C4FFFFFF0000000000000000000000000000000000000000000000000000000000000000
    2011    REG_BINARY    88FFFFFF00000000C4FFFFFF00000A00050005000100000000000000000003000400050017003B003B00E703
    2012    REG_BINARY    88FFFFFF00000000C4FFFFFF00000100000001000000000000000000000003000400050017003B003B00E703
    2013    REG_BINARY    88FFFFFF00000000C4FFFFFF00000C0005000300000000000000000000000100020001000000000000000000
    2014    REG_BINARY    88FFFFFF00000000C4FFFFFF00000A00050005000100000000000000000003000400050017003B003B00E703
    2022    REG_BINARY    88FFFFFF00000000C4FFFFFF00000100060001000000000000000000000002000400050017003B003B00E703
    2023    REG_BINARY    4CFFFFFF00000000C4FFFFFF0000000000000000000000000000000000000000000000000000000000000000
";
    /// Its `TZI` is the rule of the year it is, not of those to come.
    const MOROCCO: &str = r"
    TZI    REG_BINARY    0000000000000000C4FFFFFF0000090000000300020000000000000000000300000004000200000000000000
    2025    REG_BINARY    0000000000000000C4FFFFFF0000020000000500030000000000000000000400000001000200000000000000
    2026    REG_BINARY    0000000000000000C4FFFFFF0000090000000300020000000000000000000300000004000200000000000000
    2027    REG_BINARY    0000000000000000C4FFFFFF0000000000000000000000000000000000000000000000000000000000000000
";
    const LONDON: &str =
        "0000000000000000C4FFFFFF00000A0000000500020000000000000000000300000005000100000000000000";
    const KOLKATA: &str =
        "B6FEFFFF00000000C4FFFFFF0000000000000000000000000000000000000000000000000000000000000000";
    const SYDNEY: &str =
        "A8FDFFFF00000000C4FFFFFF0000040000000100030000000000000000000A00000001000200000000000000";
    const LORD_HOWE: &str =
        "8AFDFFFF00000000E2FFFFFF0000040000000100020000000000000000000A00000001000200000000000000";

    fn check(rules: &str, want: &[(i64, i64)]) {
        let zone = zone_from("", rules).unwrap();
        assert!(zone.changes.is_sorted(), "{:?}", zone.changes);
        for (at, minutes) in want {
            assert_eq!(zone.offset(*at), minutes * 60, "{at}");
        }
    }

    fn only(tzi: &str) -> String {
        format!("    TZI    REG_BINARY    {tzi}\r\n")
    }

    /// Each moment's offset as Node's `Intl` has it for the city.
    #[test]
    fn the_clock_is_the_citys() {
        check(
            EASTERN,
            &[
                (1_143_892_800, -300), // 2006-04-01, by the rule until 2006
                (1_144_065_600, -240),
                (1_162_209_600, -300), // 2006-10-30
                (1_173_700_800, -240), // 2007-03-12, by the rule since
                (1_194_091_200, -240), // 2007-11-03
                (1_772_953_140, -300), // 2026-03-08 06:59 UTC
                (1_772_953_200, -240),
                (1_782_864_000, -240),
                (1_797_897_600, -300),
            ],
        );
        check(
            JORDAN,
            &[
                (1_295_049_600, 120), // 2011
                (1_309_478_400, 180),
                (1_320_105_600, 120),
                (1_341_100_800, 180), // 2012: summer stays
                (1_354_320_000, 180),
                (1_372_636_800, 180), // 2013: until December
                (1_387_929_600, 120),
                (1_389_744_000, 120), // 2014
                (1_395_957_540, 120), // one minute before midnight
                (1_395_957_600, 180),
                (1_642_204_800, 120), // 2022: summer stays for good
                (1_669_852_800, 180),
                (1_767_225_600, 180), // 2026
            ],
        );
        check(
            MOROCCO,
            &[
                (1_740_787_200, 0), // March 2025
                (1_751_328_000, 60),
                (1_772_323_200, 0), // March 2026
                (1_775_001_600, 60),
                (1_796_083_200, 0),
                (1_803_081_600, 0), // 2027
                (1_814_400_000, 0),
            ],
        );
        check(
            &only(SYDNEY),
            &[
                (1_767_225_600, 660),
                (1_775_318_340, 660), // 2026-04-04 15:59 UTC
                (1_775_318_400, 600),
                (1_782_864_000, 600),
                (1_798_758_000, 660),
            ],
        );
        check(
            &only(LORD_HOWE),
            &[(1_767_225_600, 660), (1_782_864_000, 630)],
        );
        check(&only(LONDON), &[(1_767_225_600, 0), (1_782_864_000, 60)]);
        check(
            &only(KOLKATA),
            &[(1_767_225_600, 330), (1_782_864_000, 330)],
        );
    }

    #[test]
    fn the_next_due_time_on_a_windows_pc() {
        let zone = zone_from(EASTERN_CLOCK, EASTERN).unwrap();
        // 2026-12-22 00:00 UTC is 19:00 the day before: 04:00 is nine hours away.
        let from = 1_797_897_600_000;
        assert_eq!(zone.next_daily(4, from), from + 9 * 3_600_000);
    }

    #[test]
    fn what_windows_says_is_read() {
        assert_eq!(key_name(EASTERN_CLOCK), Some("Eastern Standard Time"));
        assert_eq!(key_name("    TimeZoneKeyName    REG_SZ    a\\b"), None);
        assert_eq!(key_name(""), None);
        // Summer time switched off by hand.
        let off = EASTERN_CLOCK.replace(
            "Disabled    REG_DWORD    0x0",
            "Disabled    REG_DWORD    0x1",
        );
        let zone = zone_from(&off, EASTERN).unwrap();
        assert_eq!(zone.offset(1_782_864_000), -18_000);
        // Not a rule: no zone, instead of a wrong one.
        for wrong in ["", "2C01", "zz", &LONDON.replace("00000A00", "00000D00")] {
            assert!(zone_from("", &only(wrong)).is_none(), "{wrong}");
        }
        assert!(zone_from("", "").is_none());
    }

    #[test]
    fn without_a_name_the_bias_counts() {
        let nameless = EASTERN_CLOCK.replace("Eastern Standard Time", "");
        assert_eq!(key_name(&nameless), None);
        assert_eq!(by_bias(&nameless).unwrap().offset(1_797_897_600), -18_000);
        let of = |bias: &str| by_bias(&format!("    Bias    REG_DWORD    {bias}\r\n"));
        assert_eq!(of("0xfffffeb6").unwrap().offset(0), 19_800);
        assert!(of("0x7fffffff").is_none() && of("x").is_none());
        assert!(by_bias("").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_does_not_answer_is_ended() {
        let shell = |script: &str| {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            command
        };
        let begun = Instant::now();
        let limit = Duration::from_millis(50);
        assert!(output_within(shell("exec sleep 30"), limit).is_err());
        assert!(begun.elapsed() < Duration::from_secs(10));
        let limit = Duration::from_secs(20);
        assert_eq!(output_within(shell("echo a"), limit), Ok("a\n".into()));
        assert!(output_within(shell("echo a; exit 1"), limit).is_err());
        // More than a pipe holds.
        let long = output_within(shell("head -c 300000 /dev/zero"), limit);
        assert_eq!(long.unwrap().len(), 300_000);
        assert!(output_within(Command::new("/not/there"), limit).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn this_pc_has_a_zone() {
        of_this_pc().unwrap();
    }
}
