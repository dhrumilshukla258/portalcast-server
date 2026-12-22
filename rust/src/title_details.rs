//! GET /api/v2/discover/details for a signed-in viewer: the whole answer, as Node's
//! routes/discover/index.ts `titleDetails` and `discoverDetailsRoute` give it, read from the
//! database alone (content/catalog/cards.ts titleWithGroupFromDb, content/people.ts peopleOf).
//! rust/tests/cases/title-details.json is recorded from Node's own route.
//!
//! Left to Node (None): a request with other query keys or a repeated one, an id that is not
//! one (Node's 400), a stored value of an unexpected type, and a local title's art.

use crate::auth::{Outcome, reply};
use crate::catalog_page::{ImageCtx, proxied_image_url};
use crate::catalog_route::decoded;
use hyper::StatusCode;
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use std::collections::HashMap;

const PATH: &str = "/api/v2/discover/details";
/// content/people.ts TMDB_W185.
const TMDB_W185: &str = "https://image.tmdb.org/t/p/w185/";

/// What a request for a title's details asks.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    /// The content id ("movie_123").
    id: String,
    /// The catalog version the app asks at (httpCaching.ts).
    version: Option<String>,
}

impl Asked {
    /// The request, when it is one this reads as hapi and the route do.
    pub fn read(path: &str, query: Option<&str>) -> Option<Asked> {
        if path != PATH {
            return None;
        }
        let mut given: HashMap<&str, String> = HashMap::new();
        for pair in query?.split('&') {
            let (key, value) = pair.split_once('=')?;
            if !matches!(key, "id" | "type" | "raw" | "v") {
                return None;
            }
            // A repeated name is a list to hapi.
            if given.insert(key, decoded(value)?).is_some() {
                return None;
            }
        }
        let some = |key: &str| given.get(key).filter(|v| !v.is_empty());
        // A content id, or type + the catalog id the apps browse by.
        let id = if let Some(id) = some("id") {
            id.clone()
        } else if let (Some(kind), Some(raw)) = (some("type"), some("raw")) {
            let kind = if kind == "series" { "series" } else { "movie" };
            format!("{kind}_{raw}")
        } else {
            return None;
        };
        let rest = id
            .strip_prefix("movie_")
            .or_else(|| id.strip_prefix("series_"))?;
        let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-');
        if rest.is_empty() || !rest.bytes().all(word) {
            return None;
        }
        Some(Asked {
            id,
            version: given.get("v").cloned(),
        })
    }

    /// The version that makes the answer permanent at this address (httpCaching.ts).
    pub fn pins_at(&self) -> Option<&str> {
        self.version.as_deref()
    }
}

/// A stored value as JS holds it.
#[derive(Clone)]
enum Field {
    Null,
    Text(String),
    Int(i64),
}

impl Field {
    /// The `first` of titleDetails: neither null nor "".
    fn present(&self) -> bool {
        match self {
            Field::Null => false,
            Field::Text(s) => !s.is_empty(),
            Field::Int(_) => true,
        }
    }

    /// JSON.stringify of it.
    fn json(&self) -> Option<String> {
        match self {
            Field::Null => Some("null".into()),
            Field::Text(s) => serde_json::to_string(s).ok(),
            Field::Int(n) => Some(n.to_string()),
        }
    }
}

fn text(value: ValueRef) -> Option<Option<String>> {
    match value {
        ValueRef::Null => Some(None),
        ValueRef::Text(bytes) => Some(Some(std::str::from_utf8(bytes).ok()?.to_string())),
        _ => None,
    }
}

fn whole(value: ValueRef) -> Option<Option<i64>> {
    match value {
        ValueRef::Null => Some(None),
        ValueRef::Integer(n) => Some(Some(n)),
        _ => None,
    }
}

/// A row of content_meta with what the answer reads of it.
struct Member {
    id: String,
    /// people.ts titleKeyOf.
    key: String,
    /// Empty or NULL: no group.
    group: Option<String>,
    /// tagline, ageRating, runtime, studios, collection, originalTitle, premiered, writers, logo.
    fields: Vec<Field>,
}

const COLUMNS: &str = "id, type, tmdbId, groupKey, tagline, ageRating, runtime, studios, collection, originalTitle, premiered, writers, logo";
/// Where each field is among the columns, in the order of `Member::fields`.
const FIELD_COLUMNS: std::ops::Range<usize> = 4..13;
const RUNTIME: usize = 2;

