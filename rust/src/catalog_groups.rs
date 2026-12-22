//! The category lists (GET /api/v2/movie-groups and /api/v2/series-groups, src/routes/stalkerV2/
//! movies.ts and series.ts, and the Live TV groups, /api/v2/groups in channels.ts), answered
//! here exactly as Node answers them (rust/tests/cases/catalog-groups.json and
//! channel-groups.json are recorded from it): the provider's categories of the
//! active profile (genres), with the admin's overrides (Admin › Content manager: renamed,
//! hidden, ordered, own categories, what a category holds) and "My Library" first when the
//! local library has that kind. Node's memos of these tables are all cleared by any write, so
//! reading the tables gives what Node gives. No categories yet: the app is sent to the refresh (`moved`), which only an
//! admin may ask for. Left to Node (None): values Node would write another way (numbers that are not
//! whole or past 2^53, text JavaScript would cut elsewhere).

use crate::auth::{Outcome, reply};
use hyper::StatusCode;
pub(crate) use portalcast_base::db::active_profile;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, params_from_iter};
use serde_json::Value;
use std::collections::HashMap;

/// content/library/catalog.ts LOCAL_CATEGORY and LOCAL_CATEGORY_TITLE.
const LOCAL_CATEGORY: &str = "local";
const LOCAL_CATEGORY_TITLE: &str = "My Library";
const MAX_SAFE: i64 = (1 << 53) - 1;
const GENRE_COLUMNS: [&str; 9] = [
    "id",
    "title",
    "number",
    "alias",
    "censored",
    "type",
    "profileId",
    "createdAt",
    "updatedAt",
];

/// A stored value as Node's raw row gives it to JSON.stringify; None where it would differ.
fn json(v: &Sql) -> Option<Value> {
    match v {
        Sql::Null => Some(Value::Null),
        Sql::Integer(n) if n.abs() <= MAX_SAFE => Some((*n).into()),
        Sql::Text(t) => Some(t.clone().into()),
        _ => None,
    }
}

/// JavaScript's truthiness of a stored value.
pub(crate) fn truthy(v: &Sql) -> bool {
    match v {
        Sql::Null => false,
        Sql::Integer(n) => *n != 0,
        Sql::Real(f) => *f != 0.0 && !f.is_nan(),
        Sql::Text(t) => !t.is_empty(),
        Sql::Blob(_) => true,
    }
}

/// storage.ts readGenres: "1_movie_42" and "movie_42" are category 42.
pub(crate) fn strip_id<'a>(id: &'a str, kind: &str) -> &'a str {
    let digits = id.bytes().take_while(u8::is_ascii_digit).count();
    let id = match id[digits..].strip_prefix('_') {
        Some(rest) if digits > 0 => rest
            .strip_prefix(kind)
            .and_then(|r| r.strip_prefix('_'))
            .unwrap_or(id),
        _ => id,
    };
    id.strip_prefix(kind)
        .and_then(|r| r.strip_prefix('_'))
        .unwrap_or(id)
}

/// A sort order as overrides.ts sortByOrder reads it: absent or null is last.
pub(crate) fn order(v: &Sql) -> Option<f64> {
    match v {
        Sql::Null => Some(f64::INFINITY),
        Sql::Integer(n) => Some(*n as f64),
        Sql::Real(f) if !f.is_nan() => Some(*f),
        // Text would be compared as JavaScript coerces it: left to Node.
        _ => None,
    }
}

struct Override {
    display_name: Sql,
    hidden: Sql,
    sort_order: Sql,
}

