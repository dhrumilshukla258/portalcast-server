//! "All Movies" / "All Series" (category "*"), browsed or searched, as Node's
//! src/content/catalog/all.ts allPage gives it over views.ts: the visible categories' lists in
//! genre order, read from the catalog snapshot file or, for a list written since (a provider
//! update), from the cache (catalog_changed.rs), with the content manager's overrides (hidden
//! and moved out dropped, renames, items moved in appended, sort_order).
//! rust/tests/cases/catalog-all.json is recorded from Node.
//!
//! Left to Node (None) where this could answer differently: a list this cannot read as Node
//! does or over the 40 MB kept for changed lists (catalog_changed.rs; without Node its
//! `without_node` stands in), an
//! override this cannot read as Node does, a rename of an entry that is not an object, and a
//! search over a changed list with a title or year that is not text or a number. An empty
//! catalog is None too (Node then answers another way).

pub use crate::catalog_changed::ListChecks;
use crate::catalog_changed::{EXTRA_BIT, ExtraSet, ItemRef, ListState, list_state, without_node};
use crate::catalog_file::CatalogFile;
use crate::catalog_groups::{order, strip_id, truthy};
use crate::catalog_search::SearchView;
use crate::js_json::JsObject;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// The visible lists of one kind and what the overrides do to them. A position is a place in
/// `raw`, the order search ranks ties by.
#[derive(Default)]
pub struct AllList {
    /// The visible categories' lists in genre order: a snapshot list entry, or (with EXTRA_BIT)
    /// an item of a list written since, by its index in `extras`.
    raw: Vec<u32>,
    extras: ExtraSet,
    /// Positions in browse order; None when it is `raw` as it stands. A position past `raw` is
    /// an item moved in from another list (`moved`).
    browse: Option<Vec<u32>>,
    /// Items moved in, as JSON text.
    moved: Vec<String>,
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

    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
        if self.raw.is_empty() {
            return Some(Vec::new());
        }
        let view = self
            .search
            .get_or_init(|| SearchView::new(cat, &self.raw, &self.extras));
        let mut found = view.search(cat, &self.raw, &self.extras, query)?;
        found.retain(|p| !self.dropped.contains(p));
        Some(found)
    }

    /// The item at a position, as JSON text.
    pub fn item(&self, cat: &CatalogFile, position: u32) -> Option<String> {
        let Some(&entry) = self.raw.get(position as usize) else {
            return self.moved.get(position as usize - self.raw.len()).cloned();
        };
        let json = if entry & EXTRA_BIT != 0 {
            self.extras.json(entry & !EXTRA_BIT)?.to_string()
        } else {
            cat.list_item_json(entry as usize).ok()?
        };
        match self.names.get(&position) {
            None => Some(json),
            Some(name) => {
                let mut o = JsObject::from_js(&json)?;
                o.set("name", Some(serde_json::to_string(name).ok()?));
                Some(o.to_json())
            }
        }
    }

    /// `String(item.stream_id)` of the entry at a raw position.
    fn id_at(&self, cat: &CatalogFile, position: usize) -> Option<String> {
        let entry = self.raw[position];
        if entry & EXTRA_BIT != 0 {
            return self.extras.id(entry & !EXTRA_BIT).map(str::to_string);
        }
        Some(
            cat.list_item_id(entry as usize)
                .ok()?
                .unwrap_or_else(|| "undefined".into()),
        )
    }
}

pub const fn prefix(series: bool) -> &'static str {
    if series {
        "series_list_"
    } else {
        "vod_streams_"
    }
}

pub const fn kind(series: bool) -> &'static str {
    if series { "series" } else { "movie" }
}

