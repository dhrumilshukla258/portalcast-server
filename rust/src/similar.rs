//! "More like this": Node's content/home.ts `similarTitles` and the scoring it is built from
//! (`keyPeople`, `ranksOfPerson`, `similarScores`, `genresAt`), read from the database and
//! Discover's index. rust/tests/cases/similar.json is recorded from Node's own function.
//!
//! Every score is a sum of whole numbers (3, 4, 5, 2) held in an f64: exact, so no rounding
//! can differ from Node's, and no function with a last-digit risk is used. Ties break by rank,
//! so the order does not depend on how the scores were added.

use crate::person::title_ids;
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use std::collections::HashSet;

/// What the port reads of Discover's index (content/discoverIndex.ts). Ranks are positions in
/// `ids`; a genre's ranks ascend without repeats.
pub trait Ranks {
    /// Titles in the index.
    fn count(&self) -> usize;
    fn rank_of(&self, id: &str) -> Option<u32>;
    fn id_at(&self, rank: u32) -> String;
    /// The index's type code (1 movie, 2 series, 0 other).
    fn kind_at(&self, rank: u32) -> u8;
    /// The title's original language, None when it has none.
    fn language_at(&self, rank: u32) -> Option<&str>;
    /// Ascending ranks tagged with the genre; empty for an unknown genre.
    fn genre_ranks(&self, genre: &str) -> &[u32];
    /// Every genre, in the order the index holds them.
    fn genres(&self) -> Vec<&str>;
}

/// A person who defines a title (home.ts keyPeople).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct KeyPerson {
    pub id: i64,
    pub name: String,
    /// 5 for a director or creator, 4 for one of the first five billed cast.
    pub lead: u32,
}

/// Scores per rank with the ranks touched (home.ts `Scores`).
pub(crate) struct Scores {
    pub s: Vec<f64>,
    pub touched: Vec<u32>,
}

impl Scores {
    pub fn new(n: usize) -> Scores {
        Scores {
            s: vec![0.0; n],
            touched: Vec::new(),
        }
    }

    pub fn add(&mut self, rank: u32, v: f64) {
        if self.s[rank as usize] == 0.0 {
            self.touched.push(rank);
        }
        self.s[rank as usize] += v;
    }

    /// Best `limit` ranks passing `keep`, score descending then newest first (lowest rank).
    pub fn top(&self, limit: usize, keep: impl Fn(u32) -> bool) -> Vec<u32> {
        let mut found: Vec<u32> = self
            .touched
            .iter()
            .copied()
            .filter(|&r| self.s[r as usize] > 0.0 && keep(r))
            .collect();
        found.sort_by(|&a, &b| {
            self.s[b as usize]
                .total_cmp(&self.s[a as usize])
                .then(a.cmp(&b))
        });
        found.truncate(limit);
        found
    }
}

fn text(value: ValueRef) -> Option<Option<String>> {
    match value {
        ValueRef::Null => Some(None),
        ValueRef::Text(bytes) => Some(Some(std::str::from_utf8(bytes).ok()?.to_string())),
        _ => None,
    }
}

/// A copy of a title: its content id and its shared people key (people.ts titleKeyOf).
struct Copy {
    id: String,
    key: String,
    group: Option<String>,
}

fn copy(row: &rusqlite::Row) -> Option<Copy> {
    let id = text(row.get_ref(0).ok()?)??;
    let kind = text(row.get_ref(1).ok()?)?;
    let key = match row.get_ref(2).ok()? {
        ValueRef::Null => id.clone(),
        ValueRef::Integer(0) => id.clone(),
        ValueRef::Integer(n) => {
            let kind = if kind.as_deref() == Some("series") {
                "series"
            } else {
                "movie"
            };
            format!("{kind}:{n}")
        }
        _ => return None,
    };
    let group = text(row.get_ref(3).ok()?)?.filter(|g| !g.is_empty());
    Some(Copy { id, key, group })
}

