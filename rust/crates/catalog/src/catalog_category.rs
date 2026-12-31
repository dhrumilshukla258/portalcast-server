//! One category's list (`category=10`, browsed or searched) of "Movies" / "Series", as Node's
//! routes/stalkerV2/movies.ts and series.ts build it before enrichArtworkFromTmdb: the
//! category's cached list (services/xtreamCache.ts getOrRefreshVodStreams / ...SeriesList) with
//! the route's own field changes, then overrides.ts applyPortalItemOverrides without a search
//! (hidden and moved-out dropped, renamed, items moved in from other categories appended,
//! sort_order). The list is read from the catalog snapshot, or from the cache where it changed.
//! rust/tests/cases/catalog-category.json is recorded from Node's functions.
//!
//! With a search: the titles that match, best first (searchIndex.ts, by the catalog's own index), then
//! the overrides without what was moved in and without sort_order.
//!
//! Left to Node (None) where Node would call the portal or answer differently:
//! - a category with no list in the snapshot or the cache, an empty one, and a list past its
//!   expiry (Node answers it but also refreshes it from the portal in the background, which only
//!   Node does);
//! - a list this cannot read as Node does (catalog_changed.rs: an entry that is no object,
//!   over the memory kept for changed lists);
//! - an item moved in whose fields the later `catalog_page::page_data` would change (Node does
//!   not give moved-in items the route's field changes: a series has no series flag, an item
//!   without `screenshot_uri` gets none), and any override this cannot read as Node does.
//!
//! A list written since the snapshot was built (a provider update), or one the snapshot lacks, is
//! read from the cache as Node reads it (catalog_changed.rs), and so is the source list of an
//! item moved in.
//!
//! Without Node (`is_alone`) nobody else answers, so most of this is answered here: a list past its expiry as it
//! is (the caller has it read again: `needs`), one that is not there or empty as an empty page, one over the
//! memory for changed lists read for this page alone, a moved-in item with the route's field changes, and a
//! category of the admin's own (`vcat_`): the items moved into it, in the order they were moved.
//!
//! The route's field changes (`id` as text, the `screenshot_uri` fallback, a series' flag and
//! plot / cast / genre fallbacks) are made here, before the overrides, in Node's order;
//! page_data makes them again on what this returns, which changes nothing: each is "set the
//! key to a value computed from the fields it falls back to", the computed value is the same the
//! second time, and a key that exists keeps its place.

use crate::catalog_all::{ListChecks, kind, parse_int_text, prefix};
use crate::catalog_changed::{
    Changed, EXTRA_BIT, ExtraSet, ItemRef, ListState, cached_text, list_state,
};
use crate::catalog_file::CatalogFile;
use crate::catalog_groups::{order, truthy};
use crate::catalog_search::SearchView;
use crate::js_json::{JsObject, falsy, js_string};
use crate::time::parse_sequelize_date;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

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
    /// The snapshot list entry, or the item of a list written since.
    entry: ItemRef,
    /// `String(stream_id)` / `String(series_id)`, or for an item moved in the id its override
    /// names.
    id: String,
    change: Change,
}

/// The items of the category list after the overrides, in browse order.
pub struct CategoryList {
    series: bool,
    series_flag: String,
    is_alone: bool,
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

/// What a category's list needs from the provider before, or while, its page is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    Nothing,
    /// It is past its expiry: shown as it is, and read again meanwhile.
    Refresh,
    /// There is none: read first.
    List,
}

/// Only asked without Node, where the provider's lists are kept here.
pub fn needs(conn: &Connection, series: bool, category: &str, now: u64) -> Needs {
    if category == "*" || category.starts_with("vcat_") {
        return Needs::Nothing;
    }
    let key = format!("{}{category}", prefix(series));
    let found = conn.query_row(
        "SELECT expiresAt, value IS NULL FROM xtream_cache WHERE key = ?1",
        [&key],
        |r| Ok((r.get::<_, Sql>(0)?, r.get::<_, bool>(1)?)),
    );
    match found.optional() {
        Ok(None | Some((_, true))) => Needs::List,
        Ok(Some((Sql::Text(expires), false)))
            if parse_sequelize_date(&expires).is_some_and(|expires| expires >= now) =>
        {
            Needs::Nothing
        }
        Ok(Some(_)) => Needs::Refresh,
        // The page itself says what is wrong.
        Err(_) => Needs::Nothing,
    }
}

