//! What GET /api/v2/people/{id} needs besides the cards: the person's details, their titles
//! (which card each is, with their roles) and the known-for order. As Node's content/people.ts
//! `personDetails` and `personCredits` give them, then routes/discover/index.ts `personPage`
//! orders and filters them, read from the database alone. rust/tests/cases/person.json is
//! recorded from Node's own functions.
//!
//! Left to Node (None): a person whose details Node would fetch from TMDB, a check time or a
//! stored value of an unexpected form, a year that is not plain digits, and two titles of one
//! year whose names are not printable ASCII (the one place `localeCompare` is needed).

use crate::catalog_page::{ImageCtx, proxied_image_url};
use crate::js_json::JsObject;
use crate::time::parse_sequelize_date;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// content/people.ts TMDB_W185.
const TMDB_W185: &str = "https://image.tmdb.org/t/p/w185/";
/// content/people.ts DETAILS_MAX_AGE_MS.
const DETAILS_MAX_AGE_MS: i128 = 30 * 24 * 60 * 60 * 1000;
/// Titles looked up per query (personCredits).
const BATCH: usize = 200;

/// The printable ASCII characters in ICU root collation order (primary level), letters in
/// lower case: a letter and its capital have the same primary weight. Recorded from Node's
/// `localeCompare` by gen-person.ts and checked against it in the tests.
const PRIMARY_ORDER: &str =
    " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

/// One title of the person: the content id of its card and every way they worked on it.
pub struct Credit {
    pub id: String,
    /// JSON of the roles array: `[{"kind":"cast","role":"Ip Man"},...]`.
    pub roles: String,
}

pub struct Person {
    /// Node's `person` object in key order, photo already proxied (null when none).
    pub details: JsObject,
    /// Newest first, hidden titles left out.
    pub credits: Vec<Credit>,
    /// Indexes into `credits`, best known first.
    pub known_for: Vec<usize>,
}

pub enum Found {
    Unknown,
    Person(Person),
}