/// The list for `kind` ("movie" or "series"); `is_portal`: the provider is a Stalker portal.
pub fn groups(conn: &Connection, kind: &str, is_portal: bool) -> Option<Outcome> {
    let profile = active_profile(conn)?;
    let genres = genres_of(conn, kind, profile)?;
    if genres.is_empty() {
        return Some(moved(&format!("/api/v2/refresh-{kind}-groups")));
    }
    let list = categories(conn, kind, profile, genres, None)?;

    let local: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM local_items WHERE kind = ?1 AND missingSince IS NULL",
            [kind],
            |r| r.get(0),
        )
        .ok()?;

    // What each provider category holds (overrides.ts categoryHolds): LIKE as SQLite reads it.
    let mut holds: HashMap<String, String> = HashMap::new();
    if let Some(p) = profile {
        let prefix = format!("p{p}:vod_");
        let mut statement = conn
            .prepare("SELECT genre_key, holds FROM genre_overrides WHERE genre_key LIKE ?1 ORDER BY rowid")
            .ok()?;
        let rows = statement
            .query_map([format!("{prefix}%")], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Sql>(1)?))
            })
            .ok()?;
        for row in rows {
            let (key, value) = row.ok()?;
            // JavaScript cuts the prefix's length in UTF-16 units.
            if !key.is_char_boundary(prefix.len()) || !key[..prefix.len()].is_ascii() {
                return None;
            }
            if let Sql::Text(h) = value
                && matches!(h.as_str(), "movie" | "series" | "both")
            {
                holds.insert(key[prefix.len()..].to_string(), h);
            }
        }
    }

    // discoverIndex.ts categoryListedUnder: less those the admin says hold only the other kind.
    let mut data: Vec<String> = Vec::new();
    if local > 0 {
        data.push(crate::api::object(&[
            ("id", Some(LOCAL_CATEGORY.into())),
            ("title", Some(LOCAL_CATEGORY_TITLE.into())),
            ("alias", Some(LOCAL_CATEGORY.into())),
            ("censored", Some(0.into())),
            ("number", Some(0.into())),
            ("type", Some(kind.into())),
            ("isLocal", Some(true.into())),
        ]));
    }
    data.extend(
        list.into_iter()
            .filter(|(id, _)| holds.get(id).is_none_or(|h| h == "both" || h == kind))
            .map(|(_, text)| text),
    );
    let n = data.len();
    Some(reply(
        StatusCode::OK,
        format!(
            "{{\"success\":true,\"page\":1,\"pageAtaTime\":1,\"total_items\":{n},\"actual_length\":{n},\"total_loaded\":{n},\"data\":[{}],\"errors\":false,\"isPortal\":{is_portal}}}",
            data.join(",")
        ),
    ))
}

/// GET /api/v2/groups (channels.ts): the Live TV groups, a bare list. `shown`: the active
/// profile's config `groups` (config/server.ts initialConfig, sent in the answer stamp). None (`?all=true`, for
/// Admin): every group as the provider has it.
pub fn channel_groups(conn: &Connection, shown: Option<&[Value]>) -> Option<Outcome> {
    let profile = active_profile(conn)?;
    let genres = genres_of(conn, "channel", profile)?;
    if genres.is_empty() {
        return Some(moved("/api/v2/refresh-groups"));
    }
    let list = match shown {
        Some(shown) => categories(conn, "channel", profile, genres, Some(shown))?,
        None => genres
            .into_iter()
            .map(|(id, row)| {
                let text = as_stored(&id, &row)?;
                Some((id, text))
            })
            .collect::<Option<_>>()?,
    };
    let data: Vec<String> = list.into_iter().map(|(_, text)| text).collect();
    Some(reply(StatusCode::OK, format!("[{}]", data.join(","))))
}

/// A 302: `json` is the place to go (front.rs).
fn moved(place: &str) -> Outcome {
    reply(StatusCode::FOUND, place.into())
}

/// A category without any override.
fn as_stored(id: &str, row: &[Sql]) -> Option<String> {
    let mut fields = Vec::with_capacity(GENRE_COLUMNS.len());
    for (i, column) in GENRE_COLUMNS.iter().enumerate() {
        let value = if i == 0 { id.into() } else { json(&row[i])? };
        fields.push((*column, Some(value)));
    }
    Some(crate::api::object(&fields))
}

