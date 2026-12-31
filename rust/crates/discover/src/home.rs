//! GET /api/v2/home: the rows of one viewer, as content/home.ts `buildHomeRows` builds them, read
//! from the database, Discover's index, the facts (home_facts.rs), the online lists Node sent
//! (home_facts.rs `Online`) and the choosing parts (home_themes.rs). `body` writes the answer the
//! route sends from the cards the caller made. rust/tests/cases/home.json is recorded from
//! Node's own `buildHomeRows` on a fixed clock.
//!
//! Rows are made in Node's order, which decides which row keeps a title ("a title is in one row
//! only"): because (up to 3), picks, person, popular, episodes, new, trending, themes, charts;
//! they are shown in another order (see `order`).
//!
//! Always fresh: Node's "previous rows while new ones are built" is not copied.
//!
//! Left to Node (None):
//!   - a source of the online lists missing or past its TTL (trending 6 h, Netflix 24 h, TMDB
//!     lists and on-air 12 h, a viewer's country not fetched yet): Node answers and fetches it.
//!     `make` names the countries instead (`Made::Wanted`), for Node to fetch the lists without
//!     building a Home (`POST /__front/home-wanted`, infra/homeOnline.ts);
//!   - a stored value of an unexpected type, a progress row with a meta or time this does not
//!     read as Node does (viewer.rs), a user_progress time not in Sequelize's form;
//!   - a language row whose name is not in the table, a default chart country with letters
//!     beyond ASCII (home_themes.rs);
//!   - the vote-based trending chart's odd cases (home_facts.rs `vote_charts`), only asked for
//!     when TMDB gives no trending;
//!   - facts that do not cover the index (built from another catalog).
//!
//! Node reads the clock at several instants in one build; this takes `now_ms` once (the same
//! to the millisecond when the build is quick). The vote-based chart's window is Node's at the
//! time its cache was filled; here it is `now_ms`.

