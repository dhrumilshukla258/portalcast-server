//! One category's browse list (`category=10`, no search) of "Movies" / "Series", as Node's
//! routes/stalkerV2/movies.ts and series.ts build it before enrichArtworkFromTmdb: the
//! category's cached list (services/xtreamCache.ts getOrRefreshVodStreams / ...SeriesList) with
//! the route's own field changes, then overrides.ts applyPortalItemOverrides without a search
//! (hidden and moved-out dropped, renamed, items moved in from other categories appended,
//! sort_order). The list is read from the catalog snapshot, as catalog_all.rs does.
//! rust/tests/cases/catalog-category.json is recorded from Node's functions.
//!
//! Left to Node (None) where Node would call the portal or answer differently:
//! - a category the snapshot lacks, a list the cache no longer holds or that is empty (Node asks
//!   the portal), and a list past its expiry (Node answers it but also refreshes it from the
//!   portal in the background, which only Node does);
//! - a list, or a source list of an item moved in, that was written since the snapshot with
//!   other entries (Node reads the cache);
//! - an item moved in whose fields the later `catalog_page::page_data` would change (Node does
//!   not give moved-in items the route's field changes: a series has no series flag, an item
//!   without `screenshot_uri` gets none), and any override this cannot read as Node does.
//!
//! The route's field changes (`id` as text, the `screenshot_uri` fallback, a series' flag and
//! plot / cast / genre fallbacks) are made here, before the overrides, in Node's order;
//! page_data makes them again on what this returns, which changes nothing: each is "set the
//! key to a value computed from the fields it falls back to", the computed value is the same the
//! second time, and a key that exists keeps its place.

use crate::catalog_all::{ListChecks, kind, list_is_current, parse_int_text, prefix};
use crate::catalog_file::CatalogFile;
use crate::catalog_groups::{order, truthy};
use crate::js_json::{JsObject, falsy};
use crate::time::parse_sequelize_date;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};

/// What the overrides did to one item.
enum Change {
    /// As the list has it (with the route's field changes).
    Plain,
    /// Renamed by the override's display name.
    Name(String),
    /// Moved in from another category's list: its fields as that list has them, `id` set, and
    /// the name the override gives (`display_name ?? name`; None keeps the item's own).
    MovedIn { name: Option<String> },
}

struct Shown {
    /// The snapshot list entry.
    entry: usize,
    /// `String(stream_id)` / `String(series_id)`, or for an item moved in the id its override
    /// names.
    id: String,
    change: Change,
}

/// The items of the category list after the overrides, in browse order.
pub struct CategoryList {
    series: bool,
    series_flag: String,
    items: Vec<Shown>,
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

fn truthy_raw(raw: Option<&str>) -> bool {
    raw.is_some_and(|r| !falsy(r))
}

/// `a || b || ...` of stored values: the first truthy one, else the last.
fn or<'a>(values: &[Option<&'a str>]) -> Option<&'a str> {
    values
        .iter()
        .copied()
        .find(|v| truthy_raw(*v))
        .unwrap_or(*values.last()?)
}

/// `String(v)` of a stored value (None for an object or array).
fn js_string(raw: Option<&str>) -> Option<String> {
    let Some(raw) = raw else {
        return Some("undefined".into());
    };
    match raw.as_bytes().first()? {
        b'"' => serde_json::from_str::<String>(raw).ok(),
        b'{' | b'[' => None,
        _ => Some(raw.to_string()),
    }
}

/// The route's own changes to a category item (movies.ts / series.ts).
fn route_changes(item: &mut JsObject, series: bool, flag: &str) -> Option<()> {
    let empty = Some("\"\"");
    if series {
        if flag == "__proto__" {
            return None;
        }
        let id = json_str(&js_string(item.get("series_id"))?);
        let shot = or(&[item.get("screenshot_uri"), item.get("cover"), empty])?.to_string();
        let description = or(&[item.get("description"), item.get("plot"), empty])?.to_string();
        let actors = or(&[item.get("actors"), item.get("cast"), empty])?.to_string();
        let genres = or(&[item.get("genres_str"), item.get("genre"), empty])?.to_string();
        item.set("id", Some(id));
        item.set(flag, Some("1".into()));
        item.set("screenshot_uri", Some(shot));
        item.set("description", Some(description));
        item.set("actors", Some(actors));
        item.set("genres_str", Some(genres));
    } else {
        let id = json_str(&js_string(item.get("stream_id"))?);
        let shot = or(&[item.get("screenshot_uri"), item.get("stream_icon"), empty])?.to_string();
        item.set("id", Some(id));
        item.set("screenshot_uri", Some(shot));
    }
    Some(())
}

/// The snapshot list of a category.
fn find_list(cat: &CatalogFile, series: bool, id: &str) -> Option<Option<usize>> {
    for c in 0..cat.list_category_count() {
        let l = cat.list_category(c).ok()?;
        if l.series == series && l.id == id {
            return Some(Some(c));
        }
    }
    Some(None)
}