/// JavaScript's String(parseInt(id)) for an id, as overrides are keyed (contentKey); None where
/// the number would not come back as written (past 2^53).
pub fn parse_int_text(id: &str) -> Option<String> {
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

/// The "*" browse list of `series` or movies for `profile` (the route's active profile id, 0
/// for none); `active` is the active profile as overrides read it. None: leave to Node, also
/// where no visible list has a title (it asks the provider then); with `is_alone` that is an empty list.
pub fn all_list(
    conn: &Connection,
    cat: &CatalogFile,
    series: bool,
    profile: i64,
    active: Option<i64>,
    checks: &ListChecks,
    is_alone: bool,
) -> Option<AllList> {
    let kind = kind(series);
    let cats = visible_categories(conn, series, profile, active)?;
    // The visible lists as they are now: the snapshot's, or what the cache holds.
    let mut raw: Vec<u32> = Vec::new();
    let mut extras = ExtraSet::default();
    let now = |id: &str| {
        list_state(conn, cat, series, id, checks)
            .or_else(|| without_node(conn, cat, series, id).filter(|_| is_alone))
    };
    for id in &cats {
        match now(id)? {
            ListState::Snapshot(c) => {
                let l = cat.list_category(c).ok()?;
                let end = u32::try_from(l.end).ok().filter(|e| *e < EXTRA_BIT)?;
                raw.extend(u32::try_from(l.start).ok()?..end);
            }
            ListState::Empty => {}
            ListState::Changed(list) => {
                let start = extras.push(list.clone())?;
                raw.extend((0..list.len() as u32).map(|i| EXTRA_BIT | (start + i)));
            }
        }
    }
    if raw.is_empty() {
        return is_alone.then(AllList::default);
    }
    if raw.len() >= EXTRA_BIT as usize {
        return None;
    }
    let mut list = AllList {
        raw,
        extras,
        ..AllList::default()
    };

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
        return Some(list);
    }
    let text_of = |v: &Sql| -> Option<Option<String>> {
        match v {
            Sql::Null => Some(None),
            Sql::Text(t) => Some(Some(t.clone())),
            _ => None,
        }
    };
    let n = list.raw.len();
    let mut used: HashSet<String> = HashSet::new();
    let mut present: HashSet<String> = HashSet::new();
    let mut shown: Vec<u32> = Vec::with_capacity(n);
    let mut dropped = HashSet::new();
    let mut keys: Vec<String> = Vec::with_capacity(n);
    let mut names = HashMap::new();
    for position in 0..n {
        let id = parse_int_text(&list.id_at(cat, position)?)?;
        let key = format!("{kind}_{id}");
        let position = position as u32;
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
    // Moved into "*" from another list, read from the cache as that list is now.
    let mut moved: Vec<String> = Vec::new();
    for key in &keys_in_order {
        let ov = &all[key];
        if text_of(&ov.target)?.as_deref() != Some("*")
            || truthy(&ov.hidden)
            || !truthy(&ov.original)
        {
            continue;
        }
        let item_id = key.replacen(&format!("{kind}_"), "", 1);
        if !key.starts_with(&format!("{kind}_")) {
            return None;
        }
        if present.contains(&item_id) {
            continue;
        }
        let original = text_of(&ov.original)??;
        let source = now(&original)?.items(cat)?;
        let mut found: Option<ItemRef> = None;
        for item in source {
            if item.id(cat)? == item_id {
                found = Some(item);
                break;
            }
        }
        let Some(found) = found else { continue };
        // `{ ...srcItem, id: itemId, name: ov.display_name ?? srcItem.name }`.
        let mut item = JsObject::from_js(&found.json(cat)?)?;
        item.set("id", Some(serde_json::to_string(&item_id).ok()?));
        if let Some(name) = text_of(&ov.name)? {
            item.set("name", Some(serde_json::to_string(&name).ok()?));
        }
        shown.push(u32::try_from(n + moved.len()).ok()?);
        keys.push(format!("{kind}_{}", parse_int_text(&item_id)?));
        moved.push(item.to_json());
        used.insert(key.clone());
    }
    let mut has_sort = false;
    for key in &used {
        if !matches!(all[key].sort_order, Sql::Null) {
            has_sort = true;
        }
    }
    list.dropped = dropped;
    list.names = names;
    list.moved = moved;
    if !has_sort {
        list.browse = Some(shown);
        return Some(list);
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
    list.browse = Some(idx.iter().map(|&i| shown[i]).collect());
    Some(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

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
        let dir = portalcast_base::testing::cases();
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
                false,
            );
            // Left to Node: where Node has no list, and where Node answers but this cannot
            // give the same (the case says so).
            if case["length"].is_null() || case["rustNone"].as_bool() == Some(true) {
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
            }
            // Asked again, the comparison is not repeated.
            assert!(
                all_list(
                    &conn,
                    &cat,
                    case["type"] == "series",
                    active.unwrap_or(0),
                    active,
                    &checks,
                    false,
                )
                .is_some()
            );
        }
        assert!(answered >= 20, "{answered} answered");
    }

    /// Without Node nobody else can say that there is nothing.
    #[test]
    fn no_titles_are_an_empty_list_without_node() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("catalog-all.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let file = dir.join("catalog").join(data["file"].as_str().unwrap());
        let cat = CatalogFile::open(&file, &crate::catalog_file::Tiers::default()).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        for series in [false, true] {
            let checks = ListChecks::default();
            let ask = |is_alone| all_list(&conn, &cat, series, 1, Some(1), &checks, is_alone);
            assert!(ask(false).is_none());
            let list = ask(true).unwrap();
            assert_eq!(list.len(), 0);
            assert!(list.page(&cat, 0, 14).unwrap().is_empty());
            assert!(list.search(&cat, "amber").unwrap().is_empty());
        }
    }

    /// Over the memory for changed lists there is still an answer without Node: the file's older list.
    #[test]
    fn lists_over_the_cap_are_answered_without_node() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("catalog-all.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let file = dir.join("catalog").join(data["file"].as_str().unwrap());
        let cat = CatalogFile::open(&file, &crate::catalog_file::Tiers::default()).unwrap();
        let (mut over, mut older) = (0, 0);
        for case in data["cases"].as_array().unwrap() {
            let conn = tables_of(case);
            let (series, active) = (case["type"] == "series", case["active"].as_i64());
            let ask = |cap, is_alone| {
                let checks = ListChecks::with_cap(cap);
                let profile = active.unwrap_or(0);
                all_list(&conn, &cat, series, profile, active, &checks, is_alone)
            };
            if ask(crate::catalog_changed::CAP_BYTES, false).is_none() || ask(0, false).is_some() {
                continue;
            }
            over += 1;
            let got = ask(0, true).unwrap_or_else(|| panic!("{}: no answer", case["name"]));
            let page = |list: &AllList| list.page(&cat, 0, list.len()).unwrap();
            conn.execute("DELETE FROM catalog_changes", []).unwrap();
            let before = ask(crate::catalog_changed::CAP_BYTES, false);
            older += usize::from(before.is_some_and(|b| page(&b) == page(&got)));
        }
        assert!(
            over >= 2 && older >= 1,
            "{over} over the cap, {older} as the file has them"
        );
    }

    /// The memory a changed list of 5,000 items takes (see catalog_changed.rs) and the cap.
    #[test]
    fn a_changed_list_of_5000_items_is_small() {
        let mut text = String::from("[");
        for i in 0..5000 {
            if i > 0 {
                text.push(',');
            }
            text.push_str(&format!(
                r#"{{"num":{i},"name":"Some Title Number {i} Of The Collection","stream_type":"movie","stream_id":{},"stream_icon":"http://portal.invalid/{i}.jpg","rating":7,"year":"{}","added":"1700000000","category_id":"10","container_extension":"m3u8","screenshot_uri":"http://portal.invalid/{i}.jpg","description":"{}","actors":"","genres_str":"Drama","rating_imdb":"7.1","duration":90}}"#,
                100_000 + i,
                1980 + i % 40,
                "Lorem ipsum dolor sit amet. ".repeat(8)
            ));
        }
        text.push(']');
        let list = crate::catalog_changed::Changed::parse(&text, false).unwrap();
        assert_eq!(list.len(), 5000);
        let bytes = list.bytes();
        // About 4.4 MB for this item size, so the cap holds some nine such lists of 5,000.
        assert!(
            (text.len()..text.len() + (2 << 20)).contains(&bytes),
            "{bytes} bytes for {} of text",
            text.len()
        );
        assert!(crate::catalog_changed::CAP_BYTES / bytes >= 8);
    }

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