fn member(row: &rusqlite::Row) -> Option<Member> {
    let value = |i: usize| row.get_ref(i).ok();
    let id = text(value(0)?)??;
    let kind = text(value(1)?)?;
    let key = match whole(value(2)?)? {
        Some(tmdb) if tmdb != 0 => {
            let kind = if kind.as_deref() == Some("series") {
                "series"
            } else {
                "movie"
            };
            format!("{kind}:{tmdb}")
        }
        _ => id.clone(),
    };
    let group = text(value(3)?)?.filter(|g| !g.is_empty());
    let mut fields = Vec::new();
    for i in FIELD_COLUMNS {
        fields.push(if i - FIELD_COLUMNS.start == RUNTIME {
            whole(value(i)?)?.map_or(Field::Null, Field::Int)
        } else {
            text(value(i)?)?.map_or(Field::Null, Field::Text)
        });
    }
    Some(Member {
        id,
        key,
        group,
        fields,
    })
}

/// The title and every version of it, the title first, the others in stored order; None when
/// the database cannot be read, Some(None) for an unknown title.
fn title_with_group(conn: &Connection, id: &str) -> Option<Option<Vec<Member>>> {
    let sql = format!("SELECT {COLUMNS} FROM content_meta WHERE id = ?1");
    let mut statement = conn.prepare_cached(&sql).ok()?;
    let mut rows = statement.query([id]).ok()?;
    let Some(row) = rows.next().ok()? else {
        return Some(None);
    };
    let first = member(row)?;
    let mut members = vec![first];
    if let Some(group) = members[0].group.clone() {
        let sql = format!("SELECT {COLUMNS} FROM content_meta WHERE groupKey = ?1 ORDER BY rowid");
        let mut statement = conn.prepare_cached(&sql).ok()?;
        let mut rows = statement.query([group]).ok()?;
        while let Some(row) = rows.next().ok()? {
            let other = member(row)?;
            if other.id != members[0].id {
                members.push(other);
            }
        }
    }
    Some(Some(members))
}

/// One person of a title: `{ id, name, role, photo }` as JSON, and the kind of credit.
struct Person {
    kind: String,
    json: String,
}

/// People of the first key that has any, in billing order (people.ts peopleOf).
fn people_of(conn: &Connection, keys: &[&str], images: &ImageCtx) -> Option<Vec<Person>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT p.id, tp.kind, p.name, tp.role, p.photo, p.tmdbPersonId FROM title_people tp JOIN people p ON p.id = tp.personId
       WHERE tp.titleKey = ? ORDER BY tp.sortOrder",
        )
        .ok()?;
    for key in keys {
        let mut people = Vec::new();
        let mut rows = statement.query([key]).ok()?;
        while let Some(row) = rows.next().ok()? {
            let id = whole(row.get_ref(0).ok()?)??;
            let kind = text(row.get_ref(1).ok()?)??;
            let name = text(row.get_ref(2).ok()?)?;
            let role = text(row.get_ref(3).ok()?)?;
            let photo = text(row.get_ref(4).ok()?)?;
            let json = |s: &Option<String>| match s {
                Some(s) => serde_json::to_string(s).ok(),
                None => Some("null".into()),
            };
            // unpackPhoto, then proxiedImageUrl for a photo that is there.
            let photo = match photo.filter(|p| !p.is_empty()) {
                None => None,
                Some(p) => {
                    let url = match p.strip_prefix('/') {
                        Some(path) => format!("{TMDB_W185}{path}"),
                        None => p,
                    };
                    Some(proxied_image_url(&url, images)?)
                }
            };
            people.push(Person {
                kind,
                json: format!(
                    r#"{{"id":{id},"name":{},"role":{},"photo":{}}}"#,
                    json(&name)?,
                    json(&role)?,
                    json(&photo)?,
                ),
            });
        }
        if !people.is_empty() {
            return Some(people);
        }
    }
    Some(Vec::new())
}