/// An entry's `String(stream_id)` / `String(series_id)`.
fn item_id(cat: &CatalogFile, entry: usize) -> Option<String> {
    Some(
        cat.list_item_id(entry)
            .ok()?
            .unwrap_or_else(|| "undefined".into()),
    )
}

/// The category's browse list as of `now_ms` (its freshness is part of the answer); None leaves
/// the request to Node. Not per profile: neither the lists nor the item overrides are.
/// `series_flag` is the setting seriesFlag (read for a series list only).
pub fn category_list(
    conn: &Connection,
    cat: &CatalogFile,
    series: bool,
    category: &str,
    series_flag: &str,
    checks: &ListChecks,
    now: u64,
) -> Option<CategoryList> {
    if category.is_empty() || category == "*" || category.starts_with("vcat_") {
        return None;
    }
    let kind = kind(series);
    let key = format!("{}{category}", prefix(series));
    let c = find_list(cat, series, category)??;
    // Fresh: Node answers a list past its expiry from the cache but also refreshes it from the
    // portal (xtreamCache.getWithStaleness, `expiresAt < new Date()`).
    let expires: Option<Sql> = conn
        .query_row(
            "SELECT expiresAt FROM xtream_cache WHERE key = ?1",
            [&key],
            |r| r.get(0),
        )
        .optional()
        .ok()?;
    let Some(Sql::Text(expires)) = expires else {
        return None;
    };
    if parse_sequelize_date(&expires)? < now {
        return None;
    }
    if !list_is_current(conn, cat, &key, c, checks)? {
        return None;
    }
    let list = cat.list_category(c).ok()?;
    if list.end <= list.start {
        return None;
    }

    // Every override of this kind, in stored order (overrides.ts getAllContentOverrides).
    struct Ov {
        key: String,
        name: Sql,
        hidden: Sql,
        target: Sql,
        original: Sql,
        sort_order: Sql,
    }
    let mut statement = conn
        .prepare("SELECT item_key, display_name, hidden, target_category_id, original_category_id, sort_order FROM content_overrides WHERE item_type = ?1 ORDER BY rowid")
        .ok()?;
    let rows = statement
        .query_map([kind], |r| {
            Ok(Ov {
                key: match r.get::<_, Sql>(0)? {
                    Sql::Text(t) => t,
                    _ => String::new(),
                },
                name: r.get(1)?,
                hidden: r.get(2)?,
                target: r.get(3)?,
                original: r.get(4)?,
                sort_order: r.get(5)?,
            })
        })
        .ok()?;
    let mut ovs: Vec<Ov> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let ov = row.ok()?;
        if ov.key.is_empty() {
            return None;
        }
        // The key is unique; a repeat would replace in a Map but keep its first place.
        match by_key.get(&ov.key) {
            Some(&i) => ovs[i] = ov,
            None => {
                by_key.insert(ov.key.clone(), ovs.len());
                ovs.push(ov);
            }
        }
    }
    let text_of = |v: &Sql| -> Option<Option<String>> {
        match v {
            Sql::Null => Some(None),
            Sql::Text(t) => Some(Some(t.clone())),
            _ => None,
        }
    };

    let mut result: Vec<Shown> = Vec::with_capacity(list.end - list.start);
    // Overrides that apply to the items returned, by the key they are looked up under.
    let mut used: HashMap<String, usize> = HashMap::new();
    for entry in list.start..list.end {
        let id = item_id(cat, entry)?;
        let key = format!("{kind}_{}", parse_int_text(&id)?);
        let Some(&oi) = by_key.get(&key) else {
            result.push(Shown {
                entry,
                id,
                change: Change::Plain,
            });
            continue;
        };
        let ov = &ovs[oi];
        if truthy(&ov.hidden) {
            continue;
        }
        // Moved to another category.
        if text_of(&ov.target)?.is_some_and(|t| !t.is_empty() && t != category) {
            continue;
        }
        used.insert(key, oi);
        let change = match text_of(&ov.name)?.filter(|n| !n.is_empty()) {
            Some(name) => Change::Name(name),
            None => Change::Plain,
        };
        result.push(Shown { entry, id, change });
    }

    // Moved in from other categories, appended in override order.
    if !ovs.is_empty() {
        let mut existing: HashSet<String> = HashSet::new();
        for s in &result {
            existing.insert(parse_int_text(&s.id)?);
        }
        for (oi, ov) in ovs.iter().enumerate() {
            if text_of(&ov.target)?.as_deref() != Some(category) || truthy(&ov.hidden) {
                continue;
            }
            let Some(original) = text_of(&ov.original)?.filter(|o| !o.is_empty()) else {
                continue;
            };
            let id = ov.key.replacen(&format!("{kind}_"), "", 1);
            if existing.contains(&id) {
                continue;
            }
            // Node reads the source list from the cache: the snapshot's must equal it.
            let source = find_list(cat, series, &original)??;
            let source_key = format!("{}{original}", prefix(series));
            if !list_is_current(conn, cat, &source_key, source, checks)? {
                return None;
            }
            let range = cat.list_category(source).ok()?;
            let mut found = None;
            for entry in range.start..range.end {
                if item_id(cat, entry)? == id {
                    found = Some(entry);
                    break;
                }
            }
            let Some(entry) = found else { continue };
            used.insert(format!("{kind}_{id}"), oi);
            result.push(Shown {
                entry,
                change: Change::MovedIn {
                    name: text_of(&ov.name)?,
                },
                id,
            });
        }
    }

    // sort_order, when any override that applies has one (stable; the rest last).
    if used
        .values()
        .any(|&oi| !matches!(ovs[oi].sort_order, Sql::Null))
    {
        let mut keyed: Vec<(f64, Shown)> = Vec::with_capacity(result.len());
        for s in result {
            let key = format!("{kind}_{}", parse_int_text(&s.id)?);
            let o = match used.get(&key) {
                Some(&oi) => order(&ovs[oi].sort_order)?,
                None => f64::INFINITY,
            };
            keyed.push((o, s));
        }
        keyed.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        result = keyed.into_iter().map(|(_, s)| s).collect();
    }
    // An item moved in that page_data would change is known now, not at the page.
    for shown in &result {
        if matches!(shown.change, Change::MovedIn { .. }) {
            item_json(cat, shown, series, series_flag)?;
        }
    }
    Some(CategoryList {
        series,
        series_flag: series_flag.to_string(),
        items: result,
    })
}