use crate::discover_index::DiscoverIndex;
use crate::home_facts::{
    ChartList, Facts, Kind, Named, Online, Trending, just_added, new_episodes, trending_ranks,
    vote_charts,
};
use crate::home_themes::{
    ThemeArgs, charts_for, daily_themes, day_number, shuffled, viewer_countries, year_of,
};
use crate::similar::{
    KeyPerson, Ranks, Scores, genres_at, hidden_keys, key_people, ranks_of_person, similar_scores,
};
use crate::viewer::{ProgressRow, not_interested, others_since, recent_progress};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// A row with fewer titles is left out (home.ts MIN_ROW); a chart from outside overlaps a
/// catalog only partly (MIN_CHART).
const MIN_ROW: usize = 6;
const MIN_CHART: usize = 4;
const ROW_SIZE: usize = 40;
const SIMILAR: usize = 30;
const HALF_LIFE_DAYS: f64 = 30.0;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Debug, PartialEq)]
pub struct HomeRow {
    pub key: String,
    pub kind: &'static str,
    pub title: String,
    pub ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HomeRows {
    pub rows: Vec<HomeRow>,
    pub genre_order: Vec<String>,
    /// Every title a chart gives by name was looked up. Else those are left out, and the rows are not to
    /// be kept.
    pub is_whole: bool,
}

// ── Math.pow(0.5, x) ────────────────────────────────────────────────────────────────────
//
// V8 answers Math.pow with the platform's pow, which is correctly rounded for 0.5^x in all but
// the rarest cases; a libm that differs in the last bit would move a recency weight by one ulp.
// So this is computed here, in double-double arithmetic, and rounded once: 2^y = 2^k * e^(f ln 2)
// with k the nearest integer to y and |f| <= 1/2.

type Dd = (f64, f64);

fn two_sum(a: f64, b: f64) -> Dd {
    let s = a + b;
    let bb = s - a;
    (s, (a - (s - bb)) + (b - bb))
}

fn fast_two_sum(a: f64, b: f64) -> Dd {
    let s = a + b;
    (s, b - (s - a))
}

fn two_prod(a: f64, b: f64) -> Dd {
    let p = a * b;
    (p, a.mul_add(b, -p))
}

fn dd_add(a: Dd, b: Dd) -> Dd {
    let (s, e) = two_sum(a.0, b.0);
    fast_two_sum(s, e + a.1 + b.1)
}

fn dd_mul(a: Dd, b: Dd) -> Dd {
    let (p, e) = two_prod(a.0, b.0);
    fast_two_sum(p, e + a.0 * b.1 + a.1 * b.0)
}

fn dd_div_small(a: Dd, n: f64) -> Dd {
    let q1 = a.0 / n;
    let (p, e) = two_prod(q1, n);
    let r = ((a.0 - p) - e) + a.1;
    fast_two_sum(q1, r / n)
}

/// ln 2 as the sum of two doubles.
const LN2: Dd = (std::f64::consts::LN_2, 2.319_046_813_846_299_6e-17);

/// `Math.pow(0.5, x)`.
pub fn pow_half(x: f64) -> f64 {
    let y = -x;
    let k = y.round();
    if !y.is_finite() || k.abs() > 1000.0 {
        return 0.5f64.powf(x);
    }
    let f = y - k;
    let z = dd_mul((f, 0.0), LN2);
    // e^z = 1 + z/1 (1 + z/2 (1 + z/3 (...))), |z| <= 0.347: 26 terms are far below 1e-32.
    let mut acc: Dd = (1.0, 0.0);
    for n in (1..=26).rev() {
        acc = dd_add((1.0, 0.0), dd_div_small(dd_mul(z, acc), f64::from(n)));
    }
    let scale = f64::from_bits(((k as i64 + 1023) as u64) << 52);
    acc.0 * scale
}

/// home.ts `recency`: a title watched 30 days ago counts half as much as one watched now.
fn recency(updated_ms: i64, now_ms: u64) -> f64 {
    pow_half((now_ms as f64 - updated_ms as f64) / (HALF_LIFE_DAYS * DAY_MS as f64))
}

// ── a title and its versions ────────────────────────────────────────────────────────────

/// catalog/cards.ts titleWithGroup, as home.ts uses it: the title, then the other copies of its
/// group in stored order.
struct Group {
    series: bool,
    /// `row.trimmedName || row.name`.
    title: Option<String>,
    row_id: String,
    /// people.ts titleKeyOf.
    key: String,
    members: Vec<String>,
}

fn opt_text(row: &Row<'_>, i: usize) -> Option<Option<String>> {
    match row.get_ref(i).ok()? {
        ValueRef::Null => Some(None),
        ValueRef::Text(t) => Some(Some(std::str::from_utf8(t).ok()?.to_string())),
        _ => None,
    }
}

fn load_group(conn: &Connection, id: &str) -> Option<Option<Group>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT id, type, tmdbId, groupKey, trimmedName, name FROM content_meta WHERE id = ?1",
        )
        .ok()?;
    let mut rows = statement.query([id]).ok()?;
    let Some(row) = rows.next().ok()? else {
        return Some(None);
    };
    let row_id = opt_text(row, 0)??;
    let series = opt_text(row, 1)?.as_deref() == Some("series");
    let key = match row.get_ref(2).ok()? {
        ValueRef::Null | ValueRef::Integer(0) => row_id.clone(),
        ValueRef::Integer(n) => format!("{}:{n}", if series { "series" } else { "movie" }),
        _ => return None,
    };
    let group = opt_text(row, 3)?.filter(|g| !g.is_empty());
    let trimmed = opt_text(row, 4)?;
    let name = opt_text(row, 5)?;
    let title = match trimmed {
        Some(t) if !t.is_empty() => Some(t),
        _ => name,
    };
    let mut members = vec![row_id.clone()];
    if let Some(group) = group {
        let mut statement = conn
            .prepare_cached("SELECT id FROM content_meta WHERE groupKey = ?1")
            .ok()?;
        let mut rows = statement.query([group]).ok()?;
        while let Some(row) = rows.next().ok()? {
            let other = opt_text(row, 0)??;
            if other != row_id {
                members.push(other);
            }
        }
    }
    Some(Some(Group {
        series,
        title,
        row_id,
        key,
        members,
    }))
}

#[derive(Default)]
struct Groups {
    memo: HashMap<String, Option<Rc<Group>>>,
}

impl Groups {
    fn get(&mut self, conn: &Connection, id: &str) -> Option<Option<Rc<Group>>> {
        if let Some(found) = self.memo.get(id) {
            return Some(found.clone());
        }
        let found = load_group(conn, id)?.map(Rc::new);
        self.memo.insert(id.to_string(), found.clone());
        Some(found)
    }
}

/// A watched title, resolved to the card the catalog shows for it.
struct Watched {
    rep: String,
    rank: u32,
    series: bool,
    title: Option<String>,
    weight: f64,
    group_ranks: Vec<u32>,
    group: Rc<Group>,
    at: f64,
}

/// The viewer's watched titles (newest first), each as its representative.
fn watched_titles(
    conn: &Connection,
    idx: &DiscoverIndex,
    groups: &mut Groups,
    rows: &[ProgressRow],
    now_ms: u64,
) -> Option<Vec<Watched>> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for r in rows {
        if !r.is_watched()? {
            continue;
        }
        for id in r.content_ids()? {
            let Some(found) = groups.get(conn, &id)? else {
                continue;
            };
            let Some(rep) = found.members.iter().find(|m| idx.rank_of(m).is_some()) else {
                break;
            };
            if seen.contains(rep) {
                break;
            }
            seen.insert(rep.clone());
            let series = match r.kind()? {
                Some(kind) => kind == "series",
                None => found.series,
            };
            out.push(Watched {
                rep: rep.clone(),
                rank: idx.rank_of(rep)?,
                series,
                title: found.title.clone(),
                weight: (if r.completed { 1.0 } else { 0.6 }) * recency(r.updated_ms, now_ms),
                group_ranks: found
                    .members
                    .iter()
                    .filter_map(|m| idx.rank_of(m))
                    .collect(),
                group: found.clone(),
                at: r.updated_ms as f64,
            });
            break;
        }
    }
    Some(out)
}

