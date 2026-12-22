//! The version of the catalog's answers (src/infra/answerVersion.ts): `boot.seq.overrides.inputs.profile`.
//! The apps ask for lists and screens at this version and keep the answers for a year, so the one thing
//! it must never do is stay the same when an answer may have changed. Moving without need costs
//! each app one fetch of the screens it opens.
//!
//! - `boot`: this start (new code never serves an answer kept from old code);
//! - `seq`: the change log's position (catalog_triggers.rs), read from the database;
//! - `overrides`, `inputs`: what the log does not show, told with `note`;
//! - `profile`: the active IPTV profile.
//!
//! **No version comes twice.** `inputs` only grows, and it grows whenever anything else could go
//! back: the log's position (a log begun again), the profile (switched there and back). It also grows
//! when a setting was saved that nobody told of and when the database's schema changed (triggers go
//! with their table). Node does none of these.
//!
//! **After the write.** `note` is called once the write can be read, never before: an answer made in
//! between would hold the old data under the new version for a year.

#![allow(dead_code)] // wired by the lead

use std::hash::{DefaultHasher, Hash, Hasher};

/// Something answers depend on changed, and the change log does not show it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    /// A setting was saved or reset.
    Setting,
    /// The content manager, or a stream that failed too often.
    Override,
    /// A player reported another picture size.
    MediaInfo,
    /// services/discoverCache.ts clearDiscoverCache: enrichment, a library scan, edits. For anything
    /// else that has no name here, too.
    TitlesCleared,
    /// The active profile is now this one, or was changed.
    Profile(i64),
}

/// A version taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Parts {
    pub boot: String,
    pub seq: i64,
    pub overrides: u64,
    pub inputs: u64,
    pub profile: i64,
}

impl Parts {
    pub fn read(version: &str) -> Option<Parts> {
        let mut parts = version.split('.');
        let read = Parts {
            boot: parts.next().filter(|b| !b.is_empty())?.to_string(),
            seq: parts.next()?.parse().ok()?,
            overrides: parts.next()?.parse().ok()?,
            inputs: parts.next()?.parse().ok()?,
            profile: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(read)
    }
}

impl std::fmt::Display for Parts {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let Parts {
            boot,
            seq,
            overrides,
            inputs,
            profile,
        } = self;
        write!(f, "{boot}.{seq}.{overrides}.{inputs}.{profile}")
    }
}

/// What one look at the database found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// The change log's highest number (0: empty); None: there is no log.
    pub newest: Option<i64>,
    /// The active profile (0: none).
    pub profile: i64,
    /// How many settings are saved, and when the last one was.
    pub settings: (i64, String),
    /// SQLite's own count of schema changes.
    pub schema: i64,
}

/// This many looks in a row that failed (30 s), and there is no version until one succeeds: the apps
/// then keep answers for minutes, not a year.
const FAILED_LOOKS: u32 = 6;

/// The version as it is counted here.
pub struct Counted {
    boot: String,
    overrides: u64,
    inputs: u64,
    profile: i64,
    last: Option<Look>,
    /// `note(Setting)` since the last look: the look need not count that one again.
    setting_told: bool,
    failed: u32,
    /// A usable snapshot file is there.
    has_file: bool,
}

/// Eight hex digits no earlier start had.
pub fn new_boot() -> String {
    let mut raw = [0u8; 4];
    if getrandom::fill(&mut raw).is_err() {
        // Without chance, the time and the process tell two starts apart.
        let mut hash = DefaultHasher::new();
        (crate::time::now_ms(), std::process::id()).hash(&mut hash);
        raw = (hash.finish() as u32).to_le_bytes();
    }
    format!("{:08x}", u32::from_be_bytes(raw))
}

impl Counted {
    pub fn new(boot: String) -> Counted {
        Counted {
            boot,
            overrides: 0,
            inputs: 0,
            profile: 0,
            last: None,
            setting_told: false,
            failed: 0,
            has_file: false,
        }
    }

    pub fn note(&mut self, what: Input) {
        match what {
            Input::Override => self.overrides += 1,
            Input::Setting => {
                self.setting_told = true;
                self.inputs += 1;
            }
            Input::MediaInfo | Input::TitlesCleared => self.inputs += 1,
            Input::Profile(id) => {
                self.profile = id;
                self.inputs += 1;
            }
        }
    }

    pub fn saw(&mut self, look: Look, has_file: bool) {
        if let Some(last) = &self.last {
            let settings = last.settings != look.settings && !self.setting_told;
            if last.newest > look.newest
                || last.schema != look.schema
                || settings
                || self.profile != look.profile
            {
                self.inputs += 1;
            }
        }
        self.setting_told = false;
        self.failed = 0;
        self.has_file = has_file;
        self.profile = look.profile;
        self.last = Some(look);
    }

    /// A look that could not read the database.
    pub fn failed(&mut self) {
        self.failed = self.failed.saturating_add(1);
    }

    pub fn parts(&self) -> Option<Parts> {
        let seq = self.last.as_ref()?.newest?;
        (self.has_file && self.failed < FAILED_LOOKS).then(|| Parts {
            boot: self.boot.clone(),
            seq,
            overrides: self.overrides,
            inputs: self.inputs,
            profile: self.profile,
        })
    }

