//! Which guide a channel shows, where an admin said so (Admin › Content, a channel's edit row): that of another
//! channel, or none. The one place that decides it: the guide the apps get and Sports walk it (guide.rs), the
//! download leaves out what nobody sees (guide_download.rs), Admin says why a channel has none (admin_content.rs).
//! The same in Node: src/content/guideChoice.ts (rust/tests/cases/guide.json, guide-download.json).
//!
//! - **Stored** as a row of its own kind in `content_overrides`: key `guide_<channel>`, type `guide`,
//!   `target_category_id` the other channel, or null for none. An older version reads only the types it knows. No
//!   profile in the key, as with the other rows there: each profile's ids are in a range of their own.
//! - **The stored guide is never changed.** Without the row the channel shows its own again.
//! - "The guide of X" is the one the provider gives for X, whatever is chosen for X: no chain, no circle, and
//!   two channels whose guides are swapped can each take the other's.
//! - X no longer in the profile's list: the channel shows no guide.
//! - A guide that comes back into use may have run out meanwhile, as nobody asked for it: its channel is marked due
//!   (`system_config`, `epg_due_<profile>_<channel>`) in the step that changes the choice, and asked for soon
//!   (guide_download.rs `fetch_due`).

use crate::time::sequelize_date;
use rusqlite::Connection;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};

/// `item_type` of these rows, and what their key begins with.
pub const KIND: &str = "guide";

/// The key of a channel's row.
pub fn key(channel: &str) -> String {
    format!("{KIND}_{channel}")
}

/// What the ids of a profile begin with in the tables `channels` and `genres` (storage.ts writeChannels).
pub fn row_prefix(profile: Option<i64>) -> String {
    profile.map_or_else(String::new, |p| format!("{p}_"))
}

/// What an admin chose for one channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub channel: String,
    /// The channel whose guide it shows; None: none.
    pub other: Option<String>,
    /// `other` is not in the profile's list.
    pub is_gone: bool,
}

impl Choice {
    /// In a word, for Admin.
    pub fn word(&self) -> &'static str {
        match (&self.other, self.is_gone) {
            (None, _) => "none",
            (_, true) => "gone",
            (_, false) => "channel",
        }
    }

    /// The channel whose guide is shown now.
    pub fn shown(&self) -> Option<&str> {
        self.other.as_deref().filter(|_| !self.is_gone)
    }
}

/// Every choice, ordered by channel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choices(Vec<Choice>);