// ── the build ───────────────────────────────────────────────────────────────────────────

/// A map in insertion order (a JavaScript Map's iteration).
struct Weights<K> {
    keys: Vec<K>,
    values: Vec<f64>,
    index: HashMap<K, usize>,
}

impl<K: Clone + Eq + std::hash::Hash> Weights<K> {
    fn new() -> Weights<K> {
        Weights {
            keys: Vec::new(),
            values: Vec::new(),
            index: HashMap::new(),
        }
    }

    fn add(&mut self, key: &K, v: f64) {
        match self.index.get(key) {
            Some(&i) => self.values[i] += v,
            None => {
                self.index.insert(key.clone(), self.keys.len());
                self.keys.push(key.clone());
                self.values.push(v);
            }
        }
    }

    fn get(&self, key: &K) -> Option<f64> {
        self.index.get(key).map(|&i| self.values[i])
    }

    /// (key, weight) by weight descending, ties in insertion order.
    fn sorted(&self) -> Vec<(K, f64)> {
        let mut out: Vec<(K, f64)> = self
            .keys
            .iter()
            .cloned()
            .zip(self.values.iter().copied())
            .collect();
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        out
    }
}

struct PersonWeight {
    id: i64,
    name: String,
    w: f64,
    count: u32,
}

/// Which rows the viewer sees, and in what order, after `rows` were made (home.ts: `ordered`).
fn order(
    all: bool,
    episodes: Option<HomeRow>,
    rows: Vec<HomeRow>,
    new: Option<HomeRow>,
    trend: Vec<HomeRow>,
    charts: Vec<HomeRow>,
    themes: Vec<HomeRow>,
) -> Vec<HomeRow> {
    let by_kind =
        |k: &str| -> Vec<HomeRow> { rows.iter().filter(|r| r.kind == k).cloned().collect() };
    let (because, picks, person, popular) = (
        by_kind("because"),
        by_kind("picks"),
        by_kind("person"),
        by_kind("popular"),
    );
    let mut charts = charts.into_iter();
    let mut themes = themes.into_iter();
    let (c1, c2) = (charts.next(), charts.next());
    let (t1, t2, t3, t4) = (themes.next(), themes.next(), themes.next(), themes.next());
    let mut out: Vec<Option<HomeRow>> = Vec::new();
    let mut put = |rows: Vec<HomeRow>| out.extend(rows.into_iter().map(Some));
    if all {
        put(episodes.into_iter().collect());
        put(because);
        put(picks);
        put(new.into_iter().collect());
        put(trend);
        put(c1.into_iter().collect());
        put(t1.into_iter().collect());
        put(person);
        put(t2.into_iter().collect());
        put(c2.into_iter().collect());
        put(popular);
        put(t3.into_iter().collect());
        put(t4.into_iter().collect());
    } else {
        put(episodes.into_iter().collect());
        put(trend);
        put(c1.into_iter().collect());
        put(new.into_iter().collect());
        put(t1.into_iter().collect());
        put(because);
        put(picks);
        put(t2.into_iter().collect());
        put(c2.into_iter().collect());
        put(person);
        put(t3.into_iter().collect());
        put(popular);
        put(t4.into_iter().collect());
    }
    out.into_iter().flatten().collect()
}

/// What `make` gives.
#[derive(Debug, PartialEq)]
pub enum Made {
    Rows(HomeRows),
    /// A list is missing or past its TTL: the viewer's countries, to ask Node for.
    Wanted(Vec<String>),
}

/// `make` for a caller that asks Node for nothing: a missing list is None too.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn build(
    conn: &Connection,
    idx: &DiscoverIndex,
    facts: &Facts,
    online: &Online,
    user: i64,
    profile: i64,
    kind: Option<&str>,
    now_ms: u64,
) -> Option<HomeRows> {
    let known = Named::build(conn, idx, facts, online);
    let known = known.as_ref();
    match make(conn, idx, facts, known, online, user, profile, kind, now_ms)? {
        Made::Rows(rows) => Some(rows),
        Made::Wanted(_) => None,
    }
}