/// readGenres(kind, profile): (id, the row), in the order Node reads them. None: leave it to Node.
fn genres_of(
    conn: &Connection,
    kind: &str,
    profile: Option<i64>,
) -> Option<Vec<(String, Vec<Sql>)>> {
    let columns = GENRE_COLUMNS.map(|c| format!("`{c}`")).join(", ");
    let sql = match profile {
        Some(_) => format!(
            "SELECT {columns} FROM genres WHERE type = ?1 AND profileId = ?2 ORDER BY rowid"
        ),
        None => format!("SELECT {columns} FROM genres WHERE type = ?1 ORDER BY rowid"),
    };
    let mut statement = conn.prepare(&sql).ok()?;
    let read = |r: &rusqlite::Row| {
        (0..GENRE_COLUMNS.len())
            .map(|i| r.get::<_, Sql>(i))
            .collect::<Result<Vec<_>, _>>()
    };
    let rows: Vec<Vec<Sql>> = match profile {
        Some(p) => statement.query_map(rusqlite::params![kind, p], read),
        None => statement.query_map(rusqlite::params![kind], read),
    }
    .ok()?
    .collect::<Result<_, _>>()
    .ok()?;
    let mut genres: Vec<(String, Vec<Sql>)> = Vec::with_capacity(rows.len());
    for row in rows {
        let Sql::Text(id) = &row[0] else { return None };
        genres.push((strip_id(id, kind).to_string(), row));
    }
    Some(genres)
}

