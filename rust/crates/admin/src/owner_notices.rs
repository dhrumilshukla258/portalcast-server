//! What the owner must do themselves, because the server cannot: in plain words, each with since when and what to do.
//! Shown in Admin's overview (`needs.notices`) and mailed once.
//!
//! - **`matters` says what there is** from what the parts of the server know already (`Facts`); nothing is asked for it
//!   here. rust/src/notices.rs gathers the facts and sends the mail.
//! - **A matter is mailed once**, after it stood for as long as it may solve itself (`Matter::mail_after`). One that was
//!   gone for `GONE_FOR` is solved, and is mailed again when it comes back; one that comes and goes sooner is the same.
//! - **The subscription** is mailed 14, 3 and 0 days before its end: each is a matter of its own (`Matter::key`), whatever
//!   the date: some providers move it every day. Days are the server's own (local_time.rs).
//! - **Nothing is mailed that cannot be noted** (rust/src/notices.rs): each restart would mail it again. But for what is
//!   the reason that nothing can be (`UNNOTED`): that is mailed once per run of the program.
//! - **"Sending" is noted first, "sent" after.** One that a stop left at "sending" goes once more after an hour.
//! - **Kept in `system_config`** (`KEY`): since when, what was mailed, and the last day the provider named, so that a
//!   restart neither forgets nor mails again. When it cannot be written it holds in memory.

use crate::log;
use crate::time::iso;
use portalcast_base::backup::{DAMAGED, NO_ROOM};
use portalcast_base::disk::Space;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::Path;

pub const KEY: &str = "owner_notices";
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;
/// The matters that are mailed though it cannot be noted.
pub const UNNOTED: [&str; 2] = ["disk", "read-only"];
/// A letter that is under way for longer was lost with the program.
const LOST_AFTER: u64 = HOUR_MS;
/// Away for this long, a matter is solved.
const GONE_FOR: u64 = DAY_MS;
/// A provider that is away for a while is nobody's to do anything about.
const AWAY_FOR: u64 = HOUR_MS;
/// A provider that goes on this many days after the end it named meant something else.
const PAST_DAYS: i64 = 7;
const MB: u64 = 1 << 20;

/// What the parts of the server know. Days are counted from 1970, where the server is.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub today: i64,
    /// The day the subscription ends (provider_standing.rs).
    pub ends: Option<i64>,
    /// `refused` or `blocked`.
    pub refused: Option<&'static str>,
    /// No client can be made of the profile.
    pub is_nobody: bool,
    /// Since when the provider does not answer.
    pub away_since: Option<u64>,
    /// The sites that refuse their key.
    pub keys: Vec<&'static str>,
    /// The disks that are nearly full: what is on them, and how it stands.
    pub full: Vec<(&'static str, Space)>,
    /// Pictures gave way, and that made no room.
    pub is_useless: bool,
    /// The database cannot be written.
    pub is_read_only: bool,
    /// Why the last backup failed.
    pub backup: Option<String>,
    /// Why the last check of the data failed.
    pub check: Option<String>,
    /// The day of the newest daily backup, as its name has it. Only asked for when there is damage.
    pub last_backup: Option<String>,
    pub memory: Memory,
}

/// What the container has (cgroup v2); nothing where there is no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    /// In use, without the files' pages, and the limit, in bytes.
    pub used: Option<(u64, u64)>,
    /// How many programs the system ended for want of memory.
    pub kills: u64,
}

impl Memory {
    /// `folder`: /sys/fs/cgroup.
    pub fn read(folder: &Path) -> Memory {
        let text = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap_or_default();
        let field = |text: &str, name: &str| {
            let mut lines = text.lines().filter_map(|line| line.split_once(' '));
            let (_, number) = lines.find(|(field, _)| *field == name)?;
            number.trim().parse::<u64>().ok()
        };
        let limit = text("memory.max").trim().parse().ok();
        Memory {
            used: field(&text("memory.stat"), "anon").zip(limit),
            kills: field(&text("memory.events"), "oom_kill").unwrap_or(0),
        }
    }

    fn is_short(self) -> bool {
        self.used.is_some_and(|(used, limit)| used > limit / 10 * 9)
    }
}