impl Choices {
    pub fn read(c: &Connection, profile: Option<i64>) -> rusqlite::Result<Choices> {
        let mut statement = c.prepare_cached(
            "SELECT substr(o.item_key, 7), o.target_category_id, \
             o.target_category_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM channels c WHERE c.id = ?1 || o.target_category_id) \
             FROM content_overrides o WHERE o.item_type = 'guide' ORDER BY o.item_key",
        )?;
        let rows = statement.query_map([row_prefix(profile)], |r| {
            Ok(Choice {
                channel: r.get(0)?,
                other: r.get(1)?,
                is_gone: r.get(2)?,
            })
        })?;
        rows.collect::<Result<_, _>>().map(Choices)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn of(&self, channel: &str) -> Option<&Choice> {
        let at = self.0.binary_search_by(|c| c.channel.as_str().cmp(channel));
        at.ok().map(|at| &self.0[at])
    }

    /// What tells one set of choices from another, for tags and kept answers: it goes after the stored guide's
    /// key. Empty without a choice.
    pub fn tag(&self) -> String {
        if self.0.is_empty() {
            return String::new();
        }
        let pairs: Vec<(&str, Option<&str>)> = self
            .0
            .iter()
            .map(|c| (c.channel.as_str(), c.shown()))
            .collect();
        let text = serde_json::to_string(&pairs).unwrap_or_default();
        let hex: String = Sha1::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!(":{hex}")
    }

    /// Who shows which of the stored guides: (channel, place in `stored`), in the stored order, then the channels
    /// the stored guide does not have. A channel without a guide is left out.
    pub fn shown(&self, stored: &[String]) -> Vec<(String, usize)> {
        let places: HashMap<&str, usize> = stored
            .iter()
            .enumerate()
            .map(|(at, id)| (id.as_str(), at))
            .collect();
        let place = |choice: &Choice| places.get(choice.shown()?).copied();
        let known = stored.iter().enumerate().filter_map(|(at, id)| {
            let at = self.of(id).map_or(Some(at), place)?;
            Some((id.clone(), at))
        });
        let new = self.0.iter().filter_map(|choice| {
            let is_new = !places.contains_key(choice.channel.as_str());
            Some((choice.channel.clone(), place(choice).filter(|_| is_new)?))
        });
        known.chain(new).collect()
    }

    /// The channels whose own guide is shown on another one that `is_shown`.
    pub fn sources(&self, is_shown: impl Fn(&str) -> bool) -> HashSet<&str> {
        let shown = self.0.iter().filter(|c| is_shown(&c.channel));
        shown.filter_map(Choice::shown).collect()
    }

    /// Channels whose own guide nobody sees: they show another or none, and are none of `sources`.
    pub fn unseen(&self, sources: &HashSet<&str>) -> HashSet<&str> {
        let all = self.0.iter().map(|c| c.channel.as_str());
        all.filter(|channel| !sources.contains(channel)).collect()
    }
}

fn due_prefix(profile: Option<i64>) -> String {
    let profile = profile.map_or_else(|| "none".to_string(), |p| p.to_string());
    format!("epg_due_{profile}_")
}

/// The channel's own guide is seen again.
pub fn mark_due(
    c: &Connection,
    profile: Option<i64>,
    channel: &str,
    now: u64,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, 'true', ?2, ?2) ON CONFLICT (key) DO NOTHING",
        [format!("{}{channel}", due_prefix(profile)), sequelize_date(now)],
    )?;
    Ok(())
}

/// The profile's channels that are due.
pub fn due(c: &Connection, profile: Option<i64>) -> rusqlite::Result<Vec<String>> {
    let mut statement = c.prepare_cached(
        "SELECT substr(key, length(?1) + 1) FROM system_config WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
    )?;
    let rows = statement.query_map([due_prefix(profile)], |r| r.get(0))?;
    rows.collect()
}

pub fn forget_due(c: &Connection, profile: Option<i64>, channel: &str) -> rusqlite::Result<()> {
    let key = format!("{}{channel}", due_prefix(profile));
    c.execute("DELETE FROM system_config WHERE key = ?1", [key])?;
    Ok(())
}

/// A profile that is deleted: what was due for it.
pub fn forget_all_due(c: &Connection, profile: i64) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM system_config WHERE substr(key, 1, length(?1)) = ?1",
        [due_prefix(Some(profile))],
    )?;
    Ok(())
}

/// The channel shows the guide of `other`, or none (src/content/guideChoice.ts).
pub fn choose_guide(
    c: &Connection,
    channel: &str,
    other: Option<&str>,
    now: u64,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO content_overrides (item_key, item_type, hidden, target_category_id, createdAt, updatedAt) \
         VALUES (?1, ?2, 0, ?3, ?4, ?4) \
         ON CONFLICT (item_key) DO UPDATE SET target_category_id = excluded.target_category_id, updatedAt = excluded.updatedAt",
        rusqlite::params![key(channel), KIND, other, sequelize_date(now)],
    )?;
    Ok(())
}

/// The channel shows its own guide. False: it did already.
pub fn own_guide(c: &Connection, channel: &str) -> rusqlite::Result<bool> {
    let key = key(channel);
    Ok(c.execute("DELETE FROM content_overrides WHERE item_key = ?1", [key])? > 0)
}

#[cfg(any(test, feature = "testing"))]
pub mod tests {
    use super::*;

