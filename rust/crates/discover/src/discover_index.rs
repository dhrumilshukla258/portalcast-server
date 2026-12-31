//! The Discover index (src/content/discoverIndex.ts): facets, browse and recommend answered from
//! memory. Built from the database with Node's own SQL (same text, so SQLite gives the same row
//! order, which fixes ranks, the order of values in a facet's ties and the order languages are
//! first seen), and held packed: the ids in one string buffer with offsets, id to rank by binary
//! search over a sorted permutation (no map of ids), tag postings as one u32 array per kind with
//! offsets, type and IMDb score as bytes, language as a u16 index into a short list.
//! rust/tests/cases/discover-index.json is recorded from Node's own functions.
//!
//! Left to Node (build gives None): a stored value of an unexpected type, a database error.
//!
//! Build peak above what is kept: one (value, rank) pair list per kind (8 bytes a tag, about 3 MB
//! for 330k tags) and the representatives' group keys (about 4 MB); both are dropped before it
//! returns. Held for 95k representative titles with 330k tags: about 4 MB.

use crate::catalog_groups::strip_id;
use crate::stored_rows::{flag, number, opt_text, scan, text};
use crate::title_clean::Rules;
use rusqlite::{Connection, Row};
use std::collections::{HashMap, HashSet};

const TYPE_MOVIE: u8 = 1;
const TYPE_SERIES: u8 = 2;
/// A title without a language in `DiscoverIndex::lang`.
const NO_LANG: u16 = u16::MAX;
/// The IMDb rating filter's choices (IMDB_STEPS): "at least 9", "at least 8", ...
const IMDB_STEPS: [u8; 5] = [9, 8, 7, 6, 5];
/// A rating needs this many votes to count (the cards' rule, content/titleRatings.ts).
const MIN_VOTES: f64 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagKind {
    Genre = 0,
    Country = 1,
    Theme = 2,
    Network = 3,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Facet {
    pub value: String,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Facets {
    pub genres: Vec<Facet>,
    pub countries: Vec<Facet>,
    pub themes: Vec<Facet>,
    pub languages: Vec<Facet>,
    pub networks: Vec<Facet>,
    /// "8" -> titles rated 8+ on IMDb, for each of the steps.
    pub imdb_ratings: Vec<Facet>,
}

pub struct Browse<'a> {
    pub kind: Option<&'a str>,
    pub language: Option<&'a str>,
    pub tags: &'a [(TagKind, String)],
    pub exclude: &'a [(TagKind, String)],
    pub hidden: &'a HashSet<String>,
    pub min_imdb: Option<f64>,
    /// From 1.
    pub page: usize,
    pub page_size: usize,
}

/// Strings in one buffer.
pub(crate) struct Strings {
    pub(crate) buf: String,
    pub(crate) off: Vec<u32>,
}

impl Strings {
    pub(crate) fn new() -> Strings {
        Strings {
            buf: String::new(),
            off: vec![0],
        }
    }

    /// The new item's number.
    pub(crate) fn push(&mut self, s: &str) -> Option<u32> {
        let n = u32::try_from(self.off.len() - 1).ok()?;
        self.buf.push_str(s);
        self.off.push(u32::try_from(self.buf.len()).ok()?);
        Some(n)
    }

    pub(crate) fn len(&self) -> usize {
        self.off.len() - 1
    }

    pub(crate) fn get(&self, i: usize) -> &str {
        &self.buf[self.off[i] as usize..self.off[i + 1] as usize]
    }

    pub(crate) fn bytes(&self) -> usize {
        self.buf.capacity() + self.off.capacity() * 4
    }
}

/// Strings found by binary search over a permutation sorted by their bytes (ties: the later item
/// last, so `find` gives what a Map's last `set` leaves).
pub(crate) struct Sorted {
    pub(crate) strings: Strings,
    pub(crate) order: Vec<u32>,
}

impl Sorted {
    pub(crate) fn new() -> Sorted {
        Sorted {
            strings: Strings::new(),
            order: Vec::new(),
        }
    }

    pub(crate) fn sort(&mut self) {
        let s = &self.strings;
        let mut order: Vec<u32> = (0..s.len() as u32).collect();
        order.sort_unstable_by(|&a, &b| {
            s.get(a as usize)
                .cmp(s.get(b as usize))
                .then_with(|| a.cmp(&b))
        });
        self.order = order;
    }

    pub(crate) fn find(&self, key: &str) -> Option<u32> {
        let p = self
            .order
            .partition_point(|&i| self.strings.get(i as usize) <= key);
        let i = *self.order.get(p.checked_sub(1)?)?;
        (self.strings.get(i as usize) == key).then_some(i)
    }

    pub(crate) fn bytes(&self) -> usize {
        self.strings.bytes() + self.order.capacity() * 4
    }
}

/// Per value (in first-seen order) the ascending, duplicate-free ranks.
struct Postings {
    names: Vec<String>,
    /// names.len() + 1 offsets into `data`.
    start: Vec<u32>,
    data: Vec<u32>,
    /// Indices of `names`, sorted by name.
    by_name: Vec<u32>,
}

impl Postings {
    fn list(&self, i: usize) -> &[u32] {
        &self.data[self.start[i] as usize..self.start[i + 1] as usize]
    }

    fn get(&self, value: &str) -> Option<&[u32]> {
        let p = self
            .by_name
            .partition_point(|&i| self.names[i as usize].as_str() < value);
        let i = *self.by_name.get(p)? as usize;
        (self.names[i] == value).then(|| self.list(i))
    }

    fn bytes(&self) -> usize {
        self.names
            .iter()
            .map(|n| n.capacity() + std::mem::size_of::<String>())
            .sum::<usize>()
            + (self.start.capacity() + self.data.capacity() + self.by_name.capacity()) * 4
    }
}

/// Collects (value, rank) pairs; values numbered as first seen.
struct Collector {
    index: HashMap<String, u32>,
    names: Vec<String>,
    pairs: Vec<(u32, u32)>,
}

impl Collector {
    fn new() -> Collector {
        Collector {
            index: HashMap::new(),
            names: Vec::new(),
            pairs: Vec::new(),
        }
    }

    fn add(&mut self, value: &str, rank: u32) -> Option<()> {
        let i = match self.index.get(value) {
            Some(&i) => i,
            None => {
                let i = u32::try_from(self.names.len()).ok()?;
                self.index.insert(value.to_string(), i);
                self.names.push(value.to_string());
                i
            }
        };
        self.pairs.push((i, rank));
        Some(())
    }

    /// Ranks sorted numerically and a title tagged twice with one value counted once.
    fn finish(self) -> Option<Postings> {
        let Collector {
            names, mut pairs, ..
        } = self;
        pairs.sort_unstable();
        pairs.dedup();
        let mut start = vec![0u32; names.len() + 1];
        for &(v, _) in &pairs {
            start[v as usize + 1] += 1;
        }
        let mut sum = 0;
        for s in start.iter_mut() {
            sum += *s;
            *s = sum;
        }
        let data: Vec<u32> = pairs.iter().map(|&(_, r)| r).collect();
        let mut by_name: Vec<u32> = (0..u32::try_from(names.len()).ok()?).collect();
        by_name.sort_unstable_by(|&a, &b| names[a as usize].cmp(&names[b as usize]));
        let mut p = Postings {
            names,
            start,
            data,
            by_name,
        };
        p.names.shrink_to_fit();
        p.data.shrink_to_fit();
        Some(p)
    }
}

pub struct DiscoverIndex {
    ids: Sorted,
    /// rank -> TYPE_MOVIE | TYPE_SERIES | 0
    kind: Vec<u8>,
    /// rank -> index into `langs` (NO_LANG: none): the original language.
    lang: Vec<u16>,
    langs: Vec<String>,
    /// Language code -> ranks of titles with that audio: the original language or any copy's.
    audio: Postings,
    /// rank -> IMDb score x10 (75 = 7.5); 0 = none.
    imdb: Vec<u8>,
    /// Genre, country, theme, network (TagKind as usize).
    tags: [Postings; 4],
    /// All, movie, series.
    facets: [Facets; 3],
    category_counts: HashMap<String, u32>,
}

/// discoverIndex.ts imdbScore: 7.5 -> 75; 0 when there is none (Math.round: half up).
fn imdb_score(rating: f64) -> u8 {
    if rating > 0.0 && rating <= 10.0 {
        (rating * 10.0).round() as u8
    } else {
        0
    }
}

fn want_of(kind: Option<&str>) -> Option<u8> {
    match kind {
        Some("movie") => Some(TYPE_MOVIE),
        Some("series") => Some(TYPE_SERIES),
        _ => None,
    }
}

/// The language's index in the short list, added when new.
fn lang_index(langs: &mut Vec<String>, map: &mut HashMap<String, u16>, l: &str) -> Option<u16> {
    if let Some(&i) = map.get(l) {
        return Some(i);
    }
    let i = u16::try_from(langs.len()).ok().filter(|&i| i != NO_LANG)?;
    langs.push(l.to_string());
    map.insert(l.to_string(), i);
    Some(i)
}

/// "movie:18" -> "gu" for the active source's categories named after one language, "*:18" when
/// one id has one language over both types; and every category's title by the same keys (the
/// first type's for "*:id").
struct Categories {
    langs: HashMap<String, String>,
    titles: HashMap<String, String>,
}

fn categories(
    conn: &Connection,
    rules: &Rules,
    profile: Option<i64>,
    is_alone: bool,
) -> Option<Categories> {
    let mut langs = HashMap::new();
    let mut titles: HashMap<String, String> = HashMap::new();
    let mut any: HashMap<String, Option<String>> = HashMap::new();
    for kind in ["movie", "series"] {
        let mut each = |row: &Row| {
            let id = strip_id(text(row, 0)?, kind);
            let title = opt_text(row, 1)?.unwrap_or("");
            if id.is_empty() {
                return Some(());
            }
            titles.insert(format!("{kind}:{id}"), title.to_string());
            titles
                .entry(format!("*:{id}"))
                .or_insert_with(|| title.to_string());
            let Some(l) = rules.language_of_category(Some(title)) else {
                return Some(());
            };
            langs.insert(format!("{kind}:{id}"), l.clone());
            let same = any.get(id).is_none_or(|prev| prev.as_ref() == Some(&l));
            any.insert(id.to_string(), same.then_some(l));
            Some(())
        };
        match profile {
            Some(p) => scan(
                conn,
                is_alone,
                "SELECT id, title FROM genres WHERE type = ?1 AND profileId = ?2 ORDER BY rowid",
                rusqlite::params![kind, p],
                &mut each,
            ),
            None => scan(
                conn,
                is_alone,
                "SELECT id, title FROM genres WHERE type = ?1 ORDER BY rowid",
                rusqlite::params![kind],
                &mut each,
            ),
        }?;
    }
    for (id, l) in any {
        if let Some(l) = l {
            langs.insert(format!("*:{id}"), l);
        }
    }
    Some(Categories { langs, titles })
}

/// The facet list of one posting list for a type: values with titles of it, most first (a
/// stable sort: ties keep the order the values were first seen in).
fn facet_list(p: &Postings, want: Option<u8>, kinds: &[u8]) -> Vec<Facet> {
    let mut out: Vec<Facet> = (0..p.names.len())
        .filter_map(|i| {
            let list = p.list(i);
            let count = match want {
                None => list.len(),
                Some(w) => list.iter().filter(|&&r| kinds[r as usize] == w).count(),
            };
            (count > 0).then(|| Facet {
                value: p.names[i].clone(),
                count: count as u32,
            })
        })
        .collect();
    out.sort_by_key(|f| std::cmp::Reverse(f.count));
    out
}

/// Builds the index. `profile`: the active profile (None: none active, every profile's
/// categories count). None: leave Discover to Node, which `is_alone` says is not there.
pub fn build(
    conn: &Connection,
    rules: &Rules,
    profile: Option<i64>,
    is_alone: bool,
) -> Option<DiscoverIndex> {
    // Served from idx_content_meta_discover, pre-sorted: rank = place in newest-enriched-first.
    let mut ids = Sorted::new();
    let mut kind: Vec<u8> = Vec::new();
    let mut lang: Vec<u16> = Vec::new();
    let mut langs: Vec<String> = Vec::new();
    let mut lang_map: HashMap<String, u16> = HashMap::new();
    scan(
        conn,
        is_alone,
        "SELECT id, type, originalLanguage FROM content_meta WHERE isRepresentative = 1 ORDER BY enrichedAt DESC, id ASC",
        rusqlite::params![],
        |row| {
            // All of a row is read before any of it is kept.
            let (id, t) = (text(row, 0)?, text(row, 1)?);
            let l = match opt_text(row, 2)? {
                Some(l) if !l.is_empty() => lang_index(&mut langs, &mut lang_map, l)?,
                _ => NO_LANG,
            };
            ids.strings.push(id)?;
            kind.push(match t {
                "movie" => TYPE_MOVIE,
                "series" => TYPE_SERIES,
                _ => 0,
            });
            lang.push(l);
            Some(())
        },
    )?;
    ids.sort();
    let n = kind.len();
    let mut imdb = vec![0u8; n];
    let mut category_counts: HashMap<String, u32> = HashMap::new();
    let mut audio = Collector::new();

    // Titles TMDB has no language for take their provider category's; TMDB's own is never replaced.
    let cats = categories(conn, rules, profile, is_alone)?;
    if !cats.langs.is_empty() {
        scan(
            conn,
            is_alone,
            "SELECT id, type, portalCategoryId FROM content_meta WHERE isRepresentative = 1 AND (originalLanguage IS NULL OR originalLanguage = '') AND portalCategoryId IS NOT NULL",
            rusqlite::params![],
            |row| {
                let (id, t, c) = (text(row, 0)?, text(row, 1)?, text(row, 2)?);
                let Some(r) = ids.find(id) else {
                    return Some(());
                };
                if lang[r as usize] != NO_LANG {
                    return Some(());
                }
                let l = cats
                    .langs
                    .get(&format!("{t}:{c}"))
                    .or_else(|| cats.langs.get(&format!("*:{c}")));
                if let Some(l) = l {
                    lang[r as usize] = lang_index(&mut langs, &mut lang_map, l)?;
                }
                Some(())
            },
        )?;
    }

    // Every copy's audio counts for its title, and any copy's IMDb score (they share one rating).
    const COPIES: &str = "SELECT id, type, groupKey, name, portalCategoryId, isRepresentative, imdbRating, imdbVotes FROM content_meta WHERE groupKey IS NOT NULL";
    {
        // The representative of each "type|groupKey" (the later row wins).
        let mut reps = Sorted::new();
        let mut rep_ranks: Vec<u32> = Vec::new();
        let mut key = String::new();
        scan(conn, is_alone, COPIES, rusqlite::params![], |row| {
            if !flag(row, 5)? {
                return Some(());
            }
            let (id, t, g) = (text(row, 0)?, text(row, 1)?, text(row, 2)?);
            let Some(r) = ids.find(id) else {
                return Some(());
            };
            key.clear();
            key.push_str(t);
            key.push('|');
            key.push_str(g);
            reps.strings.push(&key)?;
            rep_ranks.push(r);
            Some(())
        })?;
        reps.sort();
        scan(conn, is_alone, COPIES, rusqlite::params![], |row| {
            let (t, g) = (text(row, 1)?, text(row, 2)?);
            let category = opt_text(row, 4)?.filter(|c| !c.is_empty() && *c != "local");
            if let Some(c) = category {
                key.clear();
                key.push_str(t);
                key.push(':');
                key.push_str(c);
                match category_counts.get_mut(key.as_str()) {
                    Some(v) => *v += 1,
                    None => {
                        category_counts.insert(key.clone(), 1);
                    }
                }
            }
            key.clear();
            key.push_str(t);
            key.push('|');
            key.push_str(g);
            let Some(item) = reps.find(&key) else {
                return Some(());
            };
            let r = rep_ranks[item as usize];
            let (rating, votes) = (number(row, 6)?, number(row, 7)?);
            if votes >= MIN_VOTES {
                imdb[r as usize] = imdb[r as usize].max(imdb_score(rating));
            }
            let Some(c) = category else {
                return Some(());
            };
            let title = cats
                .titles
                .get(&format!("{t}:{c}"))
                .or_else(|| cats.titles.get(&format!("*:{c}")))
                .map(String::as_str);
            let name = text(row, 3)?;
            let code = rules.language_code_of_name(&rules.audio_language_of(name, title));
            if let Some(code) = code {
                audio.add(&code, r)?;
            }
            Some(())
        })?;
    }
    for (r, &l) in lang.iter().enumerate() {
        if l != NO_LANG {
            audio.add(&langs[l as usize], r as u32)?;
        }
    }
    let audio = audio.finish()?;

    // Tags: genre, country, theme from their tables; network from the channel in the name.
    let mut tags: Vec<Postings> = Vec::with_capacity(4);
    for table in ["content_genres", "content_countries", "content_themes"] {
        let mut c = Collector::new();
        scan(
            conn,
            is_alone,
            &format!("SELECT contentId, value FROM {table} WHERE isRepresentative = 1"),
            rusqlite::params![],
            |row| {
                // A tag row for a title that is no longer representative has no rank.
                let Some(id) = opt_text(row, 0)? else {
                    return Some(());
                };
                let Some(r) = ids.find(id) else {
                    return Some(());
                };
                c.add(text(row, 1)?, r)
            },
        )?;
        tags.push(c.finish()?);
    }
    let mut c = Collector::new();
    scan(
        conn,
        is_alone,
        "SELECT id, name FROM content_meta WHERE isRepresentative = 1 AND (instr(name, ':') > 0 OR instr(name, '|') > 0 OR instr(name, ' - ') > 0)",
        rusqlite::params![],
        |row| {
            let name = text(row, 1)?;
            match rules.channel_of(name) {
                Some(channel) => c.add(&channel, ids.find(text(row, 0)?)?),
                None => Some(()),
            }
        },
    )?;
    tags.push(c.finish()?);
    let tags: [Postings; 4] = tags.try_into().ok()?;

    let facets = [None, Some(TYPE_MOVIE), Some(TYPE_SERIES)].map(|want| {
        let mut at_least = [0u32; IMDB_STEPS.len()];
        for (r, &score) in imdb.iter().enumerate() {
            if score == 0 || want.is_some_and(|w| kind[r] != w) {
                continue;
            }
            for (i, step) in IMDB_STEPS.iter().enumerate() {
                if score >= step * 10 {
                    at_least[i] += 1;
                }
            }
        }
        Facets {
            genres: facet_list(&tags[0], want, &kind),
            countries: facet_list(&tags[1], want, &kind),
            themes: facet_list(&tags[2], want, &kind),
            networks: facet_list(&tags[3], want, &kind),
            languages: facet_list(&audio, want, &kind),
            imdb_ratings: IMDB_STEPS
                .iter()
                .zip(at_least)
                .filter(|&(_, count)| count > 0)
                .map(|(step, count)| Facet {
                    value: step.to_string(),
                    count,
                })
                .collect(),
        }
    });

    kind.shrink_to_fit();
    lang.shrink_to_fit();
    imdb.shrink_to_fit();
    ids.strings.buf.shrink_to_fit();
    ids.strings.off.shrink_to_fit();
    Some(DiscoverIndex {
        ids,
        kind,
        lang,
        langs,
        audio,
        imdb,
        tags,
        facets,
        category_counts,
    })
}

/// First index in `list[from..]` with a value >= x.
fn lower_bound(list: &[u32], x: u32, from: usize) -> usize {
    from + list[from..].partition_point(|&v| v < x)
}

impl DiscoverIndex {
    pub fn len(&self) -> usize {
        self.kind.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The id at a rank (0 = newest enriched).
    pub fn id_at(&self, rank: usize) -> &str {
        self.ids.strings.get(rank)
    }

    fn rank_of(&self, id: &str) -> Option<u32> {
        self.ids.find(id)
    }

    fn tag(&self, kind: TagKind) -> &Postings {
        &self.tags[kind as usize]
    }

    pub fn facets(&self, kind: Option<&str>) -> &Facets {
        &self.facets[match kind {
            Some("movie") => 1,
            Some("series") => 2,
            _ => 0,
        }]
    }

    #[cfg(test)]
    fn category_counts(&self) -> &HashMap<String, u32> {
        &self.category_counts
    }

    /// Memory held, in bytes.
    pub fn bytes(&self) -> usize {
        let facets = |f: &Facets| {
            [
                &f.genres,
                &f.countries,
                &f.themes,
                &f.languages,
                &f.networks,
                &f.imdb_ratings,
            ]
            .iter()
            .flat_map(|l| l.iter())
            .map(|f| f.value.capacity() + std::mem::size_of::<Facet>())
            .sum::<usize>()
        };
        self.ids.bytes()
            + self.kind.capacity()
            + self.lang.capacity() * 2
            + self.imdb.capacity()
            + self.langs.iter().map(|l| l.capacity() + 24).sum::<usize>()
            + self.audio.bytes()
            + self.tags.iter().map(Postings::bytes).sum::<usize>()
            + self.facets.iter().map(facets).sum::<usize>()
            + self
                .category_counts
                .keys()
                .map(|k| k.capacity() + 40)
                .sum::<usize>()
    }

    /// Matching ids for one page (newest first) and the total match count.
    pub fn browse(&self, q: &Browse) -> (Vec<String>, usize) {
        let want = want_of(q.kind);
        let mut lang_list: Option<&[u32]> = None;
        if let Some(l) = q.language.filter(|l| !l.is_empty()) {
            match self.audio.get(l) {
                Some(list) if !list.is_empty() => lang_list = Some(list),
                _ => return (Vec::new(), 0),
            }
        }
        let mut hidden: Vec<u32> = q.hidden.iter().filter_map(|id| self.rank_of(id)).collect();
        hidden.sort_unstable();
        let excluded: Vec<&[u32]> = q
            .exclude
            .iter()
            .filter_map(|(k, v)| self.tag(*k).get(v))
            .filter(|l| !l.is_empty())
            .collect();
        let min = q.min_imdb.map_or(0, imdb_score);
        let keep = |r: u32| {
            want.is_none_or(|w| self.kind[r as usize] == w)
                && hidden.binary_search(&r).is_err()
                && (min == 0 || self.imdb[r as usize] >= min)
                && excluded.iter().all(|l| l.binary_search(&r).is_err())
        };

        // Page 0 is before the first page: nothing to show.
        let (start, end) = if q.page == 0 {
            (0, 0)
        } else {
            let start = (q.page - 1).saturating_mul(q.page_size);
            (start, start.saturating_add(q.page_size))
        };
        let mut out: Vec<String> = Vec::new();
        let mut total = 0usize;
        let mut take = |r: u32| {
            if total >= start && total < end {
                out.push(self.id_at(r as usize).to_string());
            }
            total += 1;
        };

        if q.tags.is_empty() {
            if let Some(list) = lang_list {
                for &r in list {
                    if keep(r) {
                        take(r);
                    }
                }
            } else {
                let n = self.len();
                if want.is_none() && hidden.is_empty() && excluded.is_empty() && min == 0 {
                    // The unfiltered feed: the count is arithmetic, the page a slice.
                    let to = end.min(n);
                    let ids = (start..to).map(|r| self.id_at(r).to_string()).collect();
                    return (ids, n);
                }
                for r in 0..n as u32 {
                    if keep(r) {
                        take(r);
                    }
                }
            }
            return (out, total);
        }

        let mut lists: Vec<&[u32]> = Vec::with_capacity(q.tags.len() + 1);
        for (k, v) in q.tags {
            match self.tag(*k).get(v) {
                Some(list) if !list.is_empty() => lists.push(list),
                _ => return (Vec::new(), 0),
            }
        }
        lists.extend(lang_list);
        lists.sort_by_key(|l| l.len());
        let (base, rest) = (lists[0], &lists[1..]);
        let mut cursors = vec![0usize; rest.len()];
        'next: for &r in base {
            for (list, cursor) in rest.iter().zip(cursors.iter_mut()) {
                *cursor = lower_bound(list, r, *cursor);
                match list.get(*cursor) {
                    // This list is exhausted: no later rank can match.
                    None => break 'next,
                    Some(&v) if v != r => continue 'next,
                    Some(_) => {}
                }
            }
            if keep(r) {
                take(r);
            }
        }
        (out, total)
    }

    /// Representative titles ranked by how many of `genres` they carry (ties: newest first),
    /// of this type and original language, without `exclude`.
    pub fn recommend(
        &self,
        genres: &[String],
        languages: &[String],
        kind: Option<&str>,
        exclude: &HashSet<String>,
        limit: usize,
    ) -> Vec<String> {
        let want = want_of(kind);
        let mut lang_ok: Option<Vec<u16>> = None;
        if !languages.is_empty() {
            let ok: Vec<u16> = languages
                .iter()
                .filter_map(|l| self.langs.iter().position(|x| x == l))
                .map(|i| i as u16)
                .collect();
            if ok.is_empty() {
                return Vec::new();
            }
            lang_ok = Some(ok);
        }
        // A byte counter per rank, as Node's Uint8Array: it wraps at 256.
        let mut overlap = vec![0u8; self.len()];
        let mut touched: Vec<u32> = Vec::new();
        for g in genres {
            let Some(list) = self.tag(TagKind::Genre).get(g) else {
                continue;
            };
            for &r in list {
                let slot = &mut overlap[r as usize];
                if *slot == 0 {
                    touched.push(r);
                }
                *slot = slot.wrapping_add(1);
            }
        }
        // Bucket by overlap count, ranks ascending inside each bucket (= newest first).
        touched.sort_unstable();
        let mut buckets: Vec<Vec<u32>> = Vec::new();
        for r in touched {
            let i = r as usize;
            if want.is_some_and(|w| self.kind[i] != w)
                || lang_ok
                    .as_ref()
                    .is_some_and(|ok| !ok.contains(&self.lang[i]))
                || exclude.contains(self.id_at(i))
            {
                continue;
            }
            let c = overlap[i] as usize;
            if buckets.len() <= c {
                buckets.resize_with(c + 1, Vec::new);
            }
            buckets[c].push(r);
        }
        let mut out: Vec<String> = Vec::new();
        for bucket in buckets.iter().skip(1).rev() {
            for &r in bucket {
                if out.len() >= limit {
                    return out;
                }
                out.push(self.id_at(r as usize).to_string());
            }
        }
        out
    }
}

impl crate::similar::Ranks for DiscoverIndex {
    fn count(&self) -> usize {
        self.len()
    }

    fn rank_of(&self, id: &str) -> Option<u32> {
        self.ids.find(id)
    }

    fn id_at(&self, rank: u32) -> String {
        DiscoverIndex::id_at(self, rank as usize).to_string()
    }

    fn kind_at(&self, rank: u32) -> u8 {
        self.kind[rank as usize]
    }

    fn language_at(&self, rank: u32) -> Option<&str> {
        self.langs
            .get(usize::from(self.lang[rank as usize]))
            .map(String::as_str)
    }

    fn genre_ranks(&self, genre: &str) -> &[u32] {
        self.tag(TagKind::Genre).get(genre).unwrap_or(&[])
    }

    fn genres(&self) -> Vec<&str> {
        let genres = self.tag(TagKind::Genre);
        genres.names.iter().map(String::as_str).collect()
    }
}

/// What Home reads of the index (content/home.ts: `idx.type`, `idx.lang`, `idx.langs`, `genresAt`).
impl DiscoverIndex {
    /// The type code at a rank: 1 movie, 2 series, 0 other.
    pub fn type_at(&self, rank: u32) -> u8 {
        self.kind[rank as usize]
    }

    /// The index into `lang_name` of the title's original language; None when it has none.
    pub fn lang_at(&self, rank: u32) -> Option<u16> {
        Some(self.lang[rank as usize]).filter(|&l| l != NO_LANG)
    }

    /// A language of `lang_at`.
    pub fn lang_name(&self, lang: u16) -> &str {
        self.langs.get(usize::from(lang)).map_or("", String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use serde_json::Value;

    fn kind_of(name: &str) -> TagKind {
        match name {
            "genre" => TagKind::Genre,
            "country" => TagKind::Country,
            "theme" => TagKind::Theme,
            "network" => TagKind::Network,
            other => panic!("kind {other}"),
        }
    }

    fn pairs(v: &Value) -> Vec<(TagKind, String)> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    kind_of(p[0].as_str().unwrap()),
                    p[1].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    }

    fn facet_list_of(v: &Value) -> Vec<Facet> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|f| Facet {
                value: f["value"].as_str().unwrap().to_string(),
                count: f["count"].as_u64().unwrap() as u32,
            })
            .collect()
    }

    /// Without Node, a damaged row costs that title and no other.
    #[test]
    fn without_node_only_the_odd_row_is_left_out() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        conn.execute_batch(
            "INSERT INTO content_meta (id, type, name, originalLanguage, groupKey, isRepresentative, imdbRating, imdbVotes, createdAt, updatedAt) VALUES
                 ('movie_1', 'movie', 'Glass Orchard', 'en', 'movie:a', 1, 7.5, 90000, '2026-01-01 00:00:00.000 +00:00', ''),
                 ('movie_2', 'movie', 'Paper Harbour', X'FF', 'movie:b', 1, 8.5, 90000, '2026-01-01 00:00:00.000 +00:00', ''),
                 ('movie_3', NULL, 'Tin Meadow', 'en', 'movie:c', 1, 8.5, 90000, '2026-01-01 00:00:00.000 +00:00', ''),
                 ('movie_4', 'movie', 'Salt Lantern', 'ta', 'movie:d', 1, 8.5, 'many', '2026-01-01 00:00:00.000 +00:00', '')",
        )
        .unwrap();
        let rules = Rules::new(None);
        assert!(build(&conn, &rules, Some(1), false).is_none());
        let index = build(&conn, &rules, Some(1), true).expect("built");
        assert_eq!(index.len(), 2);
        let first = index.ids.find("movie_1").unwrap() as usize;
        let last = index.ids.find("movie_4").unwrap() as usize;
        assert_eq!((index.imdb[first], index.imdb[last]), (75, 0));
        assert_eq!(index.langs[index.lang[last] as usize], "ta");
        let facts = crate::home_facts::Facts::build(&conn, &index, true).expect("facts");
        assert_eq!(facts.len(), 2);
        assert!(crate::home_facts::Facts::build(&conn, &index, false).is_none());
    }

    /// One name with a letter whose case JavaScript folds another way is a title like the others.
    #[test]
    fn a_title_with_a_rare_letter_does_not_stop_the_index() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        conn.execute_batch(
            "INSERT INTO genres (id, title, type, profileId, createdAt, updatedAt) VALUES
                 ('movie_10', 'Mu\u{17f}ik | HINDI', 'movie', 1, '', '');
             INSERT INTO content_meta (id, type, name, groupKey, portalCategoryId, isRepresentative, createdAt, updatedAt) VALUES
                 ('movie_1', 'movie', 'A Plus : \u{212a}ing Harbour - Tamil', 'movie:a', '11', 1, '', ''),
                 ('movie_2', 'movie', 'Mi\u{17f}sion', 'movie:b', '10', 1, '', ''),
                 ('movie_3', 'movie', 'Glass Orchard', 'movie:c', NULL, 1, '', '')",
        )
        .unwrap();
        let index = build(&conn, &Rules::new(None), Some(1), false).expect("built");
        assert_eq!(index.len(), 3);
        assert_eq!(index.facets(None).networks.len(), 1);
    }

    #[test]
    fn answers_match_nodes_index() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("discover-index.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        // The recorded tag tables hold duplicate rows, which the live tables can hold too.
        for table in ["genres", "countries", "themes"] {
            conn.execute_batch(&format!("DROP INDEX `idx_content_{table}_value_contentId`"))
                .unwrap();
        }
        fill(&conn, &data["tables"]);
        let rules = Rules::new(None);
        let idx = build(&conn, &rules, data["profile"].as_i64(), false).expect("built");

        let ids = strings(&data["ids"]);
        assert_eq!(idx.len(), ids.len());
        for (r, id) in ids.iter().enumerate() {
            assert_eq!(idx.id_at(r), id, "rank {r}");
            assert_eq!(idx.rank_of(id), Some(r as u32), "{id}");
        }
        assert_eq!(idx.rank_of("movie_nope"), None);
        assert!(idx.bytes() > 0);

        for (name, kind) in [
            ("all", None),
            ("movie", Some("movie")),
            ("series", Some("series")),
        ] {
            let want = &data["facets"][name];
            let got = idx.facets(kind);
            assert_eq!(got.genres, facet_list_of(&want["genres"]), "{name} genres");
            assert_eq!(
                got.countries,
                facet_list_of(&want["countries"]),
                "{name} countries"
            );
            assert_eq!(got.themes, facet_list_of(&want["themes"]), "{name} themes");
            assert_eq!(
                got.networks,
                facet_list_of(&want["networks"]),
                "{name} networks"
            );
            assert_eq!(
                got.languages,
                facet_list_of(&want["languages"]),
                "{name} languages"
            );
            assert_eq!(
                got.imdb_ratings,
                facet_list_of(&want["imdbRatings"]),
                "{name} imdb"
            );
        }
        assert_eq!(idx.facets(Some("bogus")), idx.facets(None));

        let counts = data["categoryCounts"].as_array().unwrap();
        assert_eq!(idx.category_counts().len(), counts.len());
        for e in counts {
            assert_eq!(
                idx.category_counts().get(e[0].as_str().unwrap()).copied(),
                e[1].as_u64().map(|n| n as u32),
                "{}",
                e[0]
            );
        }

        let mut browsed = 0;
        for case in data["browse"].as_array().unwrap() {
            let q = &case["query"];
            let tags = pairs(&q["tags"]);
            let exclude = pairs(&q["exclude"]);
            let hidden: HashSet<String> = strings(&q["hidden"]).into_iter().collect();
            let browse = Browse {
                kind: q["type"].as_str(),
                language: q["language"].as_str(),
                tags: &tags,
                exclude: &exclude,
                hidden: &hidden,
                min_imdb: q["minImdb"].as_f64(),
                page: q["page"].as_u64().unwrap() as usize,
                page_size: q["pageSize"].as_u64().unwrap() as usize,
            };
            let (got, total) = idx.browse(&browse);
            let name = case["name"].as_str().unwrap();
            assert_eq!(got, strings(&case["ids"]), "{name}");
            assert_eq!(total as u64, case["total"].as_u64().unwrap(), "{name}");
            browsed += 1;
        }
        assert!(browsed >= 40, "{browsed} browse queries");

        let mut recommended = 0;
        for case in data["recommend"].as_array().unwrap() {
            let exclude: HashSet<String> = strings(&case["exclude"]).into_iter().collect();
            let got = idx.recommend(
                &strings(&case["genres"]),
                &strings(&case["languages"]),
                case["type"].as_str(),
                &exclude,
                case["limit"].as_u64().unwrap() as usize,
            );
            let name = case["name"].as_str().unwrap();
            assert_eq!(got, strings(&case["ids"]), "{name}");
            recommended += 1;
        }
        assert!(recommended >= 10, "{recommended} recommend queries");
    }
}