/// Something to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Matter {
    /// For the page: what kind it is.
    pub id: &'static str,
    /// Which one it is: another key is another matter, with a mail of its own.
    pub key: String,
    pub what: String,
    pub to_do: &'static str,
    /// Since when, where that is known better than by having looked.
    pub since: Option<u64>,
    pub mail_after: u64,
}

fn matter(
    id: &'static str,
    what: impl Into<String>,
    to_do: &'static str,
    mail_after: u64,
) -> Matter {
    Matter {
        id,
        key: id.into(),
        what: what.into(),
        to_do,
        since: None,
        mail_after,
    }
}

/// The subscription's end, when it is near or past.
fn subscription(ends: i64, is_refused: bool, today: i64) -> Option<Matter> {
    let left = ends - today;
    if left > 14 || (left < -PAST_DAYS && !is_refused) {
        return None;
    }
    let date = iso(u64::try_from(ends).unwrap_or(0) * DAY_MS);
    let date = &date[..10];
    let (stage, what) = match left {
        ..0 => (0, format!("The provider's subscription ended on {date}")),
        0 => (0, "The provider's subscription ends today".to_string()),
        1 => (3, "The provider's subscription ends tomorrow".to_string()),
        _ => (
            if left > 3 { 14 } else { 3 },
            format!("The provider's subscription ends on {date}, in {left} days"),
        ),
    };
    let to_do = "Renew it with the provider. Nothing has to be changed here: channels and films go on by themselves, and lists, progress and My List stay.";
    Some(Matter {
        key: format!("subscription {stage}"),
        ..matter("subscription", what, to_do, 0)
    })
}

/// What stands between this server and its provider; one thing, the cause.
fn provider(f: &Facts, now: u64) -> Option<Matter> {
    if f.is_nobody {
        return Some(matter(
            "profile",
            "Nobody asks the provider: its profile cannot be used",
            "Open Admin › IPTV, check the profile and save it again. Only one server may use a data folder.",
            HOUR_MS,
        ));
    }
    if f.refused == Some("blocked") {
        return Some(matter(
            "account",
            "The provider says that this account is blocked",
            "Ask the provider to unblock it. The server tries again from time to time and goes on by itself.",
            0,
        ));
    }
    if f.refused.is_some() {
        return Some(matter(
            "account",
            "The provider does not accept this account",
            "Check the account in Admin › IPTV, and ask the provider whether it is still valid. The server tries again from time to time and goes on by itself.",
            HOUR_MS,
        ));
    }
    let since = f
        .away_since
        .filter(|since| now.saturating_sub(*since) >= AWAY_FOR)?;
    Some(Matter {
        since: Some(since),
        ..matter(
            "provider",
            "The provider does not answer",
            "Look whether the server has internet, and ask the provider. Nothing is deleted meanwhile; it goes on by itself.",
            6 * HOUR_MS,
        )
    })
}

/// What was found wrong with the database, and by what it is to be judged. Nothing here says "put the backup back": that
/// loses what was saved since, and most damage is smaller than that.
fn damage(found: &str, last_backup: Option<&str>) -> Matter {
    let found = found.strip_prefix(DAMAGED).unwrap_or(found);
    let found = found.trim_start_matches([':', ' ']).replace('\n', " ");
    let found: String = found.chars().take(160).collect();
    let backup = match last_backup {
        Some(day) => format!("The last good backup is of {day}"),
        None => "No good backup was found".to_string(),
    };
    matter(
        "database",
        format!("The database is damaged: {found}. Nothing was changed. {backup}"),
        "Ask for help first, with this text. Copy the whole data folder to a safe place meanwhile. Going back to the backup is the last way: everything saved since its day would be lost (progress, My List, settings, accounts). No new backup is made and none is deleted until this is solved.",
        0,
    )
}