/// The answer for a title, run inside one read transaction.
pub fn answer(conn: &Connection, asked: &Asked, images: &ImageCtx) -> Option<Outcome> {
    let Some(members) = title_with_group(conn, &asked.id)? else {
        return Some(reply(
            StatusCode::NOT_FOUND,
            r#"{"error":"Unknown title"}"#.into(),
        ));
    };
    let first = |i: usize| {
        members
            .iter()
            .map(|m| &m.fields[i])
            .find(|f| f.present())
            .cloned()
            .unwrap_or(Field::Null)
    };
    // This copy's own list (a locked NFO) first, then the title's shared list, then any other
    // version's; each key once (the title is the first member).
    let mut keys: Vec<&str> = Vec::new();
    for key in members.iter().flat_map(|m| [m.id.as_str(), m.key.as_str()]) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let people = people_of(conn, &keys, images)?;
    let by = |kind: &str| {
        let list: Vec<&str> = people
            .iter()
            .filter(|p| p.kind == kind)
            .map(|p| p.json.as_str())
            .collect();
        format!("[{}]", list.join(","))
    };
    let logo = match first(8) {
        Field::Text(url) => serde_json::to_string(&proxied_image_url(&url, images)?).ok()?,
        _ => "null".into(),
    };
    let mut json = format!(r#"{{"id":{}"#, serde_json::to_string(&asked.id).ok()?);
    for (name, i) in [
        ("tagline", 0),
        ("ageRating", 1),
        ("runtime", 2),
        ("studios", 3),
        ("collection", 4),
        ("originalTitle", 5),
        ("premiered", 6),
        ("writers", 7),
    ] {
        json.push_str(&format!(r#","{name}":{}"#, first(i).json()?));
    }
    json.push_str(&format!(
        r#","logo":{logo},"cast":{},"directors":{},"writersPeople":{},"creators":{}}}"#,
        by("cast"),
        by("director"),
        by("writer"),
        by("creator"),
    ));
    Some(reply(StatusCode::OK, json))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use crate::secret::Secret;
    use serde_json::Value;

    #[test]
    fn only_a_title_id_is_read() {
        let id = |q: &str| Asked::read(PATH, Some(q)).map(|a| a.id);
        assert_eq!(id("id=movie_12").as_deref(), Some("movie_12"));
        assert_eq!(id("id=series_L4.x-y").as_deref(), Some("series_L4.x-y"));
        assert_eq!(id("type=series&raw=5").as_deref(), Some("series_5"));
        assert_eq!(id("type=show&raw=5").as_deref(), Some("movie_5"));
        assert_eq!(id("type=movie&raw=5").as_deref(), Some("movie_5"));
        assert_eq!(
            id("id=movie_1&type=series&raw=5").as_deref(),
            Some("movie_1")
        );
        assert_eq!(id("id=&type=series&raw=5").as_deref(), Some("series_5"));
        assert_eq!(id("id=movie_1&v=a.1").as_deref(), Some("movie_1"));
        for q in [
            "",
            "id=",
            "id=bad",
            "id=movie_",
            "id=movie_a%20b",
            "id=movie_a+b",
            "id=Movie_1",
            "id=movie_1&id=movie_2",
            "id=movie_1&other=1",
            "id=movie_1&",
            "type=series",
            "raw=5",
            "type=&raw=5",
            "type=movie&raw=",
            "type=movie&raw=a%2Fb",
            "id=movie_caf%C3%A9",
            "id=movie_1%0A",
            "id",
        ] {
            assert_eq!(id(q), None, "{q}");
        }
        assert_eq!(Asked::read(PATH, None), None);
        assert_eq!(
            Asked::read("/api/v2/discover/variants", Some("id=movie_1")),
            None
        );
    }

    #[test]
    fn a_year_only_at_the_version_asked() {
        let at = |q: &str| Asked::read(PATH, Some(q)).unwrap();
        assert_eq!(at("id=movie_1&v=a.1").pins_at(), Some("a.1"));
        assert_eq!(at("id=movie_1").pins_at(), None);
    }

    #[test]
    fn answers_match_nodes_route() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let text = std::fs::read_to_string(dir.join("title-details.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        fill(&conn, &data["tables"]);
        let mut answered = 0;
        for case in data["cases"].as_array().unwrap() {
            let url = case["url"].as_str().unwrap();
            let name = case["name"].as_str().unwrap();
            let label = format!("{name}: {url}");
            let (path, query) = url.split_once('?').unwrap();
            let asked = Asked::read(path, Some(query)).expect(&label);
            let images = ImageCtx {
                origin: case["origin"].as_str().unwrap(),
                secret: &secret,
                image_cache: case["imageCacheGb"].as_f64().unwrap() > 0.0,
            };
            let tx = conn.unchecked_transaction().unwrap();
            let outcome = answer(&tx, &asked, &images).expect(&label);
            assert_eq!(outcome.status.as_u16(), case["status"], "{label}");
            assert_eq!(outcome.json, case["body"].as_str().unwrap(), "{label}");
            answered += 1;
        }
        assert!(answered >= 14, "{answered} answered");
        assert_eq!(answered, data["cases"].as_array().unwrap().len());
    }
}
