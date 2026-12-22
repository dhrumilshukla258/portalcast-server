//! A profile's changes to the word lists that titles are cleaned with (src/content/titleWords.ts,
//! src/routes/admin/titleWords.ts): what Admin sees, what may be saved, and where it is kept. The lists themselves and
//! what they do are title_clean.rs's. rust/tests/cases/admin-profiles.json is recorded from Node.
//!
//! Row: `system_config`, `title_words_<profile>`. One that does not check out any more, or that no patterns can be built
//! from, counts as none; saving one is refused. Whoever cleans titles applies the active profile's
//! (`After::Profile` says that they changed).

#![allow(dead_code)] // wired by the lead

use crate::admin::Refused;
use crate::admin_settings::as_text;
use crate::catalog_page::json_str;
use crate::settings::js_trim;
use crate::time::sequelize_date;
use crate::title_clean::{
    self, CHANNEL_FAMILIES, CHANNEL_SINGLES, CHANNELS, LANGUAGE_ALIASES, QUALITY_TAGS, Rules,
    word_of,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

/// The most words of one list.
const MOST: usize = 300;
/// The most signs of a word that is refused which the message repeats, as JavaScript counts them.
const REPEATED: usize = 40;
/// Words as people type them: letters of any script, digits, spaces and a little punctuation.
static WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\p{L}\p{N}][\p{L}\p{N} &+'.!-]{0,59}$").expect("a pattern that is right")
});
/// One more of the channel families (titleClean.ts CHANNEL_PREFIXES), which `Rules::new` adds by itself.
const UNTOLD: (&str, &[&str]) = ("Untold", &["UK"]);

pub fn row_of(profile: i64) -> String {
    format!("title_words_{profile}")
}

/// One profile's changes, checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edits {
    /// A spelling and its language.
    languages_add: Vec<(String, String)>,
    languages_remove: Vec<String>,
    tags_add: Vec<String>,
    tags_remove: Vec<String>,
    channels_add: Vec<String>,
    channels_remove: Vec<String>,
}

/// `text.trim().replace(/\s+/g, " ")`.
fn tidy(text: &str) -> String {
    let is_space = |c: char| js_trim(c.encode_utf8(&mut [0; 4])).is_empty();
    let words = text.split(is_space).filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

fn beginning(text: &str) -> String {
    let mut units = 0;
    let fits = |c: &char| {
        units += c.len_utf16();
        units <= REPEATED
    };
    text.chars().take_while(fits).collect()
}

/// One word, tidied. None: it was not there at all.
fn word(raw: Option<&Value>, what: &str) -> Result<String, Refused> {
    let written = raw.map_or("undefined".into(), as_text);
    let is_there = raw.is_some_and(|raw| !raw.is_null());
    let text = tidy(&written);
    if is_there && WORD.is_match(&text) {
        return Ok(text);
    }
    let written = beginning(&written);
    Err(Refused::bad(format!("{what}: \"{written}\" is not a word")))
}

/// A list without repeats, in small letters unless `keeps_case` (an added channel is its badge as typed).
fn words(raw: &Value, what: &str, keeps_case: bool) -> Result<Vec<String>, Refused> {
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let Some(list) = raw.as_array() else {
        return Err(Refused::bad(format!("{what} must be a list")));
    };
    if list.len() > MOST {
        let message = format!("{what}: at most {MOST} words");
        return Err(Refused::bad(message));
    }
    let (mut seen, mut all) = (HashSet::new(), Vec::new());
    for raw in list {
        let typed = word(Some(raw), what)?;
        let small = typed.to_lowercase();
        if seen.insert(small.clone()) {
            all.push(if keeps_case { typed } else { small });
        }
    }
    Ok(all)
}

/// `text.charAt(0).toUpperCase() + text.slice(1)`: a letter of two units stays.
fn begun_large(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.len_utf16() == 1 => first.to_uppercase().chain(chars).collect(),
        _ => text.into(),
    }
}

/// What Admin sent, checked and tidied. A message repeats the word that is none, as it was typed.
pub fn clean_words(raw: &Value) -> Result<Edits, Refused> {
    let added: &[Value] = match &raw["languages"]["add"] {
        Value::Null => &[],
        Value::Array(list) if list.len() <= MOST => list,
        _ => {
            let message = format!("languages.add must be a list of at most {MOST}");
            return Err(Refused::bad(message));
        }
    };
    let mut languages_add = Vec::with_capacity(added.len());
    for entry in added {
        let spelling = word(entry.get("spelling"), "languages.add spelling")?;
        let language = match &entry["language"] {
            Value::Null => String::new(),
            language => tidy(&as_text(language)),
        };
        if !WORD.is_match(&language) {
            let message = "languages.add needs a spelling and a language";
            return Err(Refused::bad(message));
        }
        languages_add.push((spelling.to_lowercase(), begun_large(&language)));
    }
    let list = |group: &str, name: &str, keeps_case: bool| {
        words(&raw[group][name], &format!("{group}.{name}"), keeps_case)
    };
    Ok(Edits {
        languages_add,
        languages_remove: list("languages", "remove", false)?,
        tags_add: list("tags", "add", false)?,
        tags_remove: list("tags", "remove", false)?,
        channels_add: list("channels", "add", true)?,
        channels_remove: list("channels", "remove", false)?,
    })
}

/// Whether titles can be cleaned with these. Ones that title_clean.rs leaves to Node have no patterns here to fail.
fn can_be_used(edits: &Edits) -> bool {
    let stamp: Value = serde_json::from_str(&edits.json()).unwrap_or_default();
    let applied = title_clean::Edits::from_stamp(&stamp);
    applied.is_none_or(|applied| Rules::try_new(applied.as_ref()).is_ok())
}