/// What there is to do now.
pub fn matters(f: &Facts, now: u64) -> Vec<Matter> {
    let end = f
        .ends
        .and_then(|ends| subscription(ends, f.refused.is_some(), f.today));
    // One that is over explains the rest.
    let is_over = end.is_some() && f.ends.is_some_and(|ends| ends <= f.today);
    let mut all: Vec<Matter> = end.into_iter().collect();
    all.extend(provider(f, now).filter(|_| !is_over));
    for site in &f.keys {
        all.push(Matter {
            key: format!("key {site}"),
            ..matter(
                "key",
                format!("{site} does not accept its key"),
                "Correct or remove it in Admin › Settings › Metadata services.",
                HOUR_MS,
            )
        });
    }
    let more = match f.is_useless {
        true => ". Removing pictures made no room: something else fills it",
        false => "",
    };
    for (what, space) in &f.full {
        all.push(Matter {
            key: format!("disk {what}"),
            ..matter(
                "disk",
                format!(
                    "The disk with {what} is nearly full: {} MB are free{more}",
                    space.free / MB
                ),
                "Make room on it. When it is full, progress and settings are not saved, no pictures are kept and backups fail. Films and channels go on.",
                0,
            )
        });
    }
    if f.is_read_only {
        all.push(matter(
            "read-only",
            "The data folder cannot be written: nothing is saved",
            "Check the disk and who may write to the folder, then restart the server.",
            0,
        ));
    }
    let backup = f.backup.as_deref().unwrap_or("");
    let check = f.check.as_deref().unwrap_or("");
    if let Some(found) = [check, backup].iter().find(|why| why.starts_with(DAMAGED)) {
        all.push(damage(found, f.last_backup.as_deref()));
    } else if !backup.is_empty() {
        // SQLite's own words for it: "database or disk is full".
        let is_full = backup.starts_with(NO_ROOM) || backup.contains("disk is full");
        let to_do = if is_full {
            "Make room in the backup folder, or choose another in Admin › Settings › Backups. Earlier backups stay, and it is tried again after some hours."
        } else {
            "Check the backup folder: whether it is there and can be written (Admin › Settings › Backups). Earlier backups stay, and it is tried again after some hours."
        };
        all.push(matter(
            "backup",
            format!("The nightly backup fails: {backup}"),
            to_do,
            // The second try comes after one hour, the third two hours later.
            4 * HOUR_MS,
        ));
    }
    if f.memory.kills > 0 {
        all.push(matter(
            "memory",
            "The system ended a part of the server for want of memory",
            "Give the container more memory. What was ended starts again by itself.",
            0,
        ));
    } else if let Some((used, limit)) = f.memory.used.filter(|_| f.memory.is_short()) {
        all.push(matter(
            "memory",
            format!(
                "The server is close to its memory limit: {} of {} MB",
                used / MB,
                limit / MB
            ),
            "Give the container more memory, or the system will end parts of the server.",
            6 * HOUR_MS,
        ));
    }
    all
}

/// How far the letter about a matter is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mail {
    No,
    /// Since when, and the how manieth try it is.
    Sending(u64, u64),
    Sent,
}