/// catalog/cards.ts titleWithGroup from the database: the title first, then the other copies
/// of its group in stored order. Some(None) for an unknown id.
fn title_with_group(conn: &Connection, id: &str) -> Option<Option<Vec<Copy>>> {
    let mut statement = conn
        .prepare_cached("SELECT id, type, tmdbId, groupKey FROM content_meta WHERE id = ?1")
        .ok()?;
    let mut rows = statement.query([id]).ok()?;
    let Some(row) = rows.next().ok()? else {
        return Some(None);
    };
    let first = copy(row)?;
    let mut members = vec![first];
    if let Some(group) = members[0].group.clone() {
        let mut statement = conn
            .prepare_cached(
                "SELECT id, type, tmdbId, groupKey FROM content_meta WHERE groupKey = ?1",
            )
            .ok()?;
        let mut rows = statement.query([group]).ok()?;
        while let Some(row) = rows.next().ok()? {
            let other = copy(row)?;
            if other.id != members[0].id {
                members.push(other);
            }
        }
    }
    Some(Some(members))
}

/// People who define a title: its directors and creators, and the first five billed cast
/// (home.ts keyPeople), from the people of the first of `keys` that has any (peopleOf).
pub(crate) fn key_people(conn: &Connection, keys: &[&str]) -> Option<Vec<KeyPerson>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT p.id, tp.kind, p.name, tp.role, p.photo, p.tmdbPersonId FROM title_people tp JOIN people p ON p.id = tp.personId
       WHERE tp.titleKey = ? ORDER BY tp.sortOrder",
        )
        .ok()?;
    let mut seen: Vec<&str> = Vec::new();
    for &key in keys {
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let mut rows = statement.query([key]).ok()?;
        let mut out = Vec::new();
        let mut any = false;
        let mut cast = 0;
        while let Some(row) = rows.next().ok()? {
            any = true;
            let ValueRef::Integer(id) = row.get_ref(0).ok()? else {
                return None;
            };
            let kind = text(row.get_ref(1).ok()?)??;
            let name = text(row.get_ref(2).ok()?)??;
            if kind == "director" || kind == "creator" {
                out.push(KeyPerson { id, name, lead: 5 });
            } else if kind == "cast" {
                cast += 1;
                if cast <= 5 {
                    out.push(KeyPerson { id, name, lead: 4 });
                }
            }
        }
        if any {
            return Some(out);
        }
    }
    Some(Vec::new())
}

/// Representative titles of a person, as index ranks (home.ts ranksOfPerson).
pub(crate) fn ranks_of_person(
    conn: &Connection,
    idx: &impl Ranks,
    person: i64,
) -> Option<Vec<u32>> {
    Some(
        title_ids(conn, person)?
            .iter()
            .filter_map(|id| idx.rank_of(id))
            .collect(),
    )
}

/// The genres of a rank (home.ts genresAt), in the index's genre order.
pub(crate) fn genres_at(idx: &impl Ranks, rank: u32) -> Vec<String> {
    idx.genres()
        .into_iter()
        .filter(|g| idx.genre_ranks(g).binary_search(&rank).is_ok())
        .map(str::to_string)
        .collect()
}

/// Titles like the one at rank `r0` (home.ts similarScores): shared genres 3 each, shared
/// people (a director or creator 5, one of the first five billed cast 4), same language 2.
pub(crate) fn similar_scores(
    conn: &Connection,
    idx: &impl Ranks,
    r0: u32,
    people: &[KeyPerson],
    genres_of_rank: impl Fn(u32) -> Vec<String>,
) -> Option<Scores> {
    let mut sc = Scores::new(idx.count());
    for g in genres_of_rank(r0) {
        for &r in idx.genre_ranks(&g) {
            sc.add(r, 3.0);
        }
    }
    for p in people {
        for r in ranks_of_person(conn, idx, p.id)? {
            sc.add(r, f64::from(p.lead));
        }
    }
    if let Some(lang0) = idx.language_at(r0) {
        for i in 0..sc.touched.len() {
            let r = sc.touched[i];
            if idx.language_at(r) == Some(lang0) {
                sc.s[r as usize] += 2.0;
            }
        }
    }
    Some(sc)
}

/// The ids hidden for Discover (overrides.ts getHiddenContentKeySet).
pub(crate) fn hidden_keys(conn: &Connection) -> Option<HashSet<String>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT item_key FROM content_overrides WHERE hidden = 1 AND item_type IN ('movie', 'series')",
        )
        .ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut out = HashSet::new();
    while let Some(row) = rows.next().ok()? {
        out.insert(text(row.get_ref(0).ok()?)??);
    }
    Some(out)
}