/// A category's items as they are now.
fn items_of(
    conn: &Connection,
    cat: &CatalogFile,
    series: bool,
    category: &str,
    checks: &ListChecks,
    is_alone: bool,
) -> Option<Vec<ItemRef>> {
    let state = list_state(conn, cat, series, category, checks);
    let state = state.or_else(|| {
        // Over what is kept in memory for changed lists: held for this page only.
        let text = cached_text(conn, &format!("{}{category}", prefix(series)));
        let list = Changed::parse(&text.filter(|_| is_alone)??, series)?;
        Some(ListState::Changed(Arc::new(list)))
    });
    state?.items(cat)
}

/// shared.ts filterBySearch over a category's list: the titles that match, best first, by the names
/// the provider gives them. All of them for a search without letters or digits. The catalog's index
/// finds them.
fn matches(cat: &CatalogFile, items: &[ItemRef], query: &str) -> Option<Vec<ItemRef>> {
    let mut extras = ExtraSet::default();
    if let Some(ItemRef::Extra(list, _)) = items.first() {
        extras.push(list.clone())?;
    }
    let raw: Vec<u32> = items
        .iter()
        .map(|item| match item {
            ItemRef::Snap(k) => u32::try_from(*k).ok().filter(|k| *k < EXTRA_BIT),
            ItemRef::Extra(_, i) => u32::try_from(*i).ok().map(|i| EXTRA_BIT | i),
        })
        .collect::<Option<_>>()?;
    let found = SearchView::new(&raw, &extras).search(cat, &raw, &extras, query)?;
    let item = |position: u32| items.get(position as usize).cloned();
    found.into_iter().map(item).collect()
}

