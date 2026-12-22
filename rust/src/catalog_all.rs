//! "All Movies" / "All Series" (category "*"), browsed or searched, as Node's
//! src/content/catalog/all.ts allPage gives it over views.ts: the visible categories' lists in
//! genre order, read from the catalog snapshot file, with the content manager's overrides
//! (hidden and moved out dropped, renames, sort_order). rust/tests/cases/catalog-all.json is
//! recorded from Node.
//!
//! Left to Node (None) where this could answer differently: a visible list written since the
//! snapshot was built whose entries differ from the snapshot's (Node reads it from the cache), a
//! list the snapshot lacks, an item moved into "*" from another list, an override this cannot
//! read as Node does, and a rename of an entry that is not an object. An empty catalog is None
//! too (Node then answers another way).

use crate::catalog_file::CatalogFile;
use crate::catalog_groups::{order, strip_id, truthy};
use crate::catalog_search::SearchView;
use crate::js_json::{self, JsObject};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::{Mutex, OnceLock};

/// The visible lists of one kind and what the overrides do to them. A position is a place in
/// `raw`, the order search ranks ties by.
#[derive(Default)]
pub struct AllList {
    /// Snapshot list entries: the visible categories' lists in genre order.
    raw: Vec<u32>,
    /// Positions in browse order; None when it is `raw` as it stands.
    browse: Option<Vec<u32>>,
    /// Positions an override hides or moves out.
    dropped: HashSet<u32>,
    /// Position -> the override's display name.
    names: HashMap<u32, String>,
    search: OnceLock<SearchView>,
}

impl AllList {
    /// How many items browsing shows.
    pub fn len(&self) -> usize {
        self.browse.as_ref().map_or(self.raw.len(), Vec::len)
    }

    /// Browse items `offset..offset + count` as JSON text (JSON.stringify of each item); None
    /// when one cannot be written as Node writes it.
    pub fn page(&self, cat: &CatalogFile, offset: usize, count: usize) -> Option<Vec<String>> {
        let end = offset.saturating_add(count).min(self.len());
        (offset.min(end)..end)
            .map(|i| match &self.browse {
                Some(order) => self.item(cat, order[i]),
                None => self.item(cat, u32::try_from(i).ok()?),
            })
            .collect()
    }

    /// The positions whose titles match `query`, best first, without what overrides hide
    /// (views.ts search); None leaves the search to Node.
    pub fn search(&self, cat: &CatalogFile, query: &str) -> Option<Vec<u32>> {
        let view = self.search.get_or_init(|| SearchView::new(cat, &self.raw));
        let mut found = view.search(cat, &self.raw, query)?;
        found.retain(|p| !self.dropped.contains(p));
        Some(found)
    }

    /// The item at a position, as JSON text.
    pub fn item(&self, cat: &CatalogFile, position: u32) -> Option<String> {
        let entry = *self.raw.get(position as usize)?;
        let json = cat.list_item_json(entry as usize).ok()?;
        match self.names.get(&position) {
            None => Some(json),
            Some(name) => {
                let mut o = JsObject::from_js(&json)?;
                o.set("name", Some(serde_json::to_string(name).ok()?));
                Some(o.to_json())
            }
        }
    }
}

/// Lists written since the snapshot was built, already compared with it: (key, change number)
/// -> whether the entries equal the snapshot's. A list is read once per change.
#[derive(Default)]
pub struct ListChecks(Mutex<HashMap<(String, i64), bool>>);

pub(crate) const fn prefix(series: bool) -> &'static str {
    if series {
        "series_list_"
    } else {
        "vod_streams_"
    }
}

pub(crate) const fn kind(series: bool) -> &'static str {
    if series { "series" } else { "movie" }
}