fn checked(raw: &Value, can_be_used: impl Fn(&Edits) -> bool) -> Result<Edits, Refused> {
    let edits = clean_words(raw)?;
    if can_be_used(&edits) {
        return Ok(edits);
    }
    let message = "These lists are too large to clean titles with: remove some words";
    Err(Refused::bad(message))
}

/// What Admin sent, when it may be saved.
pub fn to_save(raw: &Value) -> Result<Edits, Refused> {
    checked(raw, can_be_used)
}

fn texts<S: AsRef<str>>(all: &[S]) -> String {
    let all: Vec<_> = all.iter().map(|text| json_str(text.as_ref())).collect();
    format!("[{}]", all.join(","))
}

impl Edits {
    /// As it is stored and shown.
    pub fn json(&self) -> String {
        let one = |(spelling, language): &(String, String)| {
            let (spelling, language) = (json_str(spelling), json_str(language));
            format!(r#"{{"spelling":{spelling},"language":{language}}}"#)
        };
        let languages: Vec<_> = self.languages_add.iter().map(one).collect();
        let languages = format!("[{}]", languages.join(","));
        let group = |add: String, remove: &[String]| {
            let remove = texts(remove);
            format!(r#"{{"add":{add},"remove":{remove}}}"#)
        };
        format!(
            r#"{{"languages":{},"tags":{},"channels":{}}}"#,
            group(languages, &self.languages_remove),
            group(texts(&self.tags_add), &self.tags_remove),
            group(texts(&self.channels_add), &self.channels_remove),
        )
    }
}

/// The lists nobody changed, as people write their words (titleClean.ts defaultTitleWords).
fn defaults_json() -> String {
    let language = |entry: &(&str, &[&str])| {
        let (language, spellings) = (json_str(entry.0), texts(entry.1));
        format!(r#"{{"language":{language},"spellings":{spellings}}}"#)
    };
    let languages: Vec<_> = LANGUAGE_ALIASES.iter().map(language).collect();
    let tags: Vec<_> = QUALITY_TAGS.iter().map(|tag| word_of(tag)).collect();
    // In the order JavaScript sorts them in: they are ASCII.
    let mut channels = BTreeSet::new();
    for (base, rest) in CHANNEL_FAMILIES.iter().chain([&UNTOLD]) {
        channels.insert(word_of(base));
        channels.extend(
            rest.iter()
                .map(|more| word_of(&format!(r"{base}\s+{more}"))),
        );
    }
    channels.extend(CHANNEL_SINGLES.iter().map(|name| word_of(name)));
    for (name, spellings) in CHANNELS {
        channels.insert(name.to_lowercase());
        channels.extend(spellings.iter().map(|spelling| (*spelling).to_string()));
    }
    let channels: Vec<_> = channels.into_iter().collect();
    format!(
        r#"{{"languages":[{}],"tags":{},"channels":{}}}"#,
        languages.join(","),
        texts(&tags),
        texts(&channels)
    )
}

/// A profile's changes. None: it has none that check out.
pub fn read(c: &Connection, profile: i64) -> rusqlite::Result<Option<Edits>> {
    let sql = "SELECT value FROM system_config WHERE key = ?1";
    let row = c.query_row(sql, [row_of(profile)], |r| r.get::<_, Option<String>>(0));
    let row = row.optional()?.flatten();
    let row: Option<Value> = row.and_then(|text| serde_json::from_str(&text).ok());
    Ok(row.and_then(|row| to_save(&row).ok()))
}

pub fn store(c: &Connection, profile: i64, edits: &Edits, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
        params![row_of(profile), edits.json(), sequelize_date(now)],
    )?;
    Ok(())
}

/// What Admin shows of a profile.
pub fn describe(c: &Connection, profile: i64, is_active: bool) -> rusqlite::Result<String> {
    let edits = read(c, profile)?.unwrap_or_default().json();
    let defaults = defaults_json();
    Ok(format!(
        r#"{{"profileId":{profile},"active":{is_active},"defaults":{defaults},"edits":{edits}}}"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_lists_are_nodes() {
        let cases = include_str!("../tests/cases/admin-profiles.json");
        let cases: Value = serde_json::from_str(cases).unwrap();
        let ours: Value = serde_json::from_str(&defaults_json()).unwrap();
        assert_eq!(ours, cases["words"]);
    }

    #[test]
    fn words_that_cannot_be_used_are_refused() {
        let sent = json!({ "tags": { "add": ["odd"] } });
        assert!(checked(&sent, |_| true).is_ok());
        let refused = checked(&sent, |_| false).unwrap_err();
        assert_eq!(refused.status, 400);
        assert!(refused.message.contains("too large"));
        assert!(to_save(&sent).is_ok());
    }

    #[test]
    fn words_are_tidied_as_javascript_does_it() {
        let typed = ["\u{a0} Web\u{3000}\u{feff} Series\n", "WEB series", "É!"];
        let edits = clean_words(&json!({ "tags": { "add": typed } })).unwrap();
        assert_eq!(edits.tags_add, ["web series", "é!"]);
        // What is stored is read as the same.
        let stored: Value = serde_json::from_str(&edits.json()).unwrap();
        assert_eq!(clean_words(&stored), Ok(edits));
        let long = json!({ "channels": { "add": ["😀".repeat(30)] } });
        let shown = "😀".repeat(20);
        assert_eq!(
            clean_words(&long).unwrap_err().message,
            format!("channels.add: \"{shown}\" is not a word")
        );
        for pattern in ["(a", "a|b", ".*", "a\\b", "-a", ""] {
            let sent = json!({ "tags": { "add": [pattern] } });
            assert!(clean_words(&sent).is_err(), "{pattern}");
        }
    }
}