/// content/home.ts `buildHomeRows`. `kind`: "movie" or "series", anything else is all. None:
/// left to Node (see the top of this file). `known`: the lists' names, looked up in the background; here
/// nothing reads all titles.
#[allow(clippy::too_many_arguments)]
pub fn make(
    conn: &Connection,
    idx: &DiscoverIndex,
    facts: &Facts,
    known: Option<&Named>,
    online: &Online,
    user: i64,
    profile: i64,
    kind: Option<&str>,
    now_ms: u64,
) -> Option<Made> {
    if facts.len() != idx.len() {
        return None;
    }
    let now = now_ms as f64;
    let want_kind = match kind {
        Some("movie") => Some(Kind::Movie),
        Some("series") => Some(Kind::Series),
        _ => None,
    };
    let type_name = match want_kind {
        None => "all",
        Some(Kind::Movie) => "movie",
        Some(Kind::Series) => "series",
    };
    let want: u8 = match want_kind {
        None => 0,
        Some(Kind::Movie) => 1,
        Some(Kind::Series) => 2,
    };
    let hidden = hidden_keys(conn)?;
    // The viewer's "Not interested" titles are out too.
    let mine: HashSet<String> = not_interested(conn, user)?.into_iter().collect();
    let progress = recent_progress(conn, user, profile, 200)?;
    let mut groups = Groups::default();
    let watched: Vec<Watched> = watched_titles(conn, idx, &mut groups, &progress, now_ms)?
        .into_iter()
        .filter(|w| want_kind.is_none() || w.series == (want_kind == Some(Kind::Series)))
        .collect();
    let n = idx.len();
    // Every version of anything watched is out, so is anything hidden.
    let excluded: HashSet<u32> = watched
        .iter()
        .flat_map(|w| w.group_ranks.iter().copied())
        .collect();
    let id_of = |r: u32| idx.id_at(r as usize);
    let type_ok = |r: u32| want == 0 || idx.type_at(r) == want;
    let ok = |r: u32| {
        type_ok(r)
            && !excluded.contains(&r)
            && !hidden.contains(id_of(r))
            && !mine.contains(id_of(r))
    };
    // A title is in one row only: Home never shows the same card twice.
    let mut used: HashSet<u32> = HashSet::new();
    fn take(used: &HashSet<u32>, ranks: Vec<u32>) -> Vec<u32> {
        ranks
            .into_iter()
            .filter(|r| !used.contains(r))
            .take(ROW_SIZE)
            .collect()
    }
    let commit = |used: &mut HashSet<u32>, ranks: &[u32]| -> Vec<String> {
        used.extend(ranks.iter().copied());
        ranks.iter().map(|&r| id_of(r).to_string()).collect()
    };
    let mut rows: Vec<HomeRow> = Vec::new();

    // Taste weights.
    let mut genre_w: Weights<String> = Weights::new();
    let mut lang_w: Weights<u16> = Weights::new();
    let mut persons: Vec<PersonWeight> = Vec::new();
    let mut person_at: HashMap<i64, usize> = HashMap::new();
    let mut people_of: HashMap<String, Vec<KeyPerson>> = HashMap::new();
    for w in &watched {
        for g in genres_at(idx, w.rank) {
            genre_w.add(&g, w.weight);
        }
        if let Some(l) = idx.lang_at(w.rank) {
            lang_w.add(&l, w.weight);
        }
        let people = key_people(conn, &[&w.group.row_id, &w.group.key])?;
        for p in &people {
            let i = *person_at.entry(p.id).or_insert_with(|| {
                persons.push(PersonWeight {
                    id: p.id,
                    name: p.name.clone(),
                    w: 0.0,
                    count: 0,
                });
                persons.len() - 1
            });
            persons[i].w += w.weight * (f64::from(p.lead) / 5.0);
            persons[i].count += 1;
        }
        people_of.insert(w.rep.clone(), people);
    }
    let genre_order: Vec<String> = genre_w.sorted().into_iter().map(|(g, _)| g).collect();

    // Because you watched X: the 3 most recent watched titles, each its most similar titles.
    for w in watched.iter().take(3) {
        let r0 = w.rank;
        let people = people_of.get(&w.rep).map(Vec::as_slice).unwrap_or(&[]);
        let sc = similar_scores(conn, idx, r0, people, |r| genres_at(idx, r))?;
        let same_type = |r: u32| idx.type_at(r) == idx.type_at(r0);
        let ranks = take(
            &used,
            sc.top(SIMILAR * 2, |r| {
                ok(r) && same_type(r) && sc.s[r as usize] >= 6.0
            }),
        );
        if ranks.len() >= MIN_ROW {
            let title = w.title.as_deref().unwrap_or("null");
            let ids = commit(&mut used, &ranks[..ranks.len().min(SIMILAR)]);
            rows.push(HomeRow {
                key: format!("because:{}", w.rep),
                kind: "because",
                title: format!("Because you watched {title}"),
                ids,
            });
        }
    }

    // Charts keep watched titles (a chart); hidden and Not interested ones go.
    let chart_ok = |r: u32| type_ok(r) && !hidden.contains(id_of(r)) && !mine.contains(id_of(r));
    let lang_weights: Vec<(String, f64)> = lang_w
        .keys
        .iter()
        .zip(&lang_w.values)
        .map(|(&l, &w)| (idx.lang_name(l).to_string(), w))
        .collect();
    let countries = viewer_countries(&online.chart_country, &lang_weights)?;
    // Online data, used by Top picks below and by the chart rows after.
    if !online.covers(&countries, now) {
        return Some(Made::Wanted(countries));
    }
    let trending: Option<&Trending> = online.trending(now)?;
    let country_charts: Vec<ChartList> = charts_for(online, &countries, now_ms)?;
    let mut is_whole = true;
    let resolved: Vec<Vec<u32>> = country_charts
        .iter()
        .map(|c| {
            let mut out: Vec<u32> = Vec::new();
            let mut seen: HashSet<u32> = HashSet::new();
            let mut add = |r: Option<u32>| {
                if let Some(r) = r
                    && !seen.contains(&r)
                    && chart_ok(r)
                {
                    seen.insert(r);
                    out.push(r);
                }
            };
            for (kind, id) in &c.tmdb {
                add(facts.rank_of_tmdb(*kind, *id));
            }
            // Charts that list titles by name (Netflix's Top 10).
            for (kind, name) in &c.names {
                let rank = known.and_then(|known| known.rank(idx, *kind, name));
                is_whole &= rank.is_some();
                add(rank.flatten());
            }
            out
        })
        .collect();
    // Popular right now, 0..1 per title (1 = the top of a list).
    let mut popularity: HashMap<u32, f64> = HashMap::new();
    let mut add_popular = |ranks: &[u32]| {
        for (i, &r) in ranks.iter().enumerate() {
            let v = 1.0 - i as f64 / ranks.len() as f64;
            if v > popularity.get(&r).copied().unwrap_or(0.0) {
                popularity.insert(r, v);
            }
        }
    };
    if let Some(t) = trending {
        add_popular(&trending_ranks(facts, t, want_kind, chart_ok));
    }
    for ranks in &resolved {
        add_popular(ranks);
    }

    if !watched.is_empty() {
        // Top picks: genre weights over each genre's titles, language and people on top, then
        // what is popular right now (up to +40 % of the best score, only where it already scores).
        let mut sc = Scores::new(n);
        for (g, gw) in genre_w.keys.iter().zip(&genre_w.values) {
            for &r in idx.genre_ranks(g) {
                sc.add(r, *gw);
            }
        }
        for i in 0..sc.touched.len() {
            let r = sc.touched[i];
            if let Some(l) = idx.lang_at(r)
                && let Some(lw) = lang_w.get(&l)
                && lw != 0.0
            {
                sc.s[r as usize] += lw * 1.5;
            }
        }
        let mut top_people: Vec<usize> = (0..persons.len()).collect();
        top_people.sort_by(|&a, &b| {
            persons[b]
                .w
                .partial_cmp(&persons[a].w)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        top_people.truncate(10);
        for &i in &top_people {
            for r in ranks_of_person(conn, idx, persons[i].id)? {
                sc.add(r, persons[i].w * 2.0);
            }
        }
        if !popularity.is_empty() {
            let mut best = 0.0f64;
            for &r in &sc.touched {
                if sc.s[r as usize] > best {
                    best = sc.s[r as usize];
                }
            }
            for (&r, &p) in &popularity {
                if sc.s[r as usize] > 0.0 {
                    sc.s[r as usize] += best * 0.4 * p;
                }
            }
        }
        let ranks = take(&used, sc.top(ROW_SIZE * 2, ok));
        if ranks.len() >= MIN_ROW {
            let ids = commit(&mut used, &ranks);
            rows.push(HomeRow {
                key: "picks".to_string(),
                kind: "picks",
                title: "Top picks for you".to_string(),
                ids,
            });
        }

        // More with <person>: watched in two titles or more, the most weight.
        let mut fav: Option<usize> = None;
        for (i, p) in persons.iter().enumerate() {
            if p.count >= 2 && fav.is_none_or(|f| p.w > persons[f].w) {
                fav = Some(i);
            }
        }
        if let Some(f) = fav {
            let mut of_person: Vec<u32> = ranks_of_person(conn, idx, persons[f].id)?
                .into_iter()
                .filter(|&r| ok(r))
                .collect();
            of_person.sort_unstable();
            let ranks = take(&used, of_person);
            if ranks.len() >= MIN_ROW {
                let ids = commit(&mut used, &ranks);
                rows.push(HomeRow {
                    key: format!("person:{}", persons[f].id),
                    kind: "person",
                    title: format!("More with {}", persons[f].name),
                    ids,
                });
            }
        }
    }

    // Popular on this server: other viewers' watching in the last 30 days, one vote per viewer.
    let mut by_viewer: HashMap<(i64, i64), HashSet<u32>> = HashMap::new();
    for (u, p, r) in others_since(conn, user, profile, now_ms as i64 - 30 * DAY_MS)? {
        let set = by_viewer.entry((u, p)).or_default();
        if !r.is_watched()? {
            continue;
        }
        for id in r.content_ids()? {
            let Some(found) = groups.get(conn, &id)? else {
                continue;
            };
            if let Some(rep) = found.members.iter().find_map(|m| idx.rank_of(m)) {
                set.insert(rep);
                break;
            }
        }
    }
    let mut votes: HashMap<u32, u32> = HashMap::new();
    for set in by_viewer.values() {
        for &r in set {
            *votes.entry(r).or_insert(0) += 1;
        }
    }
    let mut voted: Vec<(u32, u32)> = votes.into_iter().filter(|&(r, _)| ok(r)).collect();
    voted.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let popular = take(&used, voted.into_iter().map(|(r, _)| r).collect());
    if popular.len() >= MIN_ROW {
        let ids = commit(&mut used, &popular);
        rows.push(HomeRow {
            key: "popular".to_string(),
            kind: "popular",
            title: "Popular on this server".to_string(),
            ids,
        });
    }

    // New episodes of series the viewer watched (watched titles are otherwise left out of
    // Home): one show is already worth a row.
    let episodes_ok = |r: u32| !hidden.contains(id_of(r)) && !mine.contains(id_of(r)) && type_ok(r);
    let series_watched: Vec<(u32, f64)> = watched
        .iter()
        .filter(|w| w.series)
        .map(|w| (w.rank, w.at))
        .collect();
    let episode_ranks = take(
        &used,
        new_episodes(facts, &series_watched, episodes_ok, now),
    );
    let episodes_row = if episode_ranks.is_empty() {
        None
    } else {
        Some(HomeRow {
            key: "episodes".to_string(),
            kind: "episodes",
            title: "New episodes".to_string(),
            ids: commit(&mut used, &episode_ranks),
        })
    };
    let added = take(&used, just_added(facts, ok, now));
    let new_row = if added.len() >= MIN_ROW {
        Some(HomeRow {
            key: "new".to_string(),
            kind: "new",
            title: "Just added".to_string(),
            ids: commit(&mut used, &added),
        })
    } else {
        None
    };

    // Trending: a chart, so watched titles stay.
    let mut trend_rows: Vec<HomeRow> = Vec::new();
    if let Some(t) = trending {
        let ranks = take(&used, trending_ranks(facts, t, want_kind, chart_ok));
        if ranks.len() >= MIN_ROW {
            trend_rows.push(HomeRow {
                key: format!("trending:{type_name}"),
                kind: "trending",
                title: "Trending this week".to_string(),
                ids: commit(&mut used, &ranks),
            });
        }
    }
    if trend_rows.is_empty() {
        // No TMDB key or no answer: the vote-based chart (recent titles, most voted first).
        let ch = vote_charts(conn, now, crate::rust_switch::is_on())?;
        let kinds: &[Kind] = match want_kind {
            None => &[Kind::Movie, Kind::Series],
            Some(Kind::Movie) => &[Kind::Movie],
            Some(Kind::Series) => &[Kind::Series],
        };
        for &k in kinds {
            let list = if k == Kind::Movie {
                &ch.movie
            } else {
                &ch.series
            };
            let ranks = take(
                &used,
                list.iter()
                    .filter_map(|id| idx.rank_of(id))
                    .filter(|&r| chart_ok(r))
                    .collect(),
            );
            if ranks.len() >= MIN_ROW {
                let name = if k == Kind::Movie { "movie" } else { "series" };
                trend_rows.push(HomeRow {
                    key: format!("trending:{name}"),
                    kind: "trending",
                    title: if want_kind.is_none() {
                        format!(
                            "Trending now \u{b7} {}",
                            if k == Kind::Movie { "Movies" } else { "Series" }
                        )
                    } else {
                        "Trending now".to_string()
                    },
                    ids: commit(&mut used, &ranks),
                });
            }
        }
    }

    // Today's themes.
    let day = day_number(now_ms, online.tz_offset_min);
    let seed = format!("{user}:{profile}:{day}:{type_name}");
    let mut by_weight: Vec<(u16, f64)> = lang_w
        .keys
        .iter()
        .copied()
        .zip(lang_w.values.iter().copied())
        .collect();
    by_weight.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let langs: Vec<String> = by_weight
        .iter()
        .map(|&(l, _)| idx.lang_name(l).to_string())
        .collect();
    let catalog_genres: Vec<String> = idx
        .facets(want_kind.map(|_| type_name))
        .genres
        .iter()
        .map(|f| f.value.clone())
        .collect();
    let ok_dyn: &dyn Fn(u32) -> bool = &ok;
    let themes = daily_themes(&ThemeArgs {
        idx,
        facts,
        ok: ok_dyn,
        seed: &seed,
        genres: &genre_order,
        langs: &langs,
        catalog_genres: &catalog_genres,
        count: 4,
        min_row: MIN_ROW,
        this_year: year_of(now_ms, online.tz_offset_min),
    })?;
    let mut theme_rows: Vec<HomeRow> = Vec::new();
    for t in themes {
        let ranks = take(&used, t.ranks);
        if ranks.len() >= MIN_ROW {
            theme_rows.push(HomeRow {
                key: t.key,
                kind: "theme",
                title: t.title,
                ids: commit(&mut used, &ranks),
            });
        }
    }

    // What is popular out there in the viewer's countries: two of the ready charts a day, chosen
    // per viewer and day. Charts keep watched titles.
    let order_seed = format!("{user}:{profile}:{day}:{type_name}:charts");
    let positions: Vec<usize> = (0..country_charts.len()).collect();
    let mut chart_rows: Vec<HomeRow> = Vec::new();
    for i in shuffled(&positions, &order_seed) {
        if chart_rows.len() >= 2 {
            break;
        }
        let ranks = take(&used, resolved[i].clone());
        if ranks.len() >= MIN_CHART {
            chart_rows.push(HomeRow {
                key: format!("chart:{}", country_charts[i].key),
                kind: "chart",
                title: country_charts[i].title.clone(),
                ids: commit(&mut used, &ranks),
            });
        }
    }

    Some(Made::Rows(HomeRows {
        rows: order(
            want_kind.is_none(),
            episodes_row,
            rows,
            new_row,
            trend_rows,
            chart_rows,
            theme_rows,
        ),
        genre_order,
        is_whole,
    }))
}

// ── the answer ──────────────────────────────────────────────────────────────────────────

/// JSON.stringify of a string.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The route's body, `JSON.stringify({ rows, genreOrder })` with each row `{key, kind, title,
/// data}`: `cards` has each title's card as JSON text by content id; an id without a card is
/// dropped and a row left with none is dropped (the route's two filters).
pub fn body(rows: &HomeRows, cards: &HashMap<String, String>) -> String {
    let mut out = String::from("{\"rows\":[");
    let mut first = true;
    for row in &rows.rows {
        let data: Vec<&str> = row
            .ids
            .iter()
            .filter_map(|id| cards.get(id).map(String::as_str))
            .collect();
        if data.is_empty() {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&format!(
            "{{\"key\":{},\"kind\":{},\"title\":{},\"data\":[{}]}}",
            json_string(&row.key),
            json_string(row.kind),
            json_string(&row.title),
            data.join(",")
        ));
    }
    out.push_str("],\"genreOrder\":[");
    out.push_str(
        &rows
            .genre_order
            .iter()
            .map(|g| json_string(g))
            .collect::<Vec<_>>()
            .join(","),
    );
    out.push_str("]}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_clean::Rules;
    use rusqlite::types::Value as Sql;
    use serde_json::Value;

    const TIMES: [&str; 3] = ["enrichedAt", "createdAt", "updatedAt"];

    fn kind_of(name: &str) -> &'static str {
        match name {
            "because" => "because",
            "picks" => "picks",
            "person" => "person",
            "popular" => "popular",
            "trending" => "trending",
            "new" => "new",
            "chart" => "chart",
            "episodes" => "episodes",
            "theme" => "theme",
            other => panic!("kind {other}"),
        }
    }

    fn cases() -> Value {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("home.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// {table: {cols, rows}} into the database.
    fn fill_columns(conn: &Connection, tables: &Value) {
        conn.execute_batch("PRAGMA foreign_keys=OFF; BEGIN")
            .unwrap();
        for (table, data) in tables.as_object().unwrap() {
            let mut cols: Vec<&str> = data["cols"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_str().unwrap())
                .collect();
            let plain = cols.len();
            let consts = data["consts"].as_object().unwrap();
            cols.extend(consts.keys().map(String::as_str));
            let names: Vec<String> = cols.iter().map(|c| format!("`{c}`")).collect();
            let sql = format!(
                "INSERT INTO `{table}` ({}) VALUES ({})",
                names.join(", "),
                vec!["?"; cols.len()].join(", ")
            );
            for row in data["rows"].as_array().unwrap() {
                let fixed = consts
                    .values()
                    .map(|v| Value::from(v.as_str().unwrap_or("")));
                let all: Vec<Value> = row
                    .as_array()
                    .unwrap()
                    .iter()
                    .cloned()
                    .chain(fixed)
                    .collect();
                let values = all.iter().enumerate().map(|(i, v)| match v {
                    // Times were recorded as ms since the epoch: written as Sequelize writes them.
                    Value::Number(n) if i < plain && TIMES.contains(&cols[i]) => {
                        Sql::Text(crate::viewer::sequelize_text(n.as_i64().unwrap()))
                    }
                    Value::Null => Sql::Null,
                    Value::String(s) => Sql::Text(s.clone()),
                    Value::Number(n) => n
                        .as_i64()
                        .map_or_else(|| Sql::Real(n.as_f64().unwrap()), Sql::Integer),
                    other => panic!("value {other}"),
                });
                conn.execute(&sql, rusqlite::params_from_iter(values))
                    .unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }

    #[test]
    fn half_to_the_power_matches_javascript() {
        let data = cases();
        let mut checked = 0;
        for pair in data["pow"].as_array().unwrap() {
            let x = f64::from_bits(u64::from_str_radix(pair[0].as_str().unwrap(), 16).unwrap());
            let want = u64::from_str_radix(pair[1].as_str().unwrap(), 16).unwrap();
            assert_eq!(pow_half(x).to_bits(), want, "0.5^{x}");
            checked += 1;
        }
        assert!(checked >= 300, "{checked} powers");
    }

    #[test]
    fn rows_match_nodes_home() {
        let data = cases();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        fill_columns(&conn, &data["tables"]);
        let rules = Rules::new(None);
        let profile = data["profile"].as_i64().unwrap();
        let idx = crate::discover_index::build(&conn, &rules, None, false).expect("index");
        let ids: Vec<String> = data["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect();
        assert_eq!(idx.len(), ids.len());
        for (r, id) in ids.iter().enumerate() {
            assert_eq!(idx.id_at(r), id);
        }
        let facts = Facts::build(&conn, &idx, false).expect("facts");
        let (mut answered, mut left, mut wanted) = (0, 0, 0);
        // Homes that have a title of a chart that gives names.
        let mut by_name = 0;
        for phase in data["phases"].as_array().unwrap() {
            let mut message = data["onlines"][phase["online"].as_u64().unwrap() as usize].clone();
            // A source taken out of the message: not fetched yet.
            if let Some(path) = phase["without"].as_str() {
                match path.split_once('.') {
                    Some((group, key)) => {
                        message[group].as_object_mut().unwrap().remove(key);
                    }
                    None => message[path] = Value::Null,
                }
            }
            let online = Online::from_json(&message).expect("online lists");
            let now = phase["now"].as_u64().unwrap();
            for case in phase["cases"].as_array().unwrap() {
                let label = format!("{} / {} / {}", phase["name"], case["viewer"], case["type"]);
                let user = case["user"].as_i64().unwrap();
                let got = build(
                    &conn,
                    &idx,
                    &facts,
                    &online,
                    user,
                    profile,
                    case["type"].as_str(),
                    now,
                );
                match case.get("rows") {
                    None | Some(Value::Null) => {
                        assert_eq!(got, None, "{label}");
                        left += 1;
                        // A missing list: the countries to ask Node for.
                        let made = make(
                            &conn,
                            &idx,
                            &facts,
                            None,
                            &online,
                            user,
                            profile,
                            case["type"].as_str(),
                            now,
                        );
                        if let Some(Made::Wanted(countries)) = made {
                            assert!(matches!(countries.len(), 1 | 2), "{label}");
                            assert!(!online.covers(&countries, now as f64), "{label}");
                            wanted += 1;
                        }
                    }
                    Some(rows) => {
                        let got = got.unwrap_or_else(|| panic!("{label}: left to Node"));
                        let want: Vec<HomeRow> = rows
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|r| HomeRow {
                                key: r["key"].as_str().unwrap().to_string(),
                                kind: kind_of(r["kind"].as_str().unwrap()),
                                title: r["title"].as_str().unwrap().to_string(),
                                ids: r["ranks"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .map(|n| ids[n.as_u64().unwrap() as usize].clone())
                                    .collect(),
                            })
                            .collect();
                        let genres: Vec<String> = case["genreOrder"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|g| g.as_str().unwrap().to_string())
                            .collect();
                        assert_eq!(
                            got.rows.len(),
                            want.len(),
                            "{label}: rows {:?}",
                            got.rows.iter().map(|r| &r.key).collect::<Vec<_>>()
                        );
                        for (g, w) in got.rows.iter().zip(&want) {
                            assert_eq!(g, w, "{label}");
                        }
                        assert_eq!(got.genre_order, genres, "{label}");
                        assert!(got.is_whole, "{label}");
                        // Nothing looked up yet: never a read of all titles, and it says so.
                        let kind = case["type"].as_str();
                        let bare =
                            make(&conn, &idx, &facts, None, &online, user, profile, kind, now);
                        let Some(Made::Rows(bare)) = bare else {
                            panic!("{label}: nothing without the names");
                        };
                        by_name += usize::from(!bare.is_whole && bare.rows != got.rows);
                        answered += 1;
                    }
                }
            }
        }
        assert!(answered >= 40, "{answered} answered");
        assert!(by_name > 0, "no recorded Home shows a title given by name");
        assert!(left >= 6, "{left} left to Node");
        assert_eq!(wanted, left, "each names the viewer's countries");
    }

    #[test]
    fn the_body_is_the_routes() {
        let data = cases();
        let mut checked = 0;
        for case in data["bodies"].as_array().unwrap() {
            let rows: Vec<HomeRow> = case["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| HomeRow {
                    key: r["key"].as_str().unwrap().to_string(),
                    kind: kind_of(r["kind"].as_str().unwrap()),
                    title: r["title"].as_str().unwrap().to_string(),
                    ids: r["ids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| s.as_str().unwrap().to_string())
                        .collect(),
                })
                .collect();
            let genre_order = case["genreOrder"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g.as_str().unwrap().to_string())
                .collect();
            let cards: HashMap<String, String> = case["cards"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect();
            let home = HomeRows {
                rows,
                genre_order,
                is_whole: true,
            };
            let got = body(&home, &cards);
            assert_eq!(got, case["body"].as_str().unwrap());
            checked += 1;
        }
        assert!(checked >= 3, "{checked} bodies");
    }
}
