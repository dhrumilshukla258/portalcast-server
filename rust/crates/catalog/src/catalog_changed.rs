//! Category lists written since the catalog snapshot was built, as Node's views.ts "Changed
//! lists" reads them: a list whose cache entry changed after the snapshot is read from the cache
//! (zlib, then JSON) once per change; when it equals the snapshot's it counts as current again,
//! otherwise it is kept parsed until the change number moves or the snapshot catches up.
//!
//! A kept list is packed: every item as its `JSON.stringify` text (js_json::restringify) in one
//! buffer with offsets, its id, its normalized title and year for the search, and the title's
//! terms sorted for lookups. For 5,000 items of about 600 bytes that is 3.0 MB of item text, 20 KB
//! of offsets, about 50 KB of ids, 150 KB of titles, 10 KB of years and about 0.9 MB of terms
//! (8 terms of 7 bytes, 12 bytes each): roughly 4.2 MB. All kept lists together are capped at
//! `CAP_BYTES`; a list that would pass the cap is left to Node (None), as is one with an entry that
//! is no object or an id that is one. Without Node, `without_node` says what is shown instead.
//!
//! A list with a title or year that is not text or a number is browsable but not `searchable`.

use crate::catalog_all::prefix;
use crate::catalog_file::CatalogFile;
use crate::catalog_search::normalize;
use crate::js_json::{self, JsObject};
use portalcast_base::provider_json;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex};

/// All kept changed lists together: 40 MB.
pub const CAP_BYTES: usize = 40 << 20;
/// Marks a raw entry of an "*" list as an item of a changed list (the rest is its global index).
pub const EXTRA_BIT: u32 = 1 << 31;

/// Texts in one buffer.
#[derive(Default)]
struct Packed {
    buf: String,
    /// Where each text ends (the first starts at 0).
    ends: Vec<u32>,
}

impl Packed {
    fn push(&mut self, s: &str) -> Option<()> {
        self.buf.push_str(s);
        self.ends.push(
            u32::try_from(self.buf.len())
                .ok()
                .filter(|n| *n < 1 << 31)?,
        );
        Some(())
    }

    fn get(&self, i: usize) -> &str {
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.buf[start..self.ends[i] as usize]
    }

    fn bytes(&self) -> usize {
        self.buf.len() + self.ends.len() * 4
    }
}

/// A category list read from the cache, packed.
pub struct Changed {
    items: Packed,
    ids: Packed,
    /// Normalized titles (empty when not `searchable`).
    norms: Packed,
    years: Vec<u16>,
    searchable: bool,
    /// Terms of the titles (words and two words joined), sorted: (start, length, item).
    term_text: String,
    terms: Vec<(u32, u32, u32)>,
}

/// `String(v)` of a stored value; None for an object or array.
pub fn js_string(raw: Option<&str>) -> Option<String> {
    let Some(raw) = raw else {
        return Some("undefined".into());
    };
    match raw.as_bytes().first()? {
        b'"' => serde_json::from_str::<String>(raw).ok(),
        b'{' | b'[' => None,
        _ => Some(raw.to_string()),
    }
}