    /// None: nothing may be kept for a year (no log, no usable file, or the database is not readable).
    pub fn version(&self) -> Option<String> {
        self.parts().map(|parts| parts.to_string())
    }
}

/// What catalog answers take from Node's stamp (src/infra/answerStamp.ts) beside the database: when
/// this changes, answers do.
pub fn answers_hash(stamp: &crate::api::Stamp) -> u64 {
    let mut hash = DefaultHasher::new();
    let mut logos: Vec<_> = stamp.channel_logos.iter().flatten().collect();
    logos.sort();
    logos.hash(&mut hash);
    stamp.live_channels.hash(&mut hash);
    stamp.is_portal.hash(&mut hash);
    format!("{:?}{:?}", stamp.title_words, stamp.channel_groups).hash(&mut hash);
    hash.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn look(newest: i64) -> Look {
        Look {
            newest: Some(newest),
            profile: 1,
            settings: (2, "a".into()),
            schema: 7,
        }
    }

    #[test]
    fn a_version_is_read_as_it_is_written() {
        let parts = Parts::read("ab12cd34.120.3.44.1").unwrap();
        assert_eq!((parts.seq, parts.overrides, parts.inputs), (120, 3, 44));
        assert_eq!(parts.to_string(), "ab12cd34.120.3.44.1");
        for odd in ["", "a.1.2.3", "a.1.2.3.4.5", ".1.2.3.4", "a.x.2.3.4"] {
            assert_eq!(Parts::read(odd), None, "{odd}");
        }
    }

    #[test]
    fn no_version_without_a_log_a_file_or_a_database() {
        let mut counted = Counted::new("b".into());
        assert_eq!(counted.version(), None);
        counted.saw(look(5), false);
        assert_eq!(counted.version(), None);
        counted.saw(look(5), true);
        assert_eq!(counted.version().as_deref(), Some("b.5.0.0.1"));
        for _ in 1..FAILED_LOOKS {
            counted.failed();
            assert!(counted.version().is_some());
        }
        counted.failed();
        assert_eq!(counted.version(), None);
        counted.saw(look(5), true);
        assert_eq!(counted.version().as_deref(), Some("b.5.0.0.1"));
        let gone = Look {
            newest: None,
            ..look(5)
        };
        counted.saw(gone, true);
        assert_eq!(counted.version(), None);
        counted.saw(look(5), true);
        assert_eq!(
            counted.version().as_deref(),
            Some("b.5.0.1.1"),
            "nobody knows what was not logged"
        );
    }

    /// Everything that can go back: the version never does.
    #[test]
    fn no_version_comes_twice() {
        let mut counted = Counted::new("b".into());
        let mut seen = HashSet::new();
        let mut moved = |counted: &Counted| assert!(seen.insert(counted.version()), "came twice");
        counted.saw(look(10), true);
        moved(&counted);
        for step in [
            look(11),
            look(3), // the log began again
            look(11),
            Look {
                profile: 2,
                ..look(11)
            },
            look(11), // the profile switched back
            Look {
                settings: (3, "b".into()),
                ..look(11)
            },
            look(11), // the setting was reset
            Look {
                schema: 8,
                ..look(11)
            },
        ] {
            counted.saw(step, true);
            moved(&counted);
        }
        for what in [
            Input::Setting,
            Input::Override,
            Input::MediaInfo,
            Input::TitlesCleared,
            Input::Profile(1),
        ] {
            counted.note(what);
            moved(&counted);
        }
    }

    #[test]
    fn a_setting_counts_once() {
        let mut counted = Counted::new("b".into());
        counted.saw(look(1), true);
        counted.note(Input::Setting);
        let told = counted.version();
        let saved = Look {
            settings: (3, "b".into()),
            ..look(1)
        };
        counted.saw(saved.clone(), true);
        assert_eq!(counted.version(), told);
        counted.saw(saved.clone(), true);
        assert_eq!(counted.version(), told);
    }

    #[test]
    fn two_starts_differ() {
        let (a, b) = (new_boot(), new_boot());
        assert_ne!(a, b);
        assert!(a.len() == 8 && a.bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn answers_are_told_apart_by_what_they_show() {
        let stamp =
            |json: serde_json::Value| answers_hash(&crate::api::Stamp::from_json(&json).unwrap());
        let base = serde_json::json!({
            "iptv": "online", "isPortal": true, "channelGroups": ["1"], "titleWords": null,
            "channelLogos": { "One": "/a.png", "Two": "/b.png", "Three": "/c.png" }, "liveChannels": ["One"],
        });
        let same = stamp(base.clone());
        let mut other = base.clone();
        other["iptv"] = "offline".into();
        other["catalogVersion"] = "b.2.0.0.1".into();
        assert_eq!(stamp(other), same, "not in catalog answers");
        for (key, value) in [
            ("channelLogos", serde_json::json!({ "One": "/a.png" })),
            ("liveChannels", serde_json::json!([])),
            ("channelGroups", serde_json::json!([])),
            ("isPortal", false.into()),
        ] {
            let mut other = base.clone();
            other[key] = value;
            assert_ne!(stamp(other), same, "{key}");
        }
    }
}