    /// A database with these channels of profile 1 and these choices.
    pub fn database(channels: &[&str], choices: &[(&str, Option<&str>)]) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        c.execute_batch("INSERT INTO config_profiles (id, name, isActive, createdAt, updatedAt) VALUES (1, 'P', 1, '', '')")
            .unwrap();
        for id in channels {
            c.execute(
                "INSERT INTO channels (id, name, profileId, createdAt, updatedAt) VALUES ('1_' || ?1, 'Channel ' || ?1, 1, '', '')",
                [id],
            )
            .unwrap();
        }
        for (channel, other) in choices {
            choose_guide(&c, channel, *other, 1_000).unwrap();
        }
        c
    }

    #[cfg(test)]
    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn a_choice_is_one_step_and_never_a_circle() {
        // 1 and 2 are swapped; 3 shows 1's own guide though 1 shows another; 4 has none; 9 is new.
        let choices = [
            ("1", Some("2")),
            ("2", Some("1")),
            ("3", Some("1")),
            ("4", None),
            ("9", Some("5")),
        ];
        let c = database(&["1", "2", "3", "4", "5", "9"], &choices);
        let choices = Choices::read(&c, Some(1)).unwrap();
        let shown = choices.shown(&ids(&["1", "2", "3", "4", "5"]));
        let want = [("1", 1), ("2", 0), ("3", 0), ("5", 4), ("9", 4)];
        assert_eq!(shown, want.map(|(id, at)| (id.to_string(), at)));
        // 1 and 2 are seen on other channels: only 3, 4 and 9 need not be asked for.
        let sources = choices.sources(|_| true);
        assert_eq!(choices.unseen(&sources), HashSet::from(["3", "4", "9"]));
        // Where 9 is not shown itself, nobody needs 5's guide for it.
        assert!(sources.contains("5") && !choices.sources(|id| id != "9").contains("5"));
    }

    #[test]
    fn a_channel_that_is_gone_leaves_no_guide() {
        let c = database(&["1", "2"], &[("1", Some("2"))]);
        let before = Choices::read(&c, Some(1)).unwrap();
        assert_eq!(before.of("1").unwrap().shown(), Some("2"));
        c.execute("DELETE FROM channels WHERE id = '1_2'", [])
            .unwrap();
        let after = Choices::read(&c, Some(1)).unwrap();
        assert!(after.of("1").unwrap().is_gone);
        // The stored guide still has it until the next refresh.
        assert_eq!(after.shown(&ids(&["1", "2"])), [("2".to_string(), 1)]);
        assert_ne!(before.tag(), after.tag());
        // Another profile's channel of that id is another channel.
        c.execute(
            "INSERT INTO channels (id, profileId, createdAt, updatedAt) VALUES ('2_2', 2, '', '')",
            [],
        )
        .unwrap();
        assert_eq!(Choices::read(&c, Some(1)).unwrap(), after);
    }

    #[test]
    fn marks_are_a_profiles_own() {
        let c = database(&[], &[]);
        for (profile, channel) in [(1, "7"), (1, "a_b"), (1, "7"), (11, "8")] {
            mark_due(&c, Some(profile), channel, 5).unwrap();
        }
        assert_eq!(due(&c, Some(1)).unwrap(), ["7", "a_b"]);
        forget_due(&c, Some(1), "7").unwrap();
        assert_eq!(due(&c, Some(1)).unwrap(), ["a_b"]);
        assert_eq!(due(&c, Some(11)).unwrap(), ["8"]);
        assert!(due(&c, None).unwrap().is_empty());
    }

    #[test]
    fn without_a_choice_nothing_changes() {
        let none = Choices::read(&database(&["1"], &[]), Some(1)).unwrap();
        assert!(none.is_empty() && none.tag().is_empty() && none.sources(|_| true).is_empty());
        assert_eq!(none.shown(&ids(&["7"])), [("7".to_string(), 0)]);
    }
}