/// More Like This for a title (any version's id): up to `limit` representative titles of the
/// same type, most similar first, never a version of the title itself, nothing hidden. Empty
/// when the title is not in the index. None leaves it to Node.
pub fn similar(conn: &Connection, idx: &impl Ranks, id: &str, limit: usize) -> Option<Vec<String>> {
    let Some(members) = title_with_group(conn, id)? else {
        return Some(Vec::new());
    };
    let Some(r0) = members.iter().find_map(|m| idx.rank_of(&m.id)) else {
        return Some(Vec::new());
    };
    let hidden = hidden_keys(conn)?;
    let own: HashSet<u32> = members.iter().filter_map(|m| idx.rank_of(&m.id)).collect();
    let keys = [members[0].id.as_str(), members[0].key.as_str()];
    let people = key_people(conn, &keys)?;
    let sc = similar_scores(conn, idx, r0, &people, |rank| genres_at(idx, rank))?;
    let kind = idx.kind_at(r0);
    Some(
        sc.top(limit, |r| {
            !own.contains(&r)
                && idx.kind_at(r) == kind
                && !hidden.contains(&idx.id_at(r))
                && sc.s[r as usize] >= 6.0
        })
        .into_iter()
        .map(|r| idx.id_at(r))
        .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use serde_json::Value;
    use std::collections::HashMap;

    /// The recorded index, in memory.
    struct Recorded {
        ids: Vec<String>,
        rank: HashMap<String, u32>,
        kind: Vec<u8>,
        lang: Vec<Option<String>>,
        genres: Vec<(String, Vec<u32>)>,
    }

    impl Ranks for Recorded {
        fn count(&self) -> usize {
            self.ids.len()
        }
        fn rank_of(&self, id: &str) -> Option<u32> {
            self.rank.get(id).copied()
        }
        fn id_at(&self, rank: u32) -> String {
            self.ids[rank as usize].clone()
        }
        fn kind_at(&self, rank: u32) -> u8 {
            self.kind[rank as usize]
        }
        fn language_at(&self, rank: u32) -> Option<&str> {
            self.lang[rank as usize].as_deref()
        }
        fn genre_ranks(&self, genre: &str) -> &[u32] {
            self.genres
                .iter()
                .find(|(g, _)| g == genre)
                .map_or(&[][..], |(_, r)| r)
        }
        fn genres(&self) -> Vec<&str> {
            self.genres.iter().map(|(g, _)| g.as_str()).collect()
        }
    }

    fn recorded(index: &Value) -> Recorded {
        let ids: Vec<String> = index["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        Recorded {
            rank: ids
                .iter()
                .enumerate()
                .map(|(i, id)| (id.clone(), i as u32))
                .collect(),
            kind: index["type"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect(),
            lang: index["lang"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().map(str::to_string))
                .collect(),
            genres: index["genres"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| {
                    (
                        g[0].as_str().unwrap().to_string(),
                        g[1].as_array()
                            .unwrap()
                            .iter()
                            .map(|r| r.as_u64().unwrap() as u32)
                            .collect(),
                    )
                })
                .collect(),
            ids,
        }
    }

    #[test]
    fn similar_titles_match_nodes_function() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let text = std::fs::read_to_string(dir.join("similar.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        // Node's temporary database had duplicate tag rows, which the index forbids.
        for table in ["genres", "countries", "themes"] {
            conn.execute_batch(&format!("DROP INDEX `idx_content_{table}_value_contentId`"))
                .unwrap();
        }
        fill(&conn, &data["tables"]);
        let idx = recorded(&data["index"]);
        let mut answered = 0;
        let mut nonempty = 0;
        for case in data["cases"].as_array().unwrap() {
            let id = case["id"].as_str().unwrap();
            let limit = case["limit"].as_u64().unwrap() as usize;
            let want: Vec<&str> = case["ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let tx = conn.unchecked_transaction().unwrap();
            let got = similar(&tx, &idx, id, limit).unwrap_or_else(|| panic!("{id}: no answer"));
            assert_eq!(got, want, "{id} limit {limit}");
            answered += 1;
            nonempty += usize::from(!want.is_empty());
        }
        assert!(answered >= 25, "{answered} answered");
        assert!(nonempty >= 20, "{nonempty} with titles");
    }
}