impl CategoryList {
    /// `total_items`: the items after the overrides.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Items `offset..offset + count` as JSON text (JSON.stringify of each item), before
    /// enrichArtworkFromTmdb; None when one cannot be written as Node writes it.
    pub fn page(&self, cat: &CatalogFile, offset: usize, count: usize) -> Option<Vec<String>> {
        let end = offset.saturating_add(count).min(self.len());
        (offset.min(end)..end)
            .map(|i| self.item(cat, &self.items[i]))
            .collect()
    }

    fn item(&self, cat: &CatalogFile, shown: &Shown) -> Option<String> {
        item_json(cat, shown, self.series, &self.series_flag)
    }
}

/// One item as JSON text; None when page_data's own field changes would change a moved-in item.
fn item_json(cat: &CatalogFile, shown: &Shown, series: bool, flag: &str) -> Option<String> {
    let mut o = JsObject::from_js(&cat.list_item_json(shown.entry).ok()?)?;
    match &shown.change {
        Change::Plain => route_changes(&mut o, series, flag)?,
        Change::Name(name) => {
            route_changes(&mut o, series, flag)?;
            o.set("name", Some(json_str(name)));
        }
        Change::MovedIn { name } => {
            o.set("id", Some(json_str(&shown.id)));
            if let Some(name) = name {
                o.set("name", Some(json_str(name)));
            }
            // Node leaves such an item as it is; page_data would still apply the route's
            // changes to it: only when they change nothing can the two agree.
            let written = o.to_json();
            let mut again = JsObject::from_js(&written)?;
            route_changes(&mut again, series, flag)?;
            return (again.to_json() == written).then_some(written);
        }
    }
    Some(o.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::path::Path;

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

    #[test]
    fn route_changes_twice_change_nothing() {
        for (series, text) in [
            (
                false,
                r#"{"num":1,"name":"A","stream_id":5,"stream_icon":"http://x.invalid/a.jpg"}"#,
            ),
            (
                false,
                r#"{"stream_id":"7","screenshot_uri":"","stream_icon":"","id":3,"name":"B"}"#,
            ),
            (
                true,
                r#"{"series_id":9,"cover":"http://x.invalid/c.jpg","plot":"P","cast":"C","genre":"G"}"#,
            ),
            (
                true,
                r#"{"series_id":9,"screenshot_uri":"","description":"","actors":0,"is_series":0,"name":"S"}"#,
            ),
        ] {
            let mut once = JsObject::from_js(text).unwrap();
            route_changes(&mut once, series, "is_series").unwrap();
            let written = once.to_json();
            let mut twice = JsObject::from_js(&written).unwrap();
            route_changes(&mut twice, series, "is_series").unwrap();
            assert_eq!(twice.to_json(), written, "{text}");
        }
    }

    #[test]
    fn category_lists_match_node() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("catalog-category.json")).unwrap(),
        )
        .unwrap();
        let cat = CatalogFile::open(
            &dir.join("catalog").join(data["file"].as_str().unwrap()),
            &crate::catalog_file::Tiers::default(),
        )
        .unwrap();
        let flag = data["seriesFlag"].as_str().unwrap();
        let (mut answered, mut pages) = (0, 0);
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let conn = tables_of(case);
            let checks = ListChecks::default();
            let got = category_list(
                &conn,
                &cat,
                case["type"] == "series",
                case["category"].as_str().unwrap(),
                flag,
                &checks,
                case["now"].as_u64().unwrap(),
            );
            if case["rustNone"].as_bool().unwrap() {
                assert!(got.is_none(), "{name}: should be left to Node");
                continue;
            }
            let list = got.unwrap_or_else(|| panic!("{name}: left to Node"));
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
                pages += 1;
            }
        }
        assert!(answered >= 10, "{answered} answered");
        assert!(pages >= 40, "{pages} pages");
    }
}