/// JavaScript's String(parseInt(id)) for an id, as overrides are keyed (contentKey); None where
/// the number would not come back as written (past 2^53).
pub(crate) fn parse_int_text(id: &str) -> Option<String> {
    let t = id.trim_start_matches([
        ' ', '\t', '\n', '\r', '\u{b}', '\u{c}', '\u{a0}', '\u{feff}',
    ]);
    let (negative, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let digits: &str = &t[..t.bytes().take_while(u8::is_ascii_digit).count()];
    if digits.is_empty() {
        return Some("NaN".into());
    }
    let n: u64 = digits.parse().ok().filter(|n| *n < (1 << 53))?;
    Some(if negative && n != 0 {
        format!("-{n}")
    } else {
        n.to_string()
    })
}

/// The visible categories' ids for the profile, in genre order (storage.ts readGenres without
/// "*" and the hidden ones, overrides.ts getHiddenGenreIds).
fn visible_categories(
    conn: &Connection,
    series: bool,
    profile: i64,
    active: Option<i64>,
) -> Option<Vec<String>> {
    let kind = kind(series);
    let mut statement = conn
        .prepare("SELECT id FROM genres WHERE type = ?1 AND profileId = ?2 ORDER BY rowid")
        .ok()?;
    let ids: Vec<Sql> = statement
        .query_map(rusqlite::params![kind, profile], |r| r.get(0))
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    // Hidden: the profile's own rows decide, an older row for every profile counts otherwise.
    let own = active.map(|p| format!("p{p}:{kind}_"));
    let old = format!("{kind}_");
    let mut statement = conn
        .prepare("SELECT genre_key, hidden FROM genre_overrides WHERE genre_key LIKE ?1 OR genre_key LIKE ?2 ORDER BY rowid")
        .ok()?;
    let rows: Vec<(Sql, Sql)> = statement
        .query_map(
            rusqlite::params![
                format!("{old}%"),
                own.as_ref()
                    .map_or(Sql::Null, |o| Sql::Text(format!("{o}%")))
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    let mut decided: HashMap<String, (bool, bool)> = HashMap::new();
    for (key, hidden) in rows {
        let Sql::Text(key) = key else { return None };
        let is_own = own.as_ref().is_some_and(|o| key.starts_with(o.as_str()));
        let skip = if is_own {
            own.as_ref()?.len()
        } else {
            old.len()
        };
        // A row LIKE matched that is not this prefix (another case, "_" as any character) is
        // cut at the same length, as slice() does (in UTF-16 units; the prefixes are ASCII).
        let units: Vec<u16> = key.encode_utf16().collect();
        let id = String::from_utf16(units.get(skip.min(units.len())..)?).ok()?;
        if decided.get(&id).is_some_and(|d| d.1) {
            continue;
        }
        decided.insert(id, (truthy(&hidden), is_own));
    }
    let mut out = Vec::new();
    for id in ids {
        let Sql::Text(id) = id else { return None };
        let id = strip_id(&id, kind);
        if id.is_empty() || id == "*" || decided.get(id).is_some_and(|d| d.0) {
            continue;
        }
        out.push(id.to_string());
    }
    Some(out)
}

/// Whether the cache's list `key` still equals the snapshot's list `c` (views.ts currentList).
pub(crate) fn list_is_current(
    conn: &Connection,
    cat: &CatalogFile,
    key: &str,
    c: usize,
    checks: &ListChecks,
) -> Option<bool> {
    let seq: Option<i64> = conn
        .query_row(
            "SELECT MAX(seq) FROM catalog_changes WHERE tbl = 'list' AND key = ?1 AND seq > ?2",
            rusqlite::params![key, cat.version],
            |r| r.get(0),
        )
        .ok()?;
    let Some(seq) = seq else { return Some(true) };
    let slot = (key.to_string(), seq);
    if let Some(&same) = checks
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&slot)
    {
        return Some(same);
    }
    let value: Option<Sql> = conn
        .query_row(
            "SELECT value FROM xtream_cache WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()
        .ok()?;
    let text = match value {
        Some(Sql::Text(t)) => Some(t),
        Some(Sql::Blob(b)) => {
            let mut t = String::new();
            flate2::read::ZlibDecoder::new(&b[..])
                .read_to_string(&mut t)
                .ok()?;
            Some(t)
        }
        _ => None,
    };
    let list = cat.list_category(c).ok()?;
    let mut snapshot = String::from("[");
    for k in list.start..list.end {
        if k > list.start {
            snapshot.push(',');
        }
        snapshot.push_str(&cat.list_item_json(k).ok()?);
    }
    snapshot.push(']');
    // Not a list, or one this cannot write as JavaScript would: compared as Node compares it
    // only when it is the snapshot's text exactly.
    let same = text
        .is_some_and(|t| t == snapshot || js_json::restringify(&t).is_some_and(|t| t == snapshot));
    checks
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(slot, same);
    Some(same)
}

/// The "*" browse list of `series` or movies for `profile` (the route's active profile id, 0
/// for none); `active` is the active profile as overrides read it. None: leave to Node.
pub fn all_list(
    conn: &Connection,
    cat: &CatalogFile,
    series: bool,
    profile: i64,
    active: Option<i64>,
    checks: &ListChecks,
) -> Option<AllList> {
    let kind = kind(series);
    let cats = visible_categories(conn, series, profile, active)?;
    // The snapshot's lists by key (first of each).
    let mut lists: HashMap<(bool, String), usize> = HashMap::new();
    for c in 0..cat.list_category_count() {
        let l = cat.list_category(c).ok()?;
        lists.entry((l.series, l.id)).or_insert(c);
    }
    let mut raw: Vec<u32> = Vec::new();
    for id in &cats {
        let &c = lists.get(&(series, id.clone()))?;
        if !list_is_current(conn, cat, &format!("{}{id}", prefix(series)), c, checks)? {
            return None;
        }
        let l = cat.list_category(c).ok()?;
        raw.extend(u32::try_from(l.start).ok()?..u32::try_from(l.end).ok()?);
    }
    if raw.is_empty() {
        return None;
    }

    // Overrides (views.ts buildBrowse, by applyOverridesToUnion's rules).
    let mut statement = conn
        .prepare("SELECT item_key, display_name, hidden, target_category_id, original_category_id, sort_order FROM content_overrides WHERE item_type = ?1 ORDER BY rowid")
        .ok()?;
    struct Ov {
        name: Sql,
        hidden: Sql,
        target: Sql,
        original: Sql,
        sort_order: Sql,
    }
    let mut all: HashMap<String, Ov> = HashMap::new();
    let mut keys_in_order: Vec<String> = Vec::new();
    let rows = statement
        .query_map([kind], |r| {
            Ok((
                r.get::<_, Sql>(0)?,
                Ov {
                    name: r.get(1)?,
                    hidden: r.get(2)?,
                    target: r.get(3)?,
                    original: r.get(4)?,
                    sort_order: r.get(5)?,
                },
            ))
        })
        .ok()?;
    for row in rows {
        let (key, ov) = row.ok()?;
        let Sql::Text(key) = key else { return None };
        if !all.contains_key(&key) {
            keys_in_order.push(key.clone());
        }
        all.insert(key, ov);
    }
    if all.is_empty() {
        return Some(AllList {
            raw,
            ..AllList::default()
        });
    }
    let text_of = |v: &Sql| -> Option<Option<String>> {
        match v {
            Sql::Null => Some(None),
            Sql::Text(t) => Some(Some(t.clone())),
            _ => None,
        }
    };
    let mut used: HashSet<String> = HashSet::new();
    let mut present: HashSet<String> = HashSet::new();
    let mut shown: Vec<u32> = Vec::with_capacity(raw.len());
    let mut dropped = HashSet::new();
    let mut keys: Vec<String> = Vec::with_capacity(raw.len());
    let mut names = HashMap::new();
    for (position, &entry) in (0u32..).zip(&raw) {
        let id = parse_int_text(&cat.list_item_id(entry as usize).ok()?.unwrap_or_default())?;
        let key = format!("{kind}_{id}");
        present.insert(id);
        let Some(ov) = all.get(&key) else {
            shown.push(position);
            keys.push(key);
            continue;
        };
        used.insert(key.clone());
        let target = text_of(&ov.target)?;
        if truthy(&ov.hidden) || target.as_deref().is_some_and(|t| !t.is_empty() && t != "*") {
            dropped.insert(position);
            continue;
        }
        if let Some(name) = text_of(&ov.name)?.filter(|n| !n.is_empty()) {
            names.insert(position, name);
        }
        shown.push(position);
        keys.push(key);
    }
    // Moved into "*" from another list: left to Node.
    for key in &keys_in_order {
        let ov = &all[key];
        if text_of(&ov.target)?.as_deref() != Some("*")
            || truthy(&ov.hidden)
            || !truthy(&ov.original)
        {
            continue;
        }
        let item_id = key.replacen(&format!("{kind}_"), "", 1);
        if !present.contains(&item_id) {
            return None;
        }
    }
    let mut has_sort = false;
    for key in &used {
        if !matches!(all[key].sort_order, Sql::Null) {
            has_sort = true;
        }
    }
    if !has_sort {
        return Some(AllList {
            raw,
            browse: Some(shown),
            dropped,
            names,
            search: OnceLock::new(),
        });
    }
    let orders: Vec<f64> = keys
        .iter()
        .map(|k| match all.get(k) {
            Some(ov) if used.contains(k) => order(&ov.sort_order),
            _ => Some(f64::INFINITY),
        })
        .collect::<Option<_>>()?;
    let mut idx: Vec<usize> = (0..shown.len()).collect();
    idx.sort_by(|&a, &b| {
        orders[a]
            .partial_cmp(&orders[b])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Some(AllList {
        browse: Some(idx.iter().map(|&i| shown[i]).collect()),
        raw,
        dropped,
        names,
        search: OnceLock::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::path::Path;

    #[test]
    fn ids_are_keyed_as_parse_int_gives_them() {
        for (id, want) in [
            ("42", Some("42")),
            (" 7x", Some("7")),
            ("-0", Some("0")),
            ("-3", Some("-3")),
            ("+5", Some("5")),
            ("undefined", Some("NaN")),
            ("", Some("NaN")),
            ("007", Some("7")),
            ("9007199254740993", None),
        ] {
            assert_eq!(parse_int_text(id).as_deref(), want, "{id:?}");
        }
    }

    #[test]
    fn all_lists_match_node() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("catalog-all.json")).unwrap())
                .unwrap();
        let cat = CatalogFile::open(
            &dir.join("catalog").join(data["file"].as_str().unwrap()),
            &crate::catalog_file::Tiers::default(),
        )
        .unwrap();
        let mut answered = 0;
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let conn = tables_of(case);
            let active = case["active"].as_i64();
            let checks = ListChecks::default();
            let got = all_list(
                &conn,
                &cat,
                case["type"] == "series",
                active.unwrap_or(0),
                active,
                &checks,
            );
            let Some(list) = got else {
                // Left to Node: only where the cases say Node reads something else.
                assert!(
                    matches!(
                        name,
                        "no active profile" | "other profile" | "list changed" | "moved in"
                    ),
                    "{name}: left to Node"
                );
                continue;
            };
            answered += 1;
            assert_eq!(Some(list.len() as u64), case["length"].as_u64(), "{name}");
            for p in case["pages"].as_array().unwrap() {
                let (offset, count) = (
                    p["offset"].as_u64().unwrap() as usize,
                    p["count"].as_u64().unwrap() as usize,
                );
                let want: Vec<&str> = p["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                assert_eq!(
                    list.page(&cat, offset, count).unwrap(),
                    want,
                    "{name} {offset}+{count}"
                );
            }
            // Asked again, the comparison is not repeated.
            assert!(
                all_list(
                    &conn,
                    &cat,
                    case["type"] == "series",
                    active.unwrap_or(0),
                    active,
                    &checks
                )
                .is_some()
            );
        }
        assert!(answered >= 8, "{answered} answered");
    }

    fn tables_of(case: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        conn.execute_batch("CREATE TABLE catalog_changes (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT, key TEXT)").unwrap();
        let sql = |v: &Value| -> Sql {
            match v {
                Value::Null => Sql::Null,
                Value::Bool(b) => Sql::Integer(i64::from(*b)),
                Value::String(s) => Sql::Text(s.clone()),
                Value::Number(n) if n.is_i64() => Sql::Integer(n.as_i64().unwrap()),
                Value::Number(n) => Sql::Real(n.as_f64().unwrap()),
                Value::Object(o) if o.get("type").and_then(Value::as_str) == Some("Buffer") => {
                    Sql::Blob(
                        o["data"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|b| b.as_u64().unwrap() as u8)
                            .collect(),
                    )
                }
                _ => panic!("{v}"),
            }
        };
        for (table, extra) in [
            ("genres", ", createdAt, updatedAt"),
            ("genre_overrides", ", createdAt, updatedAt"),
            ("content_overrides", ", createdAt, updatedAt"),
            ("catalog_changes", ""),
            ("xtream_cache", ""),
        ] {
            for row in case["tables"][table].as_array().unwrap() {
                let row = row.as_object().unwrap();
                let columns: Vec<&str> = row.keys().map(String::as_str).collect();
                let mut values: Vec<Sql> = row.values().map(sql).collect();
                let mut marks: Vec<String> = (1..=values.len()).map(|i| format!("?{i}")).collect();
                if !extra.is_empty() {
                    values.push(Sql::Text("2026-12-15".into()));
                    marks.push(format!("?{}", values.len()));
                    marks.push(format!("?{}", values.len()));
                }
                conn.execute(
                    &format!(
                        "INSERT INTO {table} ({}{extra}) VALUES ({})",
                        columns.join(", "),
                        marks.join(", ")
                    ),
                    rusqlite::params_from_iter(values),
                )
                .unwrap();
            }
        }
        conn
    }
}