/// Splits `JSON.stringify` text of an array into its items' texts.
fn split_array(canon: &str) -> Option<Vec<&str>> {
    let b = canon.as_bytes();
    if b.first() != Some(&b'[') || b.last() != Some(&b']') {
        return None;
    }
    let inner = &canon[1..canon.len() - 1];
    if inner.is_empty() {
        return Some(Vec::new());
    }
    let (mut depth, mut in_string, mut escaped, mut start) = (0usize, false, false, 0usize);
    let mut out = Vec::new();
    for (i, c) in inner.bytes().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                in_string = false;
            }
            continue;
        }
        match c {
            b'"' => in_string = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth = depth.checked_sub(1)?,
            b',' if depth == 0 => {
                out.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth != 0 || in_string {
        return None;
    }
    out.push(&inner[start..]);
    Some(out)
}

impl Changed {
    /// The list a cache entry holds (the entry's text, as the cache stores it); None where this
    /// cannot give what Node's parsed list gives. Anything that is not an array is an empty list
    /// (Node: `Array.isArray(value) ? value : null`).
    pub fn parse(text: &str, series: bool) -> Option<Changed> {
        // Lists are stored as JSON.stringify writes them; any other JSON takes the longer way.
        let canon = js_json::restringify(text).or_else(|| {
            let all = provider_json::read_body(text.as_bytes().to_vec()).ok()?;
            // What is no JSON comes back as one quoted text: a damaged list is not an empty one.
            all.starts_with('[').then(|| all.to_string())
        })?;
        let mut out = Changed {
            items: Packed::default(),
            ids: Packed::default(),
            norms: Packed::default(),
            years: Vec::new(),
            searchable: true,
            term_text: String::new(),
            terms: Vec::new(),
        };
        if !canon.starts_with('[') {
            return Some(out);
        }
        let id_field = if series { "series_id" } else { "stream_id" };
        let mut terms: Vec<(String, u32)> = Vec::new();
        for (n, item) in split_array(&canon)?.into_iter().enumerate() {
            let object = JsObject::from_js(item)?;
            out.ids.push(&js_string(object.get(id_field))?)?;
            out.items.push(item)?;
            // `String(item?.name ?? "")` and `String(item?.year ?? "").slice(0, 4)`.
            let optional = |key: &str| match object.get(key) {
                None | Some("null") => Some(String::new()),
                raw => js_string(raw),
            };
            let name = optional("name");
            let year = optional("year");
            let (Some(name), Some(year)) = (name, year) else {
                out.searchable = false;
                continue;
            };
            let first: Vec<char> = year.chars().take(4).collect();
            let y = if first.len() == 4 && first.iter().all(char::is_ascii_digit) {
                first.iter().collect::<String>().parse().ok()?
            } else {
                0
            };
            out.years.push(y);
            let norm = normalize(&name);
            let words: Vec<&str> = if norm.is_empty() {
                Vec::new()
            } else {
                norm.split(' ').collect()
            };
            let mut set: HashSet<String> = words.iter().map(|w| w.to_string()).collect();
            for pair in words.windows(2) {
                set.insert(format!("{}{}", pair[0], pair[1]));
            }
            terms.extend(set.into_iter().map(|t| (t, n as u32)));
            out.norms.push(&norm)?;
        }
        if !out.searchable {
            out.years.clear();
            out.norms = Packed::default();
            return Some(out);
        }
        terms.sort();
        for (term, item) in terms {
            let start = u32::try_from(out.term_text.len()).ok()?;
            out.term_text.push_str(&term);
            out.terms.push((start, term.len() as u32, item));
        }
        Some(out)
    }

    pub fn len(&self) -> usize {
        self.items.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The item's `JSON.stringify` text.
    pub fn json(&self, i: usize) -> &str {
        self.items.get(i)
    }

    /// `String(item.stream_id)` (`series_id`).
    pub fn id(&self, i: usize) -> &str {
        self.ids.get(i)
    }

    pub fn searchable(&self) -> bool {
        self.searchable
    }

    pub fn norm(&self, i: usize) -> &str {
        self.norms.get(i)
    }

    pub fn year(&self, i: usize) -> i64 {
        i64::from(self.years[i])
    }

    /// Bytes this holds in memory.
    pub fn bytes(&self) -> usize {
        self.items.bytes()
            + self.ids.bytes()
            + self.norms.bytes()
            + self.years.len() * 2
            + self.term_text.len()
            + self.terms.len() * 12
    }

    fn term_at(&self, t: usize) -> &[u8] {
        let (start, len, _) = self.terms[t];
        &self.term_text.as_bytes()[start as usize..(start + len) as usize]
    }

    /// The (term, item) pairs whose term starts with `w`.
    pub fn with_prefix<'a>(&'a self, w: &'a [u8]) -> impl Iterator<Item = (&'a [u8], usize)> {
        let from = self.terms.partition_point(|&(start, len, _)| {
            &self.term_text.as_bytes()[start as usize..(start + len) as usize] < w
        });
        (from..self.terms.len())
            .map(|t| (self.term_at(t), self.terms[t].2 as usize))
            .take_while(|(term, _)| term.starts_with(w))
    }
}

/// The changed lists of one "*" list, in order: item `g` of all of them together.
#[derive(Default)]
pub struct ExtraSet {
    parts: Vec<(u32, Arc<Changed>)>,
    total: u32,
}

impl ExtraSet {
    /// Adds a list; the global index of its first item.
    pub fn push(&mut self, list: Arc<Changed>) -> Option<u32> {
        let start = self.total;
        self.total = start
            .checked_add(u32::try_from(list.len()).ok()?)
            .filter(|t| *t < EXTRA_BIT)?;
        self.parts.push((start, list));
        Some(start)
    }

    pub fn len(&self) -> usize {
        self.total as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn parts(&self) -> &[(u32, Arc<Changed>)] {
        &self.parts
    }

    pub fn searchable(&self) -> bool {
        self.parts.iter().all(|(_, l)| l.searchable())
    }

    fn locate(&self, g: u32) -> Option<(&Changed, usize)> {
        let p = self
            .parts
            .partition_point(|(start, _)| *start <= g)
            .checked_sub(1)?;
        let (start, list) = &self.parts[p];
        Some((list, (g - start) as usize))
    }

    pub fn json(&self, g: u32) -> Option<&str> {
        let (list, i) = self.locate(g)?;
        (i < list.len()).then(|| list.json(i))
    }

    pub fn id(&self, g: u32) -> Option<&str> {
        let (list, i) = self.locate(g)?;
        (i < list.len()).then(|| list.id(i))
    }

    /// The item's normalized title and year (a searchable list's).
    pub fn norm_year(&self, g: u32) -> Option<(&str, i64)> {
        let (list, i) = self.locate(g)?;
        (i < list.len() && list.searchable()).then(|| (list.norm(i), list.year(i)))
    }
}

/// An item of a list state.
#[derive(Clone)]
pub enum ItemRef {
    Snap(usize),
    Extra(Arc<Changed>, usize),
}

impl ItemRef {
    /// The item's `JSON.stringify` text.
    pub fn json(&self, cat: &CatalogFile) -> Option<String> {
        match self {
            ItemRef::Snap(k) => cat.list_item_json(*k).ok(),
            ItemRef::Extra(list, i) => Some(list.json(*i).to_string()),
        }
    }

    /// `String(item.stream_id)` (`series_id`).
    pub fn id(&self, cat: &CatalogFile) -> Option<String> {
        match self {
            ItemRef::Snap(k) => Some(
                cat.list_item_id(*k)
                    .ok()?
                    .unwrap_or_else(|| "undefined".into()),
            ),
            ItemRef::Extra(list, i) => Some(list.id(*i).to_string()),
        }
    }
}

/// What a category list is now (views.ts currentList).
#[derive(Clone)]
pub enum ListState {
    /// As the snapshot's list `c` (a rewrite that changed nothing counts).
    Snapshot(usize),
    /// Nothing: no list, an empty one, or one that is not an array.
    Empty,
    /// Written since the snapshot with other entries.
    Changed(Arc<Changed>),
}

impl ListState {
    pub fn items(&self, cat: &CatalogFile) -> Option<Vec<ItemRef>> {
        Some(match self {
            ListState::Snapshot(c) => {
                let l = cat.list_category(*c).ok()?;
                (l.start..l.end).map(ItemRef::Snap).collect()
            }
            ListState::Empty => Vec::new(),
            ListState::Changed(list) => (0..list.len())
                .map(|i| ItemRef::Extra(list.clone(), i))
                .collect(),
        })
    }
}

enum Verdict {
    Same,
    Empty,
    Changed(Arc<Changed>),
    /// Over the cap or not readable: left to Node until the change number moves.
    Refused,
}

struct Kept {
    seq: i64,
    verdict: Verdict,
}

#[derive(Default)]
struct Store {
    /// The snapshot these were compared with.
    snapshot: i64,
    kept: HashMap<String, Kept>,
    /// Bytes of the kept `Changed` lists.
    bytes: usize,
}

impl Store {
    /// Drops what the snapshot has caught up with (and lets refused lists be tried again).
    fn follow(&mut self, version: i64) {
        if self.snapshot != version {
            self.kept.clear();
            self.bytes = 0;
            self.snapshot = version;
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(Kept {
            verdict: Verdict::Changed(list),
            ..
        }) = self.kept.remove(key)
        {
            self.bytes -= list.bytes();
            self.kept
                .retain(|_, k| !matches!(k.verdict, Verdict::Refused));
        }
    }
}

/// Lists written since the snapshot, already compared with it: one verdict per list and change
/// number, so a list is read once per change.
pub struct ListChecks {
    store: Mutex<Store>,
    /// All kept lists together, in bytes.
    cap: usize,
}

impl Default for ListChecks {
    fn default() -> Self {
        ListChecks {
            store: Mutex::default(),
            cap: CAP_BYTES,
        }
    }
}

impl ListChecks {
    #[cfg(test)]
    pub fn with_cap(cap: usize) -> Self {
        ListChecks {
            cap,
            ..ListChecks::default()
        }
    }
}

/// The snapshot's list of a category.
pub fn find_list(cat: &CatalogFile, series: bool, id: &str) -> Option<Option<usize>> {
    for c in 0..cat.list_category_count() {
        let l = cat.list_category(c).ok()?;
        if l.series == series && l.id == id {
            return Some(Some(c));
        }
    }
    Some(None)
}

/// The cache entry's text; Some(None) when there is no list in it.
pub fn cached_text(conn: &Connection, key: &str) -> Option<Option<String>> {
    let value: Option<Sql> = conn
        .query_row(
            "SELECT value FROM xtream_cache WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()
        .ok()?;
    Some(match value {
        Some(Sql::Text(t)) => Some(t),
        Some(Sql::Blob(b)) => {
            let mut t = String::new();
            flate2::read::ZlibDecoder::new(&b[..])
                .read_to_string(&mut t)
                .ok()?;
            Some(t)
        }
        Some(Sql::Null) | None => None,
        _ => return None,
    })
}

/// What stands in, without Node, for a list `list_state` gives none for (over the cap): the
/// snapshot's older one until the next file, minutes later. One the snapshot lacks is read again, past
/// the cap (the "*" list made from it is kept until then); it is empty when it cannot be read.
pub fn without_node(
    conn: &Connection,
    cat: &CatalogFile,
    series: bool,
    id: &str,
) -> Option<ListState> {
    if let Some(c) = find_list(cat, series, id)? {
        return Some(ListState::Snapshot(c));
    }
    let text = cached_text(conn, &format!("{}{id}", prefix(series)))??;
    let list = Changed::parse(&text, series);
    Some(list.map_or(ListState::Empty, |l| ListState::Changed(Arc::new(l))))
}

/// What the category list `id` is now: the snapshot's, or what the cache holds. A list the
/// snapshot lacks is read from the cache (None: nothing in it). None leaves it to Node.
pub fn list_state(
    conn: &Connection,
    cat: &CatalogFile,
    series: bool,
    id: &str,
    checks: &ListChecks,
) -> Option<ListState> {
    let c = find_list(cat, series, id)?;
    let key = format!("{}{id}", prefix(series));
    let seq: Option<i64> = conn
        .query_row(
            "SELECT MAX(seq) FROM catalog_changes WHERE tbl = 'list' AND key = ?1 AND seq > ?2",
            rusqlite::params![key, cat.version],
            |r| r.get(0),
        )
        .ok()?;
    if let (Some(c), None) = (c, seq) {
        return Some(ListState::Snapshot(c));
    }
    let seq = seq.unwrap_or(0);
    let lock = || checks.store.lock().unwrap_or_else(|e| e.into_inner());
    {
        let mut store = lock();
        store.follow(cat.version);
        if let Some(kept) = store.kept.get(&key).filter(|k| k.seq == seq) {
            return match &kept.verdict {
                Verdict::Same => c.map(ListState::Snapshot),
                Verdict::Empty => Some(ListState::Empty),
                Verdict::Changed(list) => Some(ListState::Changed(list.clone())),
                Verdict::Refused => None,
            };
        }
    }
    // Read outside the lock; a write meanwhile shows as a newer change number next time.
    let verdict = match cached_text(conn, &key)? {
        // No list: nothing (Node: a null list contributes no entries).
        None => Verdict::Empty,
        Some(text) => match Changed::parse(&text, series) {
            None => Verdict::Refused,
            Some(list) => {
                let same = match c {
                    Some(c) => {
                        let l = cat.list_category(c).ok()?;
                        let mut same = l.end - l.start == list.len();
                        for i in 0..list.len() {
                            if !same {
                                break;
                            }
                            same = cat.list_item_json(l.start + i).ok()? == list.json(i);
                        }
                        same
                    }
                    None => false,
                };
                if same {
                    Verdict::Same
                } else if list.is_empty() {
                    Verdict::Empty
                } else {
                    Verdict::Changed(Arc::new(list))
                }
            }
        },
    };
    let mut store = lock();
    store.follow(cat.version);
    store.remove(&key);
    let (verdict, answer) = match verdict {
        Verdict::Changed(list) if store.bytes + list.bytes() > checks.cap => {
            (Verdict::Refused, None)
        }
        Verdict::Changed(list) => {
            store.bytes += list.bytes();
            (
                Verdict::Changed(list.clone()),
                Some(ListState::Changed(list)),
            )
        }
        Verdict::Same => (Verdict::Same, c.map(ListState::Snapshot)),
        Verdict::Empty => (Verdict::Empty, Some(ListState::Empty)),
        Verdict::Refused => (Verdict::Refused, None),
    };
    store.kept.insert(key, Kept { seq, verdict });
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_what_stringify_wrote() {
        let items = split_array(r#"[{"a":"x,]\"","b":[1,2]},{"c":{"d":3}},{}]"#).unwrap();
        assert_eq!(
            items,
            vec![r#"{"a":"x,]\"","b":[1,2]}"#, r#"{"c":{"d":3}}"#, "{}"]
        );
        assert_eq!(split_array("[]").unwrap().len(), 0);
        assert!(split_array("{}").is_none());
    }

    #[test]
    fn a_list_is_packed_and_indexed() {
        let text = r#"[{"stream_id":5,"name":"Spider-Man 2","year":"2004-05-01"},{"stream_id":"7","name":null},{"stream_id":9,"name":"Dragon","year":2018}]"#;
        let list = Changed::parse(text, false).unwrap();
        assert_eq!(list.len(), 3);
        assert!(list.searchable());
        assert_eq!((list.id(0), list.id(1), list.id(2)), ("5", "7", "9"));
        assert_eq!(list.norm(0), "spider man 2");
        assert_eq!(list.norm(1), "");
        assert_eq!((list.year(0), list.year(1), list.year(2)), (2004, 0, 2018));
        assert_eq!(list.json(1), r#"{"stream_id":"7","name":null}"#);
        let hits: Vec<(Vec<u8>, usize)> = list
            .with_prefix(b"spi")
            .map(|(t, i)| (t.to_vec(), i))
            .collect();
        assert_eq!(
            hits,
            vec![(b"spider".to_vec(), 0), (b"spiderman".to_vec(), 0)]
        );
        assert_eq!(list.with_prefix(b"man2").count(), 1);
        assert_eq!(list.with_prefix(b"manx").count(), 0);
        assert!(list.bytes() > text.len());
    }

    #[test]
    fn what_cannot_be_searched_is_still_browsable() {
        let list = Changed::parse(
            r#"[{"stream_id":1,"name":{"a":1}},{"stream_id":2,"name":"X"}]"#,
            false,
        )
        .unwrap();
        assert!(!list.searchable());
        assert_eq!((list.id(0), list.id(1)), ("1", "2"));
        // Not an object: not read at all.
        assert!(Changed::parse("[1]", false).is_none());
        assert_eq!(Changed::parse("null", false).unwrap().len(), 0);
        assert_eq!(Changed::parse(r#"{"a":1}"#, true).unwrap().len(), 0);
    }

    /// The wanted text is Node's JSON.stringify(JSON.parse(..)).
    #[test]
    fn json_written_another_way_is_read_as_javascript_reads_it() {
        let text = r#"[{"stream_id":1e5,"name":"Caf\u00e9 \/ Bar","n":-0,"big":12345678901234567890,"name":"\ud83d\ude00 Two","half":"\ud83d"}]"#;
        let list = Changed::parse(text, false).unwrap();
        assert_eq!(
            list.json(0),
            "{\"stream_id\":100000,\"name\":\"\u{1f600} Two\",\"n\":0,\"big\":12345678901234567000,\"half\":\"\\ud83d\"}"
        );
        assert_eq!((list.id(0), list.norm(0)), ("100000", "two"));
        for damaged in [r#"[{"stream_id":1"#, "[{", ""] {
            assert!(Changed::parse(damaged, false).is_none(), "{damaged}");
        }
    }
}
