//! Subtitles viewers kept on (src/content/subtitleChoices.ts). An app reports the one that stayed on for a
//! good part of a film or an episode; the search then lists it first for everyone who watches the same
//! file, with how many kept it on and the timing they used.
//!
//! One row in `subtitle_choices` for each viewer, file and language; the latest choice counts.

use crate::settings::js_trim;
use crate::stream_tokens::{Entry, ItemType};
use crate::subtitle_search::Found;
use crate::subtitle_text::Id;
use crate::time::parse_sequelize_date;
use rusqlite::{Connection, OptionalExtension, params};

/// The film or episode a token was made for (playingItemOf). Each file of a library's title is one of
/// its own: they are timed differently.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub profile: i64,
    pub kind: &'static str,
    pub id: String,
}

impl Item {
    pub fn of(entry: &Entry, active: i64) -> Option<Item> {
        let kind = entry.meta.item_type.filter(|k| *k != ItemType::Live)?;
        let file = entry.resource.strip_prefix("local:");
        let is_number =
            |d: &&str| (1..=12).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit());
        let id = match file.filter(is_number) {
            Some(number) => format!("LF{number}"),
            None => js_trim(entry.meta.item_id.as_deref().unwrap_or("")).to_string(),
        };
        let is_usable = !id.is_empty() && id.encode_utf16().count() <= 64;
        is_usable.then(|| Item {
            profile: entry.meta.profile_id.unwrap_or(active),
            kind: kind.as_str(),
            id,
        })
    }
}

/// A subtitle viewers kept on: how many, and the timing most of them used.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Choice {
    pub key: String,
    pub count: usize,
    pub delay_ms: i64,
    pub label: Option<String>,
}

/// keptFor: the most viewers first, then the latest.
pub(crate) fn choices(
    conn: &Connection,
    item: &Item,
    language: &str,
) -> rusqlite::Result<Vec<Choice>> {
    struct Group {
        key: String,
        delays: Vec<i64>,
        label: Option<String>,
        at: u64,
    }
    let mut rows = conn.prepare_cached(
        "SELECT subtitleKey, delayMs, label, updatedAt FROM subtitle_choices \
         WHERE profileId = ?1 AND itemType = ?2 AND itemId = ?3 AND lang = ?4",
    )?;
    let mut rows = rows.query(params![item.profile, item.kind, item.id, language])?;
    let mut groups: Vec<Group> = Vec::new();
    while let Some(row) = rows.next()? {
        let (key, delay): (String, Option<i64>) = (row.get(0)?, row.get(1)?);
        let (label, at): (Option<String>, String) = (row.get(2)?, row.get(3)?);
        let at = parse_sequelize_date(&at).unwrap_or(0);
        let place = groups.iter().position(|g| g.key == key);
        let place = place.unwrap_or_else(|| {
            groups.push(Group {
                key,
                delays: Vec::new(),
                label: None,
                at: 0,
            });
            groups.len() - 1
        });
        let group = &mut groups[place];
        group.delays.push(delay.unwrap_or(0));
        if label.as_ref().is_some_and(|l| !l.is_empty()) && at >= group.at {
            group.label = label;
        }
        group.at = group.at.max(at);
    }
    groups.sort_by(|a, b| b.delays.len().cmp(&a.delays.len()).then(b.at.cmp(&a.at)));
    let chosen = groups.into_iter().map(|group| Choice {
        count: group.delays.len(),
        delay_ms: median(group.delays),
        key: group.key,
        label: group.label,
    });
    Ok(chosen.collect())
}

/// In steps of 50 ms.
fn median(mut delays: Vec<i64>) -> i64 {
    delays.sort_unstable();
    let middle = delays.len() / 2;
    let value = if delays.len() % 2 == 1 {
        delays[middle] as f64
    } else {
        (delays[middle - 1] + delays[middle]) as f64 / 2.0
    };
    js_round(value / 50.0) as i64 * 50
}

/// `Math.round`.
pub(crate) fn js_round(n: f64) -> f64 {
    (n + 0.5).floor()
}

/// withKept: what viewers kept on comes first, also when the search does not know it.
pub(crate) fn with_choices(results: Vec<Found>, chosen: &[Choice], language: &str) -> Vec<Found> {
    if chosen.is_empty() {
        return results;
    }
    let mut all: Vec<Found> = chosen
        .iter()
        .map(|choice| {
            let known = results.iter().rfind(|r| r.download == choice.key);
            let id = Id::of(&choice.key);
            let mut found = known.cloned().unwrap_or_else(|| Found {
                id: Some(choice.key.as_str().into()),
                file: Some(match id {
                    Some(Id::OpenSubtitles(file)) => file.into(),
                    _ => 0.into(),
                }),
                download: choice.key.clone(),
                source: id.map_or("opensubtitles", |id| id.source()),
                language: language.into(),
                release: choice.label.as_deref().unwrap_or("Subtitle").into(),
                downloads: 0.into(),
                is_exact: None,
                kept: None,
            });
            found.kept = Some((choice.count, choice.delay_ms));
            found
        })
        .collect();
    let is_chosen = |r: &Found| chosen.iter().any(|choice| choice.key == r.download);
    all.extend(results.into_iter().filter(|r| !is_chosen(r)));
    all
}

/// recordKept: this viewer's choice for the item and language.
pub(crate) fn keep(
    conn: &Connection,
    item: &Item,
    user: i64,
    language: &str,
    (key, delay, label): (&str, i64, Option<String>),
    now: &str,
) -> rusqlite::Result<()> {
    let read = |row: &rusqlite::Row<'_>| {
        let kept: (i64, String, Option<i64>, Option<String>) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        Ok(kept)
    };
    let held = conn
        .query_row(
            "SELECT id, subtitleKey, delayMs, label FROM subtitle_choices WHERE profileId = ?1 \
             AND itemType = ?2 AND itemId = ?3 AND lang = ?4 AND userId = ?5",
            params![item.profile, item.kind, item.id, language, user],
            read,
        )
        .optional()?;
    let Some((id, held_key, held_delay, held_label)) = held else {
        conn.execute(
            "INSERT INTO subtitle_choices (profileId, itemType, itemId, lang, userId, subtitleKey, \
             label, delayMs, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![
                item.profile,
                item.kind,
                item.id,
                language,
                user,
                key,
                label,
                delay,
                now
            ],
        )?;
        return Ok(());
    };
    let label = label.or_else(|| held_label.clone().filter(|_| held_key == key));
    // Sequelize leaves a row alone when nothing changed.
    if held_key != key || held_delay != Some(delay) || held_label != label {
        conn.execute(
            "UPDATE subtitle_choices SET subtitleKey = ?1, delayMs = ?2, label = ?3, updatedAt = ?4 \
             WHERE id = ?5",
            params![key, delay, label, now, id],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timing_is_the_middle_one() {
        for (delays, want) in [
            (vec![0], 0),
            (vec![260], 250),
            (vec![-260], -250),
            (vec![25], 50),
            (vec![-25], 0),
            (vec![500, -1000, 0], 0),
            (vec![100, 250], 200),
            (vec![60_000, 60_000], 60_000),
        ] {
            assert_eq!(median(delays.clone()), want, "{delays:?}");
        }
    }
}