impl Mail {
    fn is_due(self, now: u64) -> bool {
        match self {
            Mail::No => true,
            Mail::Sending(at, tries) => tries < 2 && now.saturating_sub(at) >= LOST_AFTER,
            Mail::Sent => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Kept {
    since: u64,
    /// Since when it is gone.
    gone: Option<u64>,
    mail: Mail,
}

/// A letter that is due.
#[derive(Debug, PartialEq, Eq)]
pub struct Due {
    /// What is in it, for `Notices::mailed`.
    pub keys: Vec<String>,
    pub subject: String,
    pub text: String,
}

/// The matters there are, and what is known of those before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notices {
    kept: BTreeMap<String, Kept>,
    now: Vec<Matter>,
    /// The day of the end a provider named, and of which profile.
    ends: Option<(i64, i64)>,
    /// When a provider was last asked for it.
    asked: u64,
}

impl Notices {
    /// From what `json` wrote; anything else is nothing.
    pub fn read(value: &Value) -> Notices {
        let matters = value["matters"].as_object().into_iter().flatten();
        let kept = matters.filter_map(|(key, kept)| {
            let kept = Kept {
                since: kept["since"].as_u64()?,
                gone: kept["gone"].as_u64(),
                mail: match (kept["mailed"] == true, kept["sending"].as_u64()) {
                    (true, _) => Mail::Sent,
                    (_, Some(at)) => Mail::Sending(at, kept["tries"].as_u64().unwrap_or(1)),
                    _ => Mail::No,
                },
            };
            Some((key.clone(), kept))
        });
        Notices {
            kept: kept.collect(),
            now: Vec::new(),
            ends: value["profile"].as_i64().zip(value["endsOn"].as_i64()),
            asked: value["asked"].as_u64().unwrap_or(0),
        }
    }

    pub fn json(&self) -> Value {
        let kept = self.kept.iter().map(|(key, kept)| {
            let is_mailed = kept.mail == Mail::Sent;
            let (sending, tries) = match kept.mail {
                Mail::Sending(at, tries) => (Some(at), Some(tries)),
                _ => (None, None),
            };
            let kept = json!({
                "since": kept.since, "gone": kept.gone, "mailed": is_mailed,
                "sending": sending, "tries": tries,
            });
            (key.clone(), kept)
        });
        json!({
            "matters": kept.collect::<Map<_, _>>(),
            "profile": self.ends.map(|(profile, _)| profile),
            "endsOn": self.ends.map(|(_, ends)| ends),
            "asked": self.asked,
        })
    }

    /// Takes in what the provider of `profile` said (`Standing::ends`), and gives the end that counts.
    pub fn end_of(&mut self, profile: Option<i64>, said: Option<Option<i64>>) -> Option<i64> {
        let profile = profile?;
        if let Some(ends) = said {
            self.ends = ends.map(|ends| (profile, ends));
        }
        let (whose, ends) = self.ends?;
        (whose == profile).then_some(ends)
    }

    /// Whether a provider that only says it when asked may be asked: once a day, whatever became of it.
    pub fn may_ask(&mut self, now: u64) -> bool {
        // A clock that was ahead does not put it off.
        let is_due = self.asked > now || now - self.asked >= DAY_MS;
        if is_due {
            self.asked = now;
        }
        is_due
    }

    /// What there is now.
    pub fn take(&mut self, found: Vec<Matter>, now: u64) {
        for kept in self.kept.values_mut() {
            // The clock was ahead.
            kept.since = kept.since.min(now);
            kept.gone = kept.gone.map(|gone| gone.min(now));
            if let Mail::Sending(at, _) = &mut kept.mail {
                *at = (*at).min(now);
            }
        }
        let is_solved = |kept: &Kept| kept.gone.is_some_and(|gone| now - gone >= GONE_FOR);
        self.kept.retain(|_, kept| !is_solved(kept));
        for (key, kept) in &mut self.kept {
            if !found.iter().any(|matter| matter.key == *key) {
                kept.gone.get_or_insert(now);
            }
        }
        for matter in &found {
            let new = Kept {
                since: matter.since.unwrap_or(now).min(now),
                gone: None,
                mail: Mail::No,
            };
            let kept = self.kept.entry(matter.key.clone()).or_insert(new);
            kept.gone = None;
        }
        self.now = found;
    }

    fn since(&self, matter: &Matter) -> u64 {
        self.kept.get(&matter.key).map_or(0, |kept| kept.since)
    }

    /// None: there is nothing that was not mailed yet.
    pub fn letter(&self, now: u64) -> Option<Due> {
        self.letter_of(now, |_| true)
    }

    /// The same about those matters alone that `is_meant` says.
    pub fn letter_of(&self, now: u64, is_meant: impl Fn(&Matter) -> bool) -> Option<Due> {
        let is_due = |matter: &&Matter| {
            let is_time = self.kept.get(&matter.key).is_some_and(|kept| {
                kept.mail.is_due(now) && now.saturating_sub(kept.since) >= matter.mail_after
            });
            is_time && is_meant(matter)
        };
        let due: Vec<&Matter> = self.now.iter().filter(is_due).collect();
        let first = due.first()?;
        let subject = match due.len() {
            1 => format!("PortalCast: {}", log::clean(&first.what)),
            many => format!("PortalCast: {many} things need you"),
        };
        let mut text = "Your PortalCast server needs you:\n".to_string();
        for matter in &due {
            let since = iso(self.since(matter));
            let what = log::clean(&matter.what);
            text += &format!("\n- {what} (since {}).\n  {}\n", &since[..10], matter.to_do);
        }
        text += "\nAdmin › Overview shows it until it is solved. There is no other mail about it, unless it is solved and comes back.\n";
        Some(Due {
            keys: due.iter().map(|matter| matter.key.clone()).collect(),
            subject,
            text,
        })
    }

    /// Notes that these were mailed, or, when that failed, that they were not.
    pub fn mailed(&mut self, keys: &[String], is_mailed: bool) {
        for key in keys {
            if let Some(kept) = self.kept.get_mut(key) {
                kept.mail = if is_mailed { Mail::Sent } else { Mail::No };
            }
        }
    }

    /// Notes that these are under way.
    pub fn sending(&mut self, keys: &[String], now: u64) {
        for key in keys {
            if let Some(kept) = self.kept.get_mut(key) {
                let before = match kept.mail {
                    Mail::Sending(_, tries) => tries,
                    _ => 0,
                };
                kept.mail = Mail::Sending(now, before + 1);
            }
        }
    }

    /// For the overview: `[{id, what, toDo, since}]`.
    pub fn shown(&self) -> Vec<Value> {
        let one = |matter: &Matter| {
            json!({
                "id": matter.id, "what": log::clean(&matter.what), "toDo": matter.to_do,
                "since": iso(self.since(matter)),
            })
        };
        self.now.iter().map(one).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2027-02-15, noon.
    const NOW: u64 = 1_802_692_800_000;
    const TODAY: i64 = 20_864;

    fn ids(f: &Facts) -> Vec<&'static str> {
        matters(f, NOW).iter().map(|matter| matter.id).collect()
    }

    fn ending(ends: i64, today: i64) -> Facts {
        Facts {
            ends: Some(ends),
            today,
            ..Facts::default()
        }
    }

    #[test]
    fn the_subscription_is_mailed_two_weeks_three_days_and_no_day_before() {
        let mut notices = Notices::default();
        let mut mailed = Vec::new();
        let end = TODAY + 20;
        for hours in (0..30 * 24).step_by(5) {
            let now = NOW + hours * HOUR_MS;
            let today = i64::try_from(now / DAY_MS).unwrap();
            notices.take(matters(&ending(end, today), now), now);
            if let Some(due) = notices.letter(now) {
                assert!(due.text.contains("Renew it"), "{}", due.text);
                mailed.push(due.subject);
                notices.mailed(&due.keys, true);
            }
        }
        let want = [
            "PortalCast: The provider's subscription ends on 2027-03-07, in 14 days",
            "PortalCast: The provider's subscription ends on 2027-03-07, in 3 days",
            "PortalCast: The provider's subscription ends today",
        ];
        assert_eq!(mailed, want);
        // Eight days after it the provider still plays: it meant something else.
        let past = ending(TODAY - 8, TODAY);
        assert!(ids(&past).is_empty());
        let refused = Facts {
            refused: Some("refused"),
            ..past
        };
        // One cause, said once.
        assert_eq!(ids(&refused), ["subscription"]);
        let what = &matters(&refused, NOW)[0].what;
        assert_eq!(what, "The provider's subscription ended on 2027-02-07");
        for (days, says) in [(0, "ends today"), (1, "ends tomorrow")] {
            let what = &matters(&ending(TODAY + days, TODAY), NOW)[0].what;
            assert!(what.ends_with(says), "{what}");
        }
    }

    /// An account of so many days that begins anew each day: one mail, not one a day.
    #[test]
    fn an_end_that_moves_every_day_is_mailed_once() {
        let mut notices = Notices::default();
        let mut mailed = 0;
        for day in 0..30 {
            let now = NOW + day * DAY_MS;
            let today = TODAY + i64::try_from(day).unwrap();
            notices.take(matters(&ending(today + 10, today), now), now);
            if let Some(due) = notices.letter(now) {
                notices.mailed(&due.keys, true);
                mailed += 1;
            }
        }
        assert_eq!(mailed, 1);
    }

    #[test]
    fn damage_is_said_with_what_was_found_and_no_advice_to_go_back() {
        let facts = Facts {
            check: Some(format!(
                "{DAMAGED}: *** in database main ***\nPage 7: never used"
            )),
            last_backup: Some("2027-02-14".into()),
            ..Facts::default()
        };
        let said = &matters(&facts, NOW)[0];
        assert_eq!(
            said.what,
            "The database is damaged: *** in database main *** Page 7: never used. Nothing was changed. The last good backup is of 2027-02-14"
        );
        assert!(said.to_do.starts_with("Ask for help first"));
        assert!(said.to_do.contains("would be lost (progress"));
        let unknown = Facts {
            last_backup: None,
            ..facts
        };
        assert!(
            matters(&unknown, NOW)[0]
                .what
                .ends_with("No good backup was found")
        );
    }

    #[test]
    fn each_trouble_is_said() {
        assert!(ids(&Facts::default()).is_empty());
        let space = Space {
            free: 300 * MB,
            total: 1 << 40,
        };
        let all = Facts {
            refused: Some("blocked"),
            away_since: Some(NOW - DAY_MS),
            keys: vec!["TMDB", "OMDb"],
            full: vec![("the data folder", space)],
            is_read_only: true,
            backup: Some("not enough room".into()),
            memory: Memory {
                used: Some((95 * MB, 100 * MB)),
                kills: 0,
            },
            ..Facts::default()
        };
        assert_eq!(
            ids(&all),
            [
                "account",
                "key",
                "key",
                "disk",
                "read-only",
                "backup",
                "memory"
            ]
        );
        let away = |ms: u64| Facts {
            away_since: Some(NOW - ms),
            ..Facts::default()
        };
        assert!(ids(&away(HOUR_MS - 1)).is_empty());
        assert_eq!(ids(&away(HOUR_MS)), ["provider"]);
        // Damage, whichever of the two found it.
        let damage = Some(format!("{DAMAGED}: malformed"));
        let copy = Facts {
            backup: damage.clone(),
            ..Facts::default()
        };
        let check = Facts {
            check: damage,
            backup: Some("busy".into()),
            ..Facts::default()
        };
        assert_eq!(ids(&copy), ["database"]);
        assert_eq!(ids(&check), ["database"]);
        // Another reason is the failed job's own line in the overview.
        let check = Facts {
            check: Some("Node is not there".into()),
            ..Facts::default()
        };
        assert!(ids(&check).is_empty());
    }

    /// The disk is full, or not, so many hours after `NOW`, with a restart before. Whether that is mailed.
    fn mails(notices: &mut Notices, is_full: bool, hours: u64) -> bool {
        let now = NOW + hours * HOUR_MS;
        *notices = Notices::read(&notices.json());
        let full = matter("disk", "The disk is full", "Make room.", 0);
        notices.take(is_full.then_some(full).into_iter().collect(), now);
        let due = notices.letter(now);
        if let Some(due) = &due {
            notices.mailed(&due.keys, true);
        }
        due.is_some()
    }

    #[test]
    fn a_matter_is_mailed_once_until_it_was_solved() {
        let mut notices = Notices::default();
        assert!(mails(&mut notices, true, 0));
        assert!(!mails(&mut notices, true, 1));
        // It goes and comes: the same one, since the first time.
        assert!(!mails(&mut notices, false, 2));
        assert!(!mails(&mut notices, true, 20));
        assert_eq!(notices.shown()[0]["since"], iso(NOW));
        // Solved for a day, then again.
        assert!(!mails(&mut notices, false, 30));
        assert!(notices.shown().is_empty());
        assert!(!mails(&mut notices, false, 54));
        assert!(mails(&mut notices, true, 55));
        assert_eq!(notices.shown()[0]["since"], iso(NOW + 55 * HOUR_MS));
    }

    /// The program was stopped between the note and the letter, or between the letter and its note.
    #[test]
    fn a_letter_that_was_under_way_goes_once_more() {
        let full = || vec![matter("disk", "The disk is full", "Make room.", 0)];
        let mut notices = Notices::default();
        notices.take(full(), NOW);
        for tries in 1..=2 {
            let now = NOW + (tries - 1) * LOST_AFTER;
            let due = notices.letter(now).expect("a letter");
            notices.sending(&due.keys, now);
            notices = Notices::read(&notices.json());
            notices.take(full(), now + LOST_AFTER - 1);
            assert_eq!(notices.letter(now + LOST_AFTER - 1), None);
        }
        assert_eq!(notices.letter(NOW + 9 * LOST_AFTER), None, "only once");
    }

    #[test]
    fn a_failed_backup_says_make_room_only_when_there_is_none() {
        let to_do = |why: &str| {
            let facts = Facts {
                backup: Some(why.into()),
                ..Facts::default()
            };
            matters(&facts, NOW)[0].to_do
        };
        for full in ["not enough room in /b", "database or disk is full"] {
            assert!(to_do(full).starts_with("Make room"), "{full}");
        }
        assert!(to_do("/b: Permission denied").starts_with("Check the backup folder"));
    }

    #[test]
    fn what_may_solve_itself_is_mailed_later() {
        let mut notices = Notices::default();
        let facts = Facts {
            keys: vec!["TMDB"],
            ..Facts::default()
        };
        notices.take(matters(&facts, NOW), NOW);
        assert_eq!(notices.shown()[0]["what"], "TMDB does not accept its key");
        assert_eq!(notices.letter(NOW + HOUR_MS - 1), None);
        let due = notices.letter(NOW + HOUR_MS).unwrap();
        assert_eq!(due.subject, "PortalCast: TMDB does not accept its key");
        // A clock that was a year ahead holds nothing up for a year.
        let before = NOW - 365 * DAY_MS;
        notices.take(matters(&facts, before), before);
        assert!(notices.letter(before + HOUR_MS).is_some());
    }

    #[test]
    fn no_address_with_a_key_gets_out() {
        let mut notices = Notices::default();
        let facts = Facts {
            backup: Some("http://u:pw@nas.invalid/?password=hunter2 failed".into()),
            ..Facts::default()
        };
        notices.take(matters(&facts, NOW), NOW);
        let due = notices.letter(NOW + DAY_MS).unwrap();
        let shown = json!(notices.shown()).to_string();
        for text in [due.subject, due.text, shown] {
            assert!(!text.contains("hunter2") && !text.contains("pw@"), "{text}");
        }
    }

    #[test]
    fn the_end_is_remembered_for_its_profile_and_asked_for_once_a_day() {
        let mut notices = Notices::default();
        assert_eq!(notices.end_of(Some(1), None), None);
        assert_eq!(notices.end_of(Some(1), Some(Some(5))), Some(5));
        let mut notices = Notices::read(&notices.json());
        assert_eq!(notices.end_of(Some(1), None), Some(5), "after a restart");
        assert_eq!(notices.end_of(Some(2), None), None);
        assert_eq!(notices.end_of(None, None), None);
        // Renewed without an end.
        assert_eq!(notices.end_of(Some(1), Some(None)), None);
        assert_eq!(notices.end_of(Some(1), None), None);

        assert!(notices.may_ask(NOW));
        let mut notices = Notices::read(&notices.json());
        assert!(!notices.may_ask(NOW + DAY_MS - 1));
        assert!(notices.may_ask(NOW + DAY_MS));
        assert!(notices.may_ask(NOW), "the clock was set back");
        assert_eq!(Notices::read(&json!("odd")), Notices::default());
    }

    #[test]
    fn the_containers_memory_is_read() {
        let folder = portalcast_base::testing::TempFolder::new("cgroup");
        assert_eq!(Memory::read(&folder.0), Memory::default());
        let put = |name: &str, text: &str| std::fs::write(folder.0.join(name), text).unwrap();
        put("memory.max", "max\n");
        put("memory.stat", "anon 950\nfile 70\n");
        put("memory.events", "low 0\noom 2\noom_kill 1\n");
        assert_eq!(Memory::read(&folder.0).used, None, "no limit");
        put("memory.max", "1000\n");
        let memory = Memory::read(&folder.0);
        assert_eq!((memory.used, memory.kills), (Some((950, 1000)), 1));
        assert!(memory.is_short());
    }
}
