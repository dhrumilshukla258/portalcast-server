#![allow(dead_code)] // wired by the lead
//! Cast and crew, stored once (src/content/people.ts): `people` has one row per person,
//! `title_people` who is in a title. Every copy of a title TMDB knows shares one list, under
//! `<type>:<tmdbId>`; any other title has its own, under its id.
//!
//! Not as Node: only what differs is written. Node deletes a title's list and writes it again each
//! time, and every write moves the catalog's version (src/content/catalog/changes.ts), which makes
//! every app fetch its screens again. The rows are the same.

use crate::catalog_page::Kind;
use crate::match_rules::is_space;
use crate::tmdb_meta::Person;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::{HashMap, HashSet};

/// TMDB's w185 photos are stored as their path ("/abc.jpg").
const TMDB_W185: &str = "https://image.tmdb.org/t/p/w185";

pub(crate) fn pack_photo(photo: &str) -> &str {
    match photo.strip_prefix(TMDB_W185) {
        Some(path) if path.starts_with('/') => path,
        _ => photo,
    }
}

/// people.ts titleKeyOf: the key of a title's cast list.
pub fn title_key(kind: Kind, id: &str, tmdb_id: Option<i64>) -> String {
    match (tmdb_id.filter(|n| *n != 0), kind) {
        (Some(n), Kind::Movie) => format!("movie:{n}"),
        (Some(n), Kind::Series) => format!("series:{n}"),
        (None, _) => id.to_string(),
    }
}

/// people.ts uniqueTmdbPersonByName: whom a name without an id (from an NFO) means. Only a name of
/// two words or more that exactly one TMDB person carries; anything else would be a guess.
pub(crate) fn unique_tmdb_person(conn: &Connection, name: &str) -> rusqlite::Result<Option<i64>> {
    if name.split(is_space).filter(|w| !w.is_empty()).count() < 2 {
        return Ok(None);
    }
    let ids: Vec<i64> = conn
        .prepare_cached(
            "SELECT id FROM people WHERE name = ?1 AND tmdbPersonId IS NOT NULL LIMIT 2",
        )?
        .query_map([name], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(match ids[..] {
        [id] => Some(id),
        _ => None,
    })
}

/// A person TMDB has: name and photo as TMDB gives them now. A known gender (1 to 3) wins; "TMDB
/// has none" (0) only replaces "not asked yet" (NULL).
const KEEP_PERSON: &str = "
    INSERT INTO people (tmdbPersonId, name, photo, gender) VALUES (?1, ?2, ?3, ?4)
    ON CONFLICT(tmdbPersonId) DO UPDATE SET
        name = excluded.name,
        photo = COALESCE(excluded.photo, people.photo),
        gender = CASE WHEN excluded.gender > 0 THEN excluded.gender ELSE COALESCE(people.gender, excluded.gender) END
    WHERE people.name IS NOT excluded.name
        OR people.photo IS NOT COALESCE(excluded.photo, people.photo)
        OR people.gender IS NOT CASE WHEN excluded.gender > 0 THEN excluded.gender ELSE COALESCE(people.gender, excluded.gender) END";

fn person_with_id(t: &Transaction, tmdb_id: i64, p: &Person) -> rusqlite::Result<i64> {
    t.prepare_cached(KEEP_PERSON)?.execute(params![
        tmdb_id,
        p.name,
        p.photo.as_deref().map(pack_photo),
        p.gender
    ])?;
    t.prepare_cached("SELECT id FROM people WHERE tmdbPersonId = ?1")?
        .query_row([tmdb_id], |r| r.get(0))
}

fn person_by_name(t: &Transaction, p: &Person) -> rusqlite::Result<i64> {
    if let Some(id) = unique_tmdb_person(t, &p.name)? {
        return Ok(id);
    }
    let known = t
        .prepare_cached("SELECT id FROM people WHERE tmdbPersonId IS NULL AND name = ?1 LIMIT 1")?
        .query_row([&p.name], |r| r.get(0))
        .optional()?;
    if let Some(id) = known {
        return Ok(id);
    }
    t.prepare_cached("INSERT INTO people (tmdbPersonId, name, photo) VALUES (NULL, ?1, ?2)")?
        .execute(params![p.name, p.photo.as_deref().map(pack_photo)])?;
    Ok(t.last_insert_rowid())
}

/// (person, kind, role, order)
type Credit = (i64, String, Option<String>, i64);

/// people.ts storePeople: `people` become the whole cast and crew of the title `key`.
pub fn store_people(t: &Transaction, key: &str, people: &[Person]) -> rusqlite::Result<()> {
    let tmdb_id = |p: &Person| p.tmdb_person_id.filter(|n| *n != 0);
    // Those with an id first: a name of the same list may mean one of them.
    let mut by_id: HashMap<i64, i64> = HashMap::new();
    for p in people {
        if let Some(n) = tmdb_id(p) {
            by_id.insert(n, person_with_id(t, n, p)?);
        }
    }
    let mut by_name: HashMap<&str, i64> = HashMap::new();
    for p in people.iter().filter(|p| tmdb_id(p).is_none()) {
        if !by_name.contains_key(p.name.as_str()) {
            by_name.insert(&p.name, person_by_name(t, p)?);
        }
    }

    // One credit per person, kind and role, as the table's index has it.
    let mut seen = HashSet::new();
    let mut credits: Vec<Credit> = Vec::with_capacity(people.len());
    for p in people {
        let id = match tmdb_id(p) {
            Some(n) => by_id.get(&n),
            None => by_name.get(p.name.as_str()),
        };
        if let Some(&id) = id
            && seen.insert((id, p.kind, p.role.as_deref().unwrap_or("")))
        {
            credits.push((id, p.kind.to_string(), p.role.clone(), p.order));
        }
    }

    let stored: Vec<Credit> = t
        .prepare_cached(
            "SELECT personId, kind, role, sortOrder FROM title_people WHERE titleKey = ?1 ORDER BY rowid",
        )?
        .query_map([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    if stored == credits {
        return Ok(());
    }
    t.prepare_cached("DELETE FROM title_people WHERE titleKey = ?1")?
        .execute([key])?;
    let mut insert = t.prepare_cached(
        "INSERT OR IGNORE INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (id, kind, role, order) in &credits {
        insert.execute(params![key, id, kind, role, order])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // What is stored is replayed against Node's rows in title_store.rs.

    #[test]
    fn photos_and_keys() {
        assert_eq!(
            pack_photo("https://image.tmdb.org/t/p/w185/a.jpg"),
            "/a.jpg"
        );
        for as_it_is in [
            "https://image.tmdb.org/t/p/w1850/a.jpg",
            "http://nfo.invalid/a.jpg",
            "/a.jpg",
            "",
        ] {
            assert_eq!(pack_photo(as_it_is), as_it_is);
        }
        assert_eq!(title_key(Kind::Movie, "movie_1", Some(5)), "movie:5");
        assert_eq!(title_key(Kind::Series, "series_1", Some(5)), "series:5");
        assert_eq!(title_key(Kind::Series, "series_1", Some(0)), "series_1");
        assert_eq!(title_key(Kind::Movie, "movie_L1", None), "movie_L1");
    }
}