/// `genres` through applyGenreOverrides: (id, the category as JSON) in Node's order. `shown`: only the channel groups
/// the config lists, all when it lists none (channels.ts). None: leave it to Node.
fn categories(
    conn: &Connection,
    kind: &str,
    profile: Option<i64>,
    mut genres: Vec<(String, Vec<Sql>)>,
    shown: Option<&[Value]>,
) -> Option<Vec<(String, String)>> {
    // channels.ts: only the groups the config lists, by the provider's title (as includes()).
    if let Some(shown) = shown.filter(|s| !s.is_empty()) {
        let mut kept = Vec::with_capacity(genres.len());
        for (id, row) in genres {
            if shown.contains(&json(&row[1])?) {
                kept.push((id, row));
            }
        }
        genres = kept;
    }

    // The overrides of these categories (overrides.ts loadGenreOverrides): the profile's own
    // row, else an older one for every profile.
    let own_prefix = profile.map(|p| format!("p{p}:"));
    let mut keys: Vec<String> = Vec::new();
    for (id, _) in &genres {
        if let Some(own) = &own_prefix {
            keys.push(format!("{own}{kind}_{id}"));
        }
        keys.push(format!("{kind}_{id}"));
    }
    let mut own: HashMap<String, Override> = HashMap::new();
    let mut old: HashMap<String, Override> = HashMap::new();
    for chunk in keys.chunks(500) {
        let marks = vec!["?"; chunk.len()].join(",");
        let mut statement = conn
            .prepare(&format!(
                "SELECT genre_key, display_name, hidden, sort_order FROM genre_overrides WHERE genre_key IN ({marks})"
            ))
            .ok()?;
        let rows = statement
            .query_map(params_from_iter(chunk), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    Override {
                        display_name: r.get(1)?,
                        hidden: r.get(2)?,
                        sort_order: r.get(3)?,
                    },
                ))
            })
            .ok()?;
        for row in rows {
            let (key, o) = row.ok()?;
            match own_prefix.as_deref().and_then(|p| key.strip_prefix(p)) {
                Some(rest) => own.insert(rest.to_string(), o),
                None => old.insert(key, o),
            };
        }
    }
    // Keyed by category id: what applies to it, and its sort order.
    let mut applied: HashMap<String, &Override> = HashMap::new();
    for (id, _) in &genres {
        let k = format!("{kind}_{id}");
        if let Some(o) = own.get(&k).or_else(|| old.get(&k)) {
            applied.insert(id.clone(), o);
        }
    }
    let mut orders: HashMap<String, Sql> = applied
        .iter()
        .map(|(id, o)| (id.clone(), o.sort_order.clone()))
        .collect();

    // The admin's own categories (overrides.ts loadVirtualGenres), in the order stored.
    let own_virtual = profile.map(|p| format!("p{p}:{kind}_"));
    let old_virtual = format!("{kind}_");
    let mut virtuals: Vec<(String, Value, Sql, bool)> = Vec::new();
    {
        let mut statement = conn
            .prepare("SELECT genre_key, virtual_title, sort_order FROM genre_overrides WHERE virtual = 1 ORDER BY rowid")
            .ok()?;
        let rows = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Sql>(1)?,
                    r.get::<_, Sql>(2)?,
                ))
            })
            .ok()?;
        for row in rows {
            let (key, title, sort_order) = row.ok()?;
            let (id, is_own) = match own_virtual.as_deref().and_then(|p| key.strip_prefix(p)) {
                Some(id) => (id.to_string(), true),
                None => match key.strip_prefix(&old_virtual) {
                    Some(id) => (id.to_string(), false),
                    None => continue,
                },
            };
            let title = match title {
                Sql::Null => Value::from(key.clone()),
                t => json(&t)?,
            };
            match virtuals.iter_mut().find(|v| v.0 == id) {
                Some(v) if v.3 => {}
                Some(v) => *v = (id, title, sort_order, is_own),
                None => virtuals.push((id, title, sort_order, is_own)),
            }
        }
    }

    // overrides.ts applyGenreOverrides: hidden ones out, renamed, own categories after.
    let mut list: Vec<(String, String)> = Vec::new();
    for (id, row) in &genres {
        let o = applied.get(id);
        if o.is_some_and(|o| truthy(&o.hidden)) {
            continue;
        }
        let mut fields = Vec::with_capacity(GENRE_COLUMNS.len());
        for (i, column) in GENRE_COLUMNS.iter().enumerate() {
            let value = match (i, o.map(|o| &o.display_name)) {
                (0, _) => Value::from(id.clone()),
                (1, Some(Sql::Text(name))) if !name.is_empty() => Value::from(name.clone()),
                (1, Some(name)) if truthy(name) => return None,
                _ => json(&row[i])?,
            };
            fields.push((*column, Some(value)));
        }
        list.push((id.clone(), crate::api::object(&fields)));
    }
    for (id, title, sort_order, _) in &virtuals {
        list.push((
            id.clone(),
            crate::api::object(&[
                ("id", Some(id.clone().into())),
                ("title", Some(title.clone())),
            ]),
        ));
        orders.insert(id.clone(), sort_order.clone());
    }
    if orders.values().any(|v| !matches!(v, Sql::Null)) {
        let mut keyed = Vec::with_capacity(list.len());
        for (id, text) in list {
            let key = match orders.get(&id) {
                Some(v) => order(v)?,
                None => f64::INFINITY,
            };
            keyed.push((key, id, text));
        }
        keyed.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        list = keyed.into_iter().map(|(_, id, text)| (id, text)).collect();
    }
    Some(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_lose_their_profile_and_type() {
        for (id, want) in [
            ("1_movie_5", "5"),
            ("movie_6", "6"),
            ("7", "7"),
            ("12_movie_8", "8"),
            ("1_series_9", "1_series_9"),
            ("x_movie_1", "x_movie_1"),
            ("1_movie_", ""),
            ("1_movie_movie_3", "3"),
        ] {
            assert_eq!(strip_id(id, "movie"), want, "{id}");
        }
    }

    /// Every case in catalog-groups.json: the same answer as Node, or left to Node.
    /// A recorded case's tables (gen-catalog-groups.ts, gen-channel-groups.ts) in a new database.
    fn tables_of(case: &Value) -> Connection {
        let at = case["at"].as_str().unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        for id in [1, 2] {
            conn.execute(
                "INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (?1, ?2, ?3, '{}', ?4, ?4)",
                rusqlite::params![id, format!("P{id}"), i64::from(case["active"].as_i64() == Some(id)), at],
            )
            .unwrap();
        }
        let sql = |v: &Value| -> Sql {
            match v {
                Value::Null => Sql::Null,
                Value::String(s) => Sql::Text(s.clone()),
                Value::Number(n) if n.is_i64() => Sql::Integer(n.as_i64().unwrap()),
                Value::Number(n) if n.is_u64() => Sql::Integer(n.as_u64().unwrap() as i64),
                Value::Number(n) => Sql::Real(n.as_f64().unwrap()),
                _ => panic!("{v}"),
            }
        };
        for g in case["genres"].as_array().unwrap() {
            conn.execute(
                "INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                rusqlite::params![sql(&g["id"]), sql(&g["title"]), sql(&g["number"]), sql(&g["alias"]), sql(&g["censored"]), sql(&g["type"]), sql(&g["profileId"]), at],
            )
            .unwrap();
        }
        for o in case["overrides"].as_array().into_iter().flatten() {
            let or0 = |k: &str| {
                if o[k].is_null() {
                    Sql::Integer(0)
                } else {
                    sql(&o[k])
                }
            };
            conn.execute(
                "INSERT INTO genre_overrides (genre_key, display_name, hidden, sort_order, virtual, virtual_title, holds, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                rusqlite::params![sql(&o["key"]), sql(&o["display_name"]), or0("hidden"), sql(&o["sort_order"]), or0("virtual"), sql(&o["virtual_title"]), sql(&o["holds"]), at],
            )
            .unwrap();
        }
        for l in case["local"].as_array().into_iter().flatten() {
            let missing = l["missing"].as_bool() == Some(true);
            conn.execute(
                "INSERT INTO local_items (kind, name, missingSince, createdAt, updatedAt) VALUES (?1, 'x', ?2, ?3, ?3)",
                rusqlite::params![l["kind"].as_str(), missing.then_some(at), at],
            )
            .unwrap();
        }
        conn
    }

    fn cases(file: &str) -> Vec<Value> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(file)).unwrap()).unwrap();
        data["cases"].as_array().unwrap().clone()
    }

    #[test]
    fn groups_match_node() {
        let mut answered = 0;
        for case in cases("catalog-groups.json") {
            let name = case["name"].as_str().unwrap();
            let conn = tables_of(&case);
            let is_portal = case["provider"].as_str().is_none_or(|p| p == "stalker");
            for (path, kind) in [
                ("/api/v2/movie-groups", "movie"),
                ("/api/v2/series-groups", "series"),
            ] {
                let want = &case["answers"][path];
                match groups(&conn, kind, is_portal) {
                    Some(got) => {
                        answered += 1;
                        assert_eq!(
                            u64::from(got.status.as_u16()),
                            want["status"].as_u64().unwrap(),
                            "{name} {kind}"
                        );
                        assert_eq!(got.json, said(want), "{name} {kind}");
                    }
                    None => assert!(
                        ["big number", "fraction"].contains(&name),
                        "{name} {kind}: left to Node"
                    ),
                }
            }
        }
        assert!(answered >= 30, "only {answered} answered");
    }

    #[test]
    fn channel_groups_match_node() {
        let mut answered = 0;
        for case in cases("channel-groups.json") {
            let name = case["name"].as_str().unwrap();
            let conn = tables_of(&case);
            let shown = case["shown"].as_array().unwrap();
            for (shown, want) in [(Some(&shown[..]), &case["answer"]), (None, &case["all"])] {
                let Some(got) = channel_groups(&conn, shown) else {
                    let is_odd = ["big number", "fraction"].contains(&name);
                    assert!(is_odd, "{name}: left to Node");
                    continue;
                };
                answered += 1;
                assert_eq!(want["status"], got.status.as_u16(), "{name}");
                assert_eq!(got.json, said(want), "{name}");
            }
        }
        assert!(answered >= 32, "only {answered} answered");
    }

    /// The body, or the place the app is sent to.
    fn said(want: &Value) -> &str {
        let place = want["location"].as_str();
        place.or(want["body"].as_str()).unwrap()
    }
}