/// The category's browse list as of `now_ms` (its freshness is part of the answer); None leaves
/// the request to Node. Not per profile: neither the lists nor the item overrides are.
/// `series_flag` is the setting seriesFlag (read for a series list only). `is_alone`: there is no Node.
/// With `search` the titles that match, best first: over the list as it is stored, however old (Node
/// never asks the portal for a search), and without what was moved in.
#[allow(clippy::too_many_arguments)]
pub fn category_list(
    conn: &Connection,
    cat: &CatalogFile,
    series: bool,
    category: &str,
    series_flag: &str,
    checks: &ListChecks,
    now: u64,
    is_alone: bool,
    search: Option<&str>,
) -> Option<CategoryList> {
    let is_own = category.starts_with("vcat_");
    if category.is_empty() || category == "*" || (is_own && !is_alone) {
        return None;
    }
    let kind = kind(series);
    // Fresh: Node answers a list past its expiry from the cache but also refreshes it from the
    // portal (xtreamCache.getWithStaleness, `expiresAt < new Date()`).
    if !is_alone && search.is_none() {
        let key = format!("{}{category}", prefix(series));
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
    }
    // The list as it is now: the snapshot's, or what the cache holds (written since the
    // snapshot, or one it lacks). One that is not there or is empty makes Node ask the portal.
    let list = match search {
        _ if is_own => Vec::new(),
        Some(query) => {
            let all = items_of(conn, cat, series, category, checks, true)?;
            matches(cat, &all, query)?
        }
        None => items_of(conn, cat, series, category, checks, is_alone)?,
    };
    if list.is_empty() && !is_alone && search.is_none() {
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

    let mut result: Vec<Shown> = Vec::with_capacity(list.len());
    // Overrides that apply to the items returned, by the key they are looked up under.
    let mut used: HashMap<String, usize> = HashMap::new();
    for entry in list {
        let id = entry.id(cat)?;
        let key = format!("{kind}_{}", parse_int_text(&id));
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
    if !ovs.is_empty() && search.is_none() {
        let mut existing: HashSet<String> = HashSet::new();
        for s in &result {
            existing.insert(parse_int_text(&s.id));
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
            // Node reads the source list from the cache, as it is now.
            let mut found = None;
            for entry in items_of(conn, cat, series, &original, checks, is_alone)? {
                if entry.id(cat)? == id {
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

    // sort_order, when any override that applies has one (stable; the rest last). Node's own categories have none,
    // and matches keep their rank.
    if !is_own
        && search.is_none()
        && used
            .values()
            .any(|&oi| !matches!(ovs[oi].sort_order, Sql::Null))
    {
        let mut keyed: Vec<(f64, Shown)> = Vec::with_capacity(result.len());
        for s in result {
            let key = format!("{kind}_{}", parse_int_text(&s.id));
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
            item_json(cat, shown, series, series_flag, is_alone)?;
        }
    }
    Some(CategoryList {
        series,
        series_flag: series_flag.to_string(),
        is_alone,
        items: result,
    })
}

impl CategoryList {
    /// `total_items`: the items after the overrides.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
        item_json(cat, shown, self.series, &self.series_flag, self.is_alone)
    }
}

/// One item as JSON text; None when page_data's own field changes would change a moved-in item.
fn item_json(
    cat: &CatalogFile,
    shown: &Shown,
    series: bool,
    flag: &str,
    is_alone: bool,
) -> Option<String> {
    let mut o = JsObject::from_js(&shown.entry.json(cat)?)?;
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
            // Without Node it gets them: a picture and a text it would lack else.
            return (is_alone || again.to_json() == written).then_some(written);
        }
    }
    Some(o.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn tables_of(case: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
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
        let dir = portalcast_base::testing::cases();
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
                false,
                None,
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
        assert!(answered >= 15, "{answered} answered");
        assert!(pages >= 40, "{pages} pages");
    }

    /// A search inside a category: the same with Node and without, however old the list is.
    #[test]
    fn a_category_is_searched() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("catalog-category.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let file = dir.join("catalog").join(data["file"].as_str().unwrap());
        let cat = CatalogFile::open(&file, &crate::catalog_file::Tiers::default()).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        conn.execute_batch("CREATE TABLE catalog_changes (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT, key TEXT)").unwrap();
        let old = "2026-12-01 10:00:00.000 +00:00";
        let films = r#"[{"stream_id":71,"name":"Amber Tide Returns"},{"stream_id":72,"name":"Glass Orchard"},{"stream_id":73,"name":"Amber Tide"},{"stream_id":74,"name":"Tide of Amber"},{"stream_id":75,"name":"Amber Tide Hidden"}]"#;
        conn.execute(
            "INSERT INTO xtream_cache (key, value, expiresAt) VALUES ('vod_streams_Krimi 99', ?1, ?2)",
            [films, old],
        )
        .unwrap();
        // Renamed and put first, hidden, and one moved in from elsewhere.
        conn.execute_batch(
            "INSERT INTO content_overrides (item_key, item_type, display_name, original_category_id, target_category_id, hidden, sort_order, createdAt, updatedAt) VALUES
             ('movie_74', 'movie', 'Another Name', NULL, NULL, 0, 1, 'x', 'x'),
             ('movie_75', 'movie', NULL, NULL, NULL, 1, NULL, 'x', 'x'),
             ('movie_81', 'movie', 'Amber Tide Moved', '9901', 'Krimi 99', 0, NULL, 'x', 'x')",
        )
        .unwrap();
        let checks = ListChecks::default();
        let found = |series: bool, category: &str, query: &str| -> Vec<(String, String)> {
            let of = |is_alone| {
                let list = category_list(
                    &conn,
                    &cat,
                    series,
                    category,
                    "is_series",
                    &checks,
                    parse_sequelize_date("2026-12-23 10:00:00.000 +00:00").unwrap(),
                    is_alone,
                    Some(query),
                );
                let list = list.unwrap_or_else(|| panic!("{category} {query}: no answer"));
                list.page(&cat, 0, list.len()).unwrap()
            };
            let page = of(true);
            assert_eq!(page, of(false), "{category} {query}");
            let item = |text: &String| {
                let item: Value = serde_json::from_str(text).unwrap();
                let text = |key: &str| item[key].as_str().unwrap_or_default().to_string();
                (text("id"), text("name"))
            };
            page.iter().map(item).collect()
        };
        let ids = |query: &str| -> Vec<String> {
            let found = found(false, "Krimi 99", query);
            found.into_iter().map(|(id, _)| id).collect()
        };
        assert_eq!(ids("amber tide"), ["73", "71", "74"]);
        assert_eq!(ids("orchrd"), ["72"]);
        assert_eq!(ids("nothing like it"), [""; 0]);
        // Without letters or digits: all of them, as the provider lists them.
        assert_eq!(ids("!"), ["71", "72", "73", "74"]);
        assert_eq!(
            found(false, "Krimi 99", "tide of amber")[0],
            ("74".to_string(), "Another Name".to_string())
        );
        assert!(found(false, "9903", "amber").is_empty());
        // Categories of the catalog's own file.
        for c in 0..cat.list_category_count() {
            let l = cat.list_category(c).unwrap();
            let (series, id) = (l.series, l.id.to_string());
            for (item, name) in found(series, &id, " ").into_iter().take(5) {
                if crate::catalog_search::normalize(&name).is_empty() {
                    continue;
                }
                let hits = found(series, &id, &name);
                assert!(hits.iter().any(|h| h.0 == item), "{id}: {name}");
            }
        }
    }

    /// Without Node each of these has an answer: what Node was asked for is answered here.
    #[test]
    fn alone_every_category_has_a_page() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("catalog-category.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let file = dir.join("catalog").join(data["file"].as_str().unwrap());
        let cat = CatalogFile::open(&file, &crate::catalog_file::Tiers::default()).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        conn.execute_batch("CREATE TABLE catalog_changes (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT, key TEXT)").unwrap();
        let store = |key: &str, json: &str, expires: &str| {
            conn.execute(
                "INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?1, ?2, ?3)",
                [key, json, expires],
            )
            .unwrap();
        };
        let (old, new) = (
            "2026-12-01 10:00:00.000 +00:00",
            "2026-12-24 10:00:00.000 +00:00",
        );
        let now = parse_sequelize_date("2026-12-23 10:00:00.000 +00:00").unwrap();
        // No category of the recorded file.
        let films = r#"[{"stream_id":71,"name":"Amber Tide","stream_icon":"http://x.invalid/a.jpg"},{"stream_id":72,"name":"Glass Orchard"}]"#;
        store("vod_streams_9901", films, old);
        store("vod_streams_9902", "[]", new);
        for (id, category) in [("72", "vcat_5"), ("71", "vcat_5")] {
            conn.execute(
                "INSERT INTO content_overrides (item_key, item_type, original_category_id, target_category_id, hidden, sort_order, createdAt, updatedAt)
                 VALUES ('movie_' || ?1, 'movie', '9901', ?2, 0, NULL, ?3, ?3)",
                [id, category, new],
            )
            .unwrap();
        }
        let checks = ListChecks::default();
        let list = |category: &str, is_alone| {
            category_list(
                &conn,
                &cat,
                false,
                category,
                "is_series",
                &checks,
                now,
                is_alone,
                None,
            )
        };
        let names = |category: &str| -> Vec<String> {
            let list = list(category, true).unwrap();
            let page = list.page(&cat, 0, 14).unwrap();
            let item = |text: &String| serde_json::from_str::<Value>(text).unwrap();
            page.iter()
                .map(|text| item(text)["name"].as_str().unwrap().to_string())
                .collect()
        };
        for category in ["9901", "9902", "9903", "vcat_5", "vcat_6"] {
            assert!(list(category, false).is_none(), "{category}: Node's");
        }
        // Both were moved away from the first.
        assert_eq!(names("9901"), [""; 0]);
        assert_eq!(names("vcat_5"), ["Glass Orchard", "Amber Tide"]);
        for nothing in ["9902", "9903", "vcat_6"] {
            assert_eq!(names(nothing), [""; 0], "{nothing}");
        }
        conn.execute("DELETE FROM content_overrides", []).unwrap();
        assert_eq!(names("9901"), ["Amber Tide", "Glass Orchard"]);
        for (category, want) in [
            ("9901", Needs::Refresh),
            ("9902", Needs::Nothing),
            ("9903", Needs::List),
            ("vcat_5", Needs::Nothing),
            ("*", Needs::Nothing),
        ] {
            assert_eq!(needs(&conn, false, category, now), want, "{category}");
        }
        assert_eq!(needs(&conn, true, "9901", now), Needs::List);
    }
}
