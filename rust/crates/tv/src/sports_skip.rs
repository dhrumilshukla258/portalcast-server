//! The channels Sports never shows a game on (src/content/sports.ts replayChannels): those of a group whose
//! name says "replay", and those the admin named in `sportsExcludedChannels`. Read from the database and
//! kept for ten minutes, or until the setting changes, as Node does.

use crate::catalog_groups::{active_profile, strip_id};
use crate::sports_match::is_js_space;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const KEPT: Duration = Duration::from_secs(600);

struct Held {
    at: Instant,
    named: Vec<String>,
    ids: Vec<String>,
}

pub struct Skipped {
    database: PathBuf,
    held: Mutex<Option<Held>>,
}

impl Skipped {
    pub fn new(database: PathBuf) -> Skipped {
        Skipped {
            database,
            held: Mutex::default(),
        }
    }

    /// Their ids, without the profile's number, as the guide has them. None known (no database, no
    /// channels yet): nothing is skipped.
    pub fn ids(&self, named: &[String]) -> Vec<String> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = held.as_ref()
            && held.at.elapsed() < KEPT
            && held.named == named
        {
            return held.ids.clone();
        }
        let conn = crate::db::open(&self.database).ok();
        let ids = conn.and_then(|conn| read(&conn, named)).unwrap_or_default();
        *held = Some(Held {
            at: Instant::now(),
            named: named.to_vec(),
            ids: ids.clone(),
        });
        ids
    }
}

/// sports.ts channelNameKey: case, spaces and "|" do not count.
fn name_key(name: &str) -> String {
    let is_space = |c: char| c == '|' || u16::try_from(c as u32).is_ok_and(is_js_space);
    let lower = name.to_lowercase();
    let words = lower.split(is_space).filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

/// `String(value ?? "")` of a stored name.
fn text(value: Sql) -> String {
    match value {
        Sql::Text(text) => text,
        Sql::Integer(n) => n.to_string(),
        _ => String::new(),
    }
}

fn read(conn: &Connection, named: &[String]) -> Option<Vec<String>> {
    let profile = active_profile(conn)?;
    let mut groups = HashSet::new();
    let mut statement = conn
        .prepare(
            "SELECT id, title FROM genres WHERE type = 'channel' AND (?1 IS NULL OR profileId = ?1)",
        )
        .ok()?;
    let mut rows = statement.query([profile]).ok()?;
    while let Some(row) = rows.next().ok()? {
        if text(row.get(1).ok()?)
            .to_ascii_lowercase()
            .contains("replay")
        {
            let id: String = row.get(0).ok()?;
            groups.insert(strip_id(&id, "channel").to_string());
        }
    }
    let named: HashSet<String> = named
        .iter()
        .map(|name| name_key(name))
        .filter(|name| !name.is_empty())
        .collect();
    if groups.is_empty() && named.is_empty() {
        return Some(Vec::new());
    }
    let mut ids = Vec::new();
    let mut statement = conn
        .prepare("SELECT id, name, tv_genre_id FROM channels WHERE ?1 IS NULL OR profileId = ?1")
        .ok()?;
    let mut rows = statement.query([profile]).ok()?;
    while let Some(row) = rows.next().ok()? {
        let of_replays = groups.contains(&text(row.get(2).ok()?));
        if of_replays || named.contains(&name_key(&text(row.get(1).ok()?))) {
            let id: String = row.get(0).ok()?;
            // storage.ts readChannels: `id.replace(/^\d+_/, "")`.
            let digits = id.bytes().take_while(u8::is_ascii_digit).count();
            let bare = id[digits..].strip_prefix('_').filter(|_| digits > 0);
            ids.push(bare.unwrap_or(&id).to_string());
        }
    }
    Some(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use serde_json::json;

    #[test]
    fn replay_groups_and_named_channels_are_skipped() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        fill(
            &conn,
            &json!({
                "config_profiles": [
                    { "id": 2, "name": "P", "config": "{}", "isActive": 1, "isEnabled": 1 }
                ],
                "genres": [
                    { "id": "2_channel_10", "title": "SPORTS REPLAYS", "type": "channel", "profileId": 2 },
                    { "id": "2_channel_11", "title": "News", "type": "channel", "profileId": 2 },
                    { "id": "2_movie_11", "title": "Replay films", "type": "movie", "profileId": 2 },
                    { "id": "3_channel_11", "title": "Replays", "type": "channel", "profileId": 3 }
                ],
                "channels": [
                    { "id": "2_501", "name": "A", "tv_genre_id": "10", "profileId": 2 },
                    { "id": "2_502", "name": " Zee |  Business", "tv_genre_id": "11", "profileId": 2 },
                    { "id": "2_503", "name": "Zee News", "tv_genre_id": "11", "profileId": 2 },
                    { "id": "3_504", "name": "ZEE BUSINESS", "tv_genre_id": "10", "profileId": 3 }
                ]
            }),
        );
        let named = ["ZEE BUSINESS".to_string(), " | ".to_string()];
        assert_eq!(read(&conn, &named).unwrap(), ["501", "502"]);
        assert_eq!(read(&conn, &[]).unwrap(), ["501"]);
        conn.execute("DELETE FROM genres", []).unwrap();
        assert_eq!(read(&conn, &[]).unwrap(), [""; 0]);
    }
}