/// The order of two names as `a.localeCompare(b)` gives it, for printable ASCII alone: the
/// primary weights of the whole string first, then case (lower before upper) over the whole
/// string. None for any other character.
pub(crate) fn collate(a: &str, b: &str) -> Option<Ordering> {
    let printable = |s: &str| s.bytes().all(|c| (0x20..=0x7e).contains(&c));
    if !printable(a) || !printable(b) {
        return None;
    }
    let primary = |c: u8| {
        PRIMARY_ORDER
            .bytes()
            .position(|o| o == c.to_ascii_lowercase())
    };
    let weights = |s: &str| s.bytes().map(primary).collect::<Vec<_>>();
    let by_primary = weights(a).cmp(&weights(b));
    if by_primary != Ordering::Equal {
        return Some(by_primary);
    }
    let upper = |s: &str| {
        s.bytes()
            .map(|c| c.is_ascii_uppercase())
            .collect::<Vec<_>>()
    };
    Some(upper(a).cmp(&upper(b)))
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

fn json(value: &Option<String>) -> Option<String> {
    match value {
        Some(s) => serde_json::to_string(s).ok(),
        None => Some("null".into()),
    }
}

/// `Number(value) || 0` for a stored year or vote count: NULL, a whole number, "" and plain
/// digits. None for anything else.
fn number_or_zero(value: ValueRef) -> Option<i64> {
    match value {
        ValueRef::Null => Some(0),
        ValueRef::Integer(n) => Some(n),
        ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?;
            if s.is_empty() {
                Some(0)
            } else if s.len() <= 15 && s.bytes().all(|c| c.is_ascii_digit()) {
                s.parse().ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `Date.parse` of a stored time written with toISOString (or in Sequelize's form).
fn parse_time(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    if b.len() == 24 && b[10] == b'T' && b[23] == b'Z' && text.is_ascii() {
        let seq = format!("{} {} +00:00", &text[..10], &text[11..23]);
        return parse_sequelize_date(&seq);
    }
    parse_sequelize_date(text)
}

/// The details object as personDetails and personPage give it; Some(None) when Node would
/// ask TMDB, None for a value of an unexpected form.
fn details(
    conn: &Connection,
    id: i64,
    images: &ImageCtx,
    now_ms: u64,
) -> Option<Option<Option<JsObject>>> {
    let mut statement = conn
        .prepare_cached("SELECT * FROM people WHERE id = ?1")
        .ok()?;
    let mut rows = statement.query([id]).ok()?;
    let Some(row) = rows.next().ok()? else {
        return Some(Some(None));
    };
    let column = |name: &str| {
        let at = row.as_ref().column_index(name).ok()?;
        row.get_ref(at).ok()
    };
    let tmdb = whole(column("tmdbPersonId")?)?;
    if tmdb.is_some_and(|t| t != 0) {
        let checked = match column("detailsCheckedAt")? {
            ValueRef::Null => 0,
            ValueRef::Text(b) if b.is_empty() => 0,
            ValueRef::Text(b) => parse_time(std::str::from_utf8(b).ok()?)? as i128,
            _ => return None,
        };
        if checked == 0 || i128::from(now_ms) - checked > DETAILS_MAX_AGE_MS {
            return Some(None);
        }
    }
    let name = text(column("name")?)??;
    // unpackPhoto, then proxiedImageUrl for a photo that is there.
    let photo = match text(column("photo")?)?.filter(|p| !p.is_empty()) {
        None => None,
        Some(p) => {
            let url = match p.strip_prefix('/') {
                Some(path) => format!("{TMDB_W185}{path}"),
                None => p,
            };
            Some(proxied_image_url(&url, images)?)
        }
    };
    let mut out = format!(
        r#"{{"id":{id},"name":{},"photo":{},"tmdbPersonId":{}"#,
        json(&Some(name))?,
        json(&photo)?,
        tmdb.map_or("null".to_string(), |t| t.to_string()),
    );
    for key in [
        "biography",
        "knownFor",
        "birthday",
        "deathday",
        "placeOfBirth",
    ] {
        out.push_str(&format!(r#","{key}":{}"#, json(&text(column(key)?)?)?));
    }
    out.push('}');
    Some(Some(Some(JsObject::from_js(&out)?)))
}

/// A row of content_meta with what the ordering reads of it.
#[derive(Clone)]
struct Meta {
    id: String,
    kind: Option<String>,
    /// `Number(tmdbId)`: null is 0.
    tmdb: i64,
    /// Empty or NULL: no group.
    group: Option<String>,
    represents: bool,
    /// `Number(year) || 0`; None when it is not read as JavaScript does.
    year: Option<i64>,
    /// `String(name)`; None when not text or NULL.
    name: Option<String>,
    /// `Math.max(Number(imdbVotes) || 0, Number(ratingCount) || 0)`.
    votes: Option<i64>,
}

fn meta(row: &Row) -> Option<Meta> {
    let column = |name: &str| {
        let at = row.as_ref().column_index(name).ok()?;
        row.get_ref(at).ok()
    };
    let represents = match column("isRepresentative")? {
        ValueRef::Null => false,
        ValueRef::Integer(n) => n != 0,
        _ => return None,
    };
    let votes = number_or_zero(column("imdbVotes")?)
        .zip(number_or_zero(column("ratingCount")?))
        .map(|(a, b)| a.max(b));
    Some(Meta {
        id: text(column("id")?)??,
        kind: text(column("type")?)?,
        tmdb: whole(column("tmdbId")?)?.unwrap_or(0),
        group: text(column("groupKey")?)?.filter(|g| !g.is_empty()),
        represents,
        year: number_or_zero(column("year")?),
        name: match column("name")? {
            ValueRef::Null => Some("null".to_string()),
            ValueRef::Text(b) => std::str::from_utf8(b).ok().map(str::to_string),
            _ => None,
        },
        votes,
    })
}

/// personCredits' pickRep: Some(None) for no rows.
fn pick_rep(conn: &Connection, mut rows: Vec<Meta>) -> Option<Option<Meta>> {
    if rows.is_empty() {
        return Some(None);
    }
    let at = rows.iter().position(|r| r.represents).unwrap_or(0);
    let rep = rows.swap_remove(at);
    let Some(group) = rep.group.clone().filter(|_| !rep.represents) else {
        return Some(Some(rep));
    };
    let mut statement = conn
        .prepare_cached(
            "SELECT * FROM content_meta WHERE groupKey = ?1 AND isRepresentative = 1 LIMIT 1",
        )
        .ok()?;
    let mut found = statement.query([group]).ok()?;
    Some(Some(match found.next().ok()? {
        Some(row) => meta(row)?,
        None => rep,
    }))
}

/// "movie:123" or "series:123" (the TMDB keys of titleKeyOf) as type and number.
fn tmdb_key(key: &str) -> Option<(&str, &str)> {
    let (kind, n) = key.split_once(':')?;
    let digits = !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit());
    (matches!(kind, "movie" | "series") && digits).then_some((kind, n))
}

/// One title of the person while it is built.
struct Entry {
    meta: Meta,
    roles: Vec<(String, Option<String>)>,
    lead: bool,
}

/// personCredits before its sort: the person's titles in the order they are found.
fn collect(conn: &Connection, id: i64) -> Option<Vec<Entry>> {
    let mut statement = conn
        .prepare("SELECT titleKey, kind, role, sortOrder FROM title_people WHERE personId = ?1")
        .ok()?;
    let mut rows = statement.query([id]).ok()?;
    // The roles of each title key in first-seen order, and the keys the person leads.
    let mut keys: Vec<String> = Vec::new();
    let mut roles_by_key: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();
    let mut lead_keys: HashSet<String> = HashSet::new();
    while let Some(row) = rows.next().ok()? {
        let key = text(row.get_ref(0).ok()?)??;
        let kind = text(row.get_ref(1).ok()?)??;
        let role = text(row.get_ref(2).ok()?)?;
        let order = whole(row.get_ref(3).ok()?)??;
        if !roles_by_key.contains_key(&key) {
            keys.push(key.clone());
        }
        let list = roles_by_key.entry(key.clone()).or_default();
        if !list.iter().any(|(k, r)| *k == kind && *r == role) {
            list.push((kind.clone(), role));
        }
        if kind != "writer" && (kind != "cast" || order < 3) {
            lead_keys.insert(key);
        }
    }
    drop(rows);
    let mut out: Vec<Entry> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let by_tmdb: Vec<&String> = keys.iter().filter(|k| tmdb_key(k).is_some()).collect();
    let by_id: Vec<&String> = keys.iter().filter(|k| tmdb_key(k).is_none()).collect();
    for slice in by_tmdb.chunks(BATCH) {
        let mut pairs: Vec<(&str, i64)> = Vec::new();
        for key in slice {
            let (kind, n) = tmdb_key(key)?;
            // Number() of more digits than a double holds exactly is left to Node.
            if n.len() > 15 {
                return None;
            }
            pairs.push((kind, n.parse().ok()?));
        }
        // The same text Sequelize writes for the replacements, so SQLite plans it alike.
        let sql = format!(
            "SELECT * FROM content_meta WHERE {}",
            pairs
                .iter()
                .map(|(t, n)| format!("(type = '{t}' AND tmdbId = {n})"))
                .collect::<Vec<_>>()
                .join(" OR ")
        );
        let mut statement = conn.prepare(&sql).ok()?;
        let mut found = statement.query([]).ok()?;
        let mut metas = Vec::new();
        while let Some(row) = found.next().ok()? {
            metas.push(meta(row)?);
        }
        for (key, (kind, n)) in slice.iter().zip(&pairs) {
            let same: Vec<Meta> = metas
                .iter()
                .filter(|m| m.kind.as_deref() == Some(*kind) && m.tmdb == *n)
                .cloned()
                .collect();
            let Some(rep) = pick_rep(conn, same)? else {
                continue;
            };
            let roles = roles_by_key[*key].clone();
            match at.get(&rep.id) {
                None => {
                    at.insert(rep.id.clone(), out.len());
                    out.push(Entry {
                        meta: rep,
                        roles,
                        lead: lead_keys.contains(*key),
                    });
                }
                // A second key that resolves to the same card adds its roles, repeats and all.
                Some(&i) => out[i].roles.extend(roles),
            }
        }
    }
    for key in by_id {
        let mut statement = conn
            .prepare_cached("SELECT * FROM content_meta WHERE id = ?1")
            .ok()?;
        let mut found = statement.query([key.as_str()]).ok()?;
        let mut metas = Vec::new();
        while let Some(row) = found.next().ok()? {
            metas.push(meta(row)?);
        }
        let Some(rep) = pick_rep(conn, metas)? else {
            continue;
        };
        // Unlike the TMDB keys, a card already listed keeps its roles as they are.
        if !at.contains_key(&rep.id) {
            at.insert(rep.id.clone(), out.len());
            out.push(Entry {
                meta: rep,
                roles: roles_by_key[key].clone(),
                lead: lead_keys.contains(key),
            });
        }
    }
    Some(out)
}

/// personCredits: the person's titles, newest first. None when Rust cannot give the same.
fn credits(conn: &Connection, id: i64) -> Option<Vec<Entry>> {
    let mut out = collect(conn, id)?;
    // Year descending, then name; a year shared by titles needs the names compared.
    let mut per_year: HashMap<i64, usize> = HashMap::new();
    for e in &out {
        *per_year.entry(e.meta.year?).or_default() += 1;
    }
    for e in &out {
        if per_year[&e.meta.year?] > 1 {
            let name = e.meta.name.as_deref()?;
            collate(name, name)?;
        }
    }
    out.sort_by(|a, b| {
        let (ya, yb) = (a.meta.year.unwrap_or(0), b.meta.year.unwrap_or(0));
        yb.cmp(&ya).then_with(|| {
            let name = |e: &Entry| e.meta.name.clone().unwrap_or_default();
            collate(&name(a), &name(b)).unwrap_or(Ordering::Equal)
        })
    });
    Some(out)
}

/// The content ids of the person's titles, unsorted: personCredits' cards as index ranks need
/// no order (Home's ranksOfPerson). None when a stored value is of an unexpected form.
pub(crate) fn title_ids(conn: &Connection, id: i64) -> Option<Vec<String>> {
    Some(collect(conn, id)?.into_iter().map(|e| e.meta.id).collect())
}

/// The person `id` with their titles, as personPage builds them; None leaves it to Node.
pub fn person(
    conn: &Connection,
    id: i64,
    hidden: &HashSet<String>,
    images: &ImageCtx,
    now_ms: u64,
) -> Option<Found> {
    let Some(details) = details(conn, id, images, now_ms)?? else {
        return Some(Found::Unknown);
    };
    let shown: Vec<Entry> = credits(conn, id)?
        .into_iter()
        .filter(|e| !hidden.contains(&e.meta.id))
        .collect();
    let mut order: Vec<(usize, bool, i64)> = Vec::new();
    for (i, e) in shown.iter().enumerate() {
        order.push((i, e.lead, e.meta.votes?));
    }
    // Titles they lead first, then the most rated (a stable sort).
    order.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
    let mut credits = Vec::new();
    for e in &shown {
        let roles: Option<Vec<String>> = e
            .roles
            .iter()
            .map(|(kind, role)| {
                Some(format!(
                    r#"{{"kind":{},"role":{}}}"#,
                    json(&Some(kind.clone()))?,
                    json(role)?
                ))
            })
            .collect();
        credits.push(Credit {
            id: e.meta.id.clone(),
            roles: format!("[{}]", roles?.join(",")),
        });
    }
    Some(Found::Person(Person {
        details,
        credits,
        known_for: order.into_iter().map(|o| o.0).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use crate::secret::Secret;
    use serde_json::Value;

    fn data() -> Value {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let text = std::fs::read_to_string(dir.join("person.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn collation_matches_nodes_locale_compare() {
        let data = data();
        let node = &data["collation"];
        assert_eq!(node["order"].as_str().unwrap(), PRIMARY_ORDER);
        let mut checked = 0;
        for pair in node["pairs"].as_array().unwrap() {
            let (a, b) = (pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
            let want = pair[2].as_i64().unwrap();
            let got = collate(a, b).unwrap() as i64;
            assert_eq!(got, want, "{a:?} against {b:?}");
            checked += 1;
        }
        assert!(checked >= 3000, "{checked} pairs");
        assert_eq!(collate("caf\u{e9}", "cafe"), None);
        assert_eq!(collate("a\tb", "a"), None);
    }

    #[test]
    fn years_read_as_javascript_does() {
        let year = |s: &str| number_or_zero(ValueRef::Text(s.as_bytes()));
        assert_eq!(year(""), Some(0));
        assert_eq!(year("2020"), Some(2020));
        assert_eq!(year("0019"), Some(19));
        assert_eq!(year("20x1"), None);
        assert_eq!(year(" 2020"), None);
        assert_eq!(year("-1"), None);
        assert_eq!(number_or_zero(ValueRef::Null), Some(0));
    }

    #[test]
    fn times_read_in_both_forms() {
        assert_eq!(
            parse_time("2025-12-04T16:50:00.123Z"),
            Some(1_764_867_000_123)
        );
        assert_eq!(
            parse_time("2025-12-04 16:50:00.123 +00:00"),
            Some(1_764_867_000_123)
        );
        assert_eq!(parse_time("yesterday"), None);
        assert_eq!(parse_time("2025-12-04T16:50:00Z"), None);
    }

    #[test]
    fn people_match_nodes_functions() {
        let data = data();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        fill(&conn, &data["tables"]);
        let images = ImageCtx {
            origin: data["origin"].as_str().unwrap(),
            secret: &secret,
            image_cache: data["imageCacheGb"].as_f64().unwrap() > 0.0,
        };
        let mut answered = 0;
        for case in data["cases"].as_array().unwrap() {
            let label = case["name"].as_str().unwrap();
            let hidden: HashSet<String> = case["hidden"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h.as_str().unwrap().to_string())
                .collect();
            let tx = conn.unchecked_transaction().unwrap();
            let got = person(
                &tx,
                case["id"].as_i64().unwrap(),
                &hidden,
                &images,
                case["now"].as_u64().unwrap(),
            );
            if case["rustNone"].as_bool().unwrap() || case["fetches"].as_bool().unwrap() {
                assert!(got.is_none(), "{label}");
                continue;
            }
            answered += 1;
            if !case["found"].as_bool().unwrap() {
                assert!(matches!(got, Some(Found::Unknown)), "{label}");
                continue;
            }
            let Some(Found::Person(p)) = got else {
                panic!("{label}: no answer");
            };
            assert_eq!(
                p.details.to_json(),
                case["details"].as_str().unwrap(),
                "{label}"
            );
            let want = case["credits"].as_array().unwrap();
            assert_eq!(p.credits.len(), want.len(), "{label}");
            for (i, (c, w)) in p.credits.iter().zip(want).enumerate() {
                assert_eq!(c.id, w["id"].as_str().unwrap(), "{label} credit {i}");
                assert_eq!(c.roles, w["roles"].as_str().unwrap(), "{label} {}", c.id);
            }
            let known: Vec<u64> = case["knownFor"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_u64().unwrap())
                .collect();
            let got_known: Vec<u64> = p.known_for.iter().map(|n| *n as u64).collect();
            assert_eq!(got_known, known, "{label}");
        }
        assert!(answered >= 5, "{answered} answered");
    }
}
