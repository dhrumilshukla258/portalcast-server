//! People search (`GET /api/v2/search/people?q=`), as Node's searchPeople (src/content/
//! peopleSearch.ts) gives it, over the catalog snapshot file's ps.* sections: people numbered
//! most major credits first (ps.person = person row, ps.weight, ps.kinds, ps.shows), their
//! normalized names (ps.norms / ps.normOff) and a sorted vocabulary of name words plus adjacent
//! word pairs joined, with postings in popularity order (ps.vocab, ps.vocabOff, ps.post,
//! ps.postOff). Every read is positional and only of the ranges the query needs; names and
//! photos are read for the hits only. rust/tests/cases/people-search.json is recorded from Node.
//!
//! Left to Node (None): a query with a non-ASCII character (Node folds accents), a snapshot
//! without the ps.* sections, and any read error. A query whose normalized form is shorter than
//! two characters (blank, "a", "!!!") has an answer of its own: nobody, no featured person.
//! A snapshot without ps.shows answers as Node does: hits without `shows` and `movies`.
//!
//! The photo: a hit's `json` is the object Node returns for the person with `"photo":null` where
//! the photo goes (key order: id, name, photo, knownFor, titles, shows, movies); `photo` is the
//! stored address as Node's unpackPhoto gives it (a packed "/x.jpg" becomes the w185 TMDB URL,
//! a full URL stays, none or empty is None). The caller proxies it (`proxied_image_url`) and
//! puts it in place: `JsObject::from_js(&hit.json)` then `set("photo", ...)` keeps the key
//! where it is; with `photo: None` the json is already final.

use crate::catalog_file::{CatalogFile, Section};
use crate::catalog_search::{edits_one, normalize};
use rusqlite::Connection;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// searchIndex.ts MIN_FUZZY_LEN: shortest word that gets the one-edit pass.
const MIN_FUZZY_LEN: usize = 4;
/// peopleSearch.ts SHORT_PREFIX_CAP: one- and two-letter words only look at this many people.
const SHORT_PREFIX_CAP: usize = 20_000;
/// peopleSearch.ts KIND_*.
const KIND_CAST: u8 = 1;
const KIND_DIRECTOR: u8 = 2;
const KIND_CREATOR: u8 = 4;
const KIND_WRITER: u8 = 8;
/// people.ts TMDB_W185.
const TMDB_W185: &str = "https://image.tmdb.org/t/p/w185/";
/// Postings are read in blocks of about this many entries.
const POST_BLOCK: usize = 1 << 16;
/// Candidates are scored in windows covering this many consecutive people (one read each).
const WINDOW: usize = 2048;

/// One person of the answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: i64,
    /// The JSON object Node returns, `"photo":null` standing where the photo goes (see above).
    pub json: String,
    /// The photo as unpackPhoto gives it, before it is proxied.
    pub photo: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub people: Vec<Hit>,
    /// The person the query clearly names: id, name.
    pub featured: Option<(i64, String)>,
}

/// None leaves the request to Node (unreadable sections).
pub fn search(cat: &CatalogFile, query: &str, limit: usize) -> Option<Found> {
    if limit == 0 {
        return None;
    }
    let ix = Index::new(cat).ok()?;
    let norm = normalize(query);
    if norm.len() < 2 {
        return Some(Found {
            people: Vec::new(),
            featured: None,
        });
    }
    let first = ix.run(&norm, limit, false).ok()?;
    if !first.people.is_empty() {
        return Some(first);
    }
    ix.run(&norm, limit, true).ok()
}

/// peopleSearch.ts kindsLabel.
fn kinds_label(k: u8) -> String {
    let mut out: Vec<&str> = Vec::new();
    if k & KIND_CAST != 0 {
        out.push("Actor");
    }
    if k & KIND_DIRECTOR != 0 {
        out.push("Director");
    }
    if k & KIND_CREATOR != 0 {
        out.push("Creator");
    }
    if k & KIND_WRITER != 0 {
        out.push("Writer");
    }
    if out.is_empty() {
        "Crew".into()
    } else {
        out.join(" \u{b7} ")
    }
}

/// people.ts unpackPhoto after peopleSearch's `p.photo || null`.
fn unpack_photo(stored: Option<String>) -> Option<String> {
    let p = stored.filter(|p| !p.is_empty())?;
    Some(match p.strip_prefix('/') {
        Some(rest) => format!("{TMDB_W185}{rest}"),
        None => p,
    })
}

/// Marks of one word's matches (quality per person: 3 whole word, 2 prefix, 1 one edit away,
/// the best kept), the people marked in the order first marked, and the summed quality of the
/// candidates over the words so far.
struct State {
    mark: Vec<i8>,
    total: Vec<i32>,
    touched: Vec<u32>,
}

impl State {
    fn touch(&mut self, d: usize, q: i8) {
        if self.mark[d] == 0 {
            self.touched.push(d as u32);
        }
        if self.mark[d] < q {
            self.mark[d] = q;
        }
    }
}

struct Index<'a> {
    cat: &'a CatalogFile,
    person: Section,
    weight: Section,
    kinds: Section,
    shows: Option<Section>,
    norms: Section,
    norm_off: Section,
    vocab: Section,
    vocab_off: Section,
    post: Section,
    post_off: Section,
    /// Vocabulary terms read so far (a binary search shares its first probes).
    terms: RefCell<HashMap<usize, Rc<[u8]>>>,
}

impl<'a> Index<'a> {
    fn new(cat: &'a CatalogFile) -> Result<Index<'a>, String> {
        Ok(Index {
            cat,
            person: cat.section("ps.person")?,
            weight: cat.section("ps.weight")?,
            kinds: cat.section("ps.kinds")?,
            shows: cat.section("ps.shows").ok(),
            norms: cat.section("ps.norms")?,
            norm_off: cat.section("ps.normOff")?,
            vocab: cat.section("ps.vocab")?,
            vocab_off: cat.section("ps.vocabOff")?,
            post: cat.section("ps.post")?,
            post_off: cat.section("ps.postOff")?,
            terms: RefCell::new(HashMap::new()),
        })
    }

    fn count(&self) -> usize {
        self.person.len
    }

    fn term_count(&self) -> usize {
        self.vocab_off.len.saturating_sub(1)
    }

    fn term(&self, i: usize) -> Result<Rc<[u8]>, String> {
        if let Some(t) = self.terms.borrow().get(&i) {
            return Ok(t.clone());
        }
        let o = self.cat.nums(&self.vocab_off, i, i + 2)?;
        let t: Rc<[u8]> = self
            .cat
            .nums(&self.vocab, o[0] as usize, o[1] as usize)?
            .into_iter()
            .map(|v| v as u8)
            .collect();
        self.terms.borrow_mut().insert(i, t.clone());
        Ok(t)
    }

    /// First term >= q.
    fn lower_bound(&self, q: &[u8]) -> Result<usize, String> {
        let (mut lo, mut hi) = (0, self.term_count());
        while lo < hi {
            let m = (lo + hi) / 2;
            if *self.term(m)? < *q {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        Ok(lo)
    }

    /// [lo, hi) of the terms starting with q.
    fn prefix_range(&self, q: &[u8]) -> Result<(usize, usize), String> {
        let lo = self.lower_bound(q)?;
        let (mut a, mut b) = (lo, self.term_count());
        while a < b {
            let m = (a + b) / 2;
            if self.term(m)?.starts_with(q) {
                a = m + 1;
            } else {
                b = m;
            }
        }
        Ok((lo, a))
    }

    fn exact_term(&self, q: &[u8]) -> Result<Option<usize>, String> {
        let i = self.lower_bound(q)?;
        Ok((i < self.term_count() && *self.term(i)? == *q).then_some(i))
    }

    /// Marks the people of `list` (popularity order) below `cap` with quality `q`.
    fn mark_list(&self, list: &[f64], cap: usize, q: i8, st: &mut State) -> Result<(), String> {
        for &d in list {
            let d = d as usize;
            if d >= cap {
                break; // lists are in popularity order
            }
            if d >= st.mark.len() {
                return Err("a posting past the people".into());
            }
            st.touch(d, q);
        }
        Ok(())
    }

    /// Prefix matches of `w`: 3 where the term is the word, 2 for a longer term. Whether any term
    /// starts with it is the (lo, hi) returned.
    fn prefix_pass(&self, w: &[u8], cap: usize, st: &mut State) -> Result<(usize, usize), String> {
        let (lo, hi) = self.prefix_range(w)?;
        if lo == hi {
            return Ok((lo, hi));
        }
        let starts = self.cat.nums(&self.vocab_off, lo, hi + 1)?;
        let offs = self.cat.nums(&self.post_off, lo, hi + 1)?;
        let count = hi - lo;
        let mut t = 0;
        while t < count {
            let first = offs[t] as usize;
            let mut e = t + 1;
            while e < count && offs[e + 1] as usize - first <= POST_BLOCK {
                e += 1;
            }
            let block = self.cat.nums(&self.post, first, offs[e] as usize)?;
            for j in t..e {
                let q = if (starts[j + 1] - starts[j]) as usize == w.len() {
                    3
                } else {
                    2
                };
                let part = block
                    .get(offs[j] as usize - first..offs[j + 1] as usize - first)
                    .ok_or("postings out of order")?;
                self.mark_list(part, cap, q, st)?;
            }
            t = e;
        }
        Ok((lo, hi))
    }

    /// Matches one edit away from `w`, quality 1.
    fn edit_pass(&self, w: &[u8], cap: usize, st: &mut State) -> Result<(), String> {
        let mut seen = HashSet::new();
        for e in edits_one(w) {
            if let Some(vi) = self.exact_term(&e)?
                && seen.insert(vi)
            {
                let o = self.cat.nums(&self.post_off, vi, vi + 2)?;
                let list = self.cat.nums(&self.post, o[0] as usize, o[1] as usize)?;
                self.mark_list(&list, cap, 1, st)?;
            }
        }
        Ok(())
    }

    /// peopleSearch.ts run: `norm` is the normalized query.
    fn run(&self, norm: &str, limit: usize, typo_everywhere: bool) -> Result<Found, String> {
        let none = Found {
            people: Vec::new(),
            featured: None,
        };
        let words: Vec<&str> = norm.split(' ').filter(|w| !w.is_empty()).collect();
        if words.is_empty() {
            return Ok(none);
        }
        let n = self.count();
        let mut st = State {
            mark: vec![0; n],
            total: vec![0; n],
            touched: Vec::new(),
        };
        let mut cand: Option<Vec<u32>> = None;
        for w in &words {
            let wb = w.as_bytes();
            let cap = if wb.len() <= 2 {
                SHORT_PREFIX_CAP
            } else {
                usize::MAX
            };
            st.touched.clear();
            let (lo, hi) = self.prefix_pass(wb, cap, &mut st)?;
            if (lo == hi || typo_everywhere) && wb.len() >= MIN_FUZZY_LEN {
                self.edit_pass(wb, cap, &mut st)?;
            }
            if st.touched.is_empty() {
                return Ok(none);
            }
            match &mut cand {
                None => {
                    for &d in &st.touched {
                        st.total[d as usize] = i32::from(st.mark[d as usize]);
                    }
                    cand = Some(st.touched.clone());
                }
                Some(c) => {
                    let (mark, total) = (&st.mark, &mut st.total);
                    c.retain(|&d| {
                        let m = i32::from(mark[d as usize]);
                        if m > 0 {
                            total[d as usize] += m;
                        }
                        m > 0
                    });
                }
            }
            for &d in &st.touched {
                st.mark[d as usize] = 0;
            }
            if cand.as_ref().is_some_and(Vec::is_empty) {
                return Ok(none);
            }
        }
        let cand = cand.unwrap_or_default();
        let top = self.rank(&words, &cand, &st.total, limit)?;
        let mut people = Vec::with_capacity(top.len());
        let mut weights = Vec::with_capacity(top.len());
        for t in &top {
            people.push(self.hit(t.d)?);
            weights.push(t.weight);
        }
        // Featured: the top hit names the query and leads every other hit at least two to one.
        let featured = match top.first() {
            Some(t0) if t0.strong && weights.iter().skip(1).all(|&w| t0.weight >= 2 * w) => {
                let (id, name) = self.who(t0.d)?;
                Some((id, name))
            }
            _ => None,
        };
        Ok(Found { people, featured })
    }

    /// The best `limit` candidates: score, then the order they were found in (Node keeps a
    /// sorted array where an equal score goes after the earlier ones).
    fn rank(
        &self,
        words: &[&str],
        cand: &[u32],
        total: &[i32],
        limit: usize,
    ) -> Result<Vec<Scored>, String> {
        let q_joined = words.join(" ");
        let q = q_joined.as_bytes();
        let all_whole = 3 * words.len() as i32;
        let mut order: Vec<(u32, usize)> = cand.iter().copied().zip(0..).collect();
        order.sort_unstable();
        let mut scored: Vec<Scored> = Vec::with_capacity(order.len());
        let mut i = 0;
        while i < order.len() {
            let d0 = order[i].0 as usize;
            let mut j = i;
            while j < order.len() && (order[j].0 as usize) - d0 < WINDOW {
                j += 1;
            }
            let dl = order[j - 1].0 as usize;
            let offs = self.cat.nums(&self.norm_off, d0, dl + 2)?;
            let weights = self.cat.nums(&self.weight, d0, dl + 1)?;
            let base = offs[0] as usize;
            let text: Vec<u8> = self
                .cat
                .nums(&self.norms, base, offs[offs.len() - 1] as usize)?
                .into_iter()
                .map(|v| v as u8)
                .collect();
            for &(d, k) in &order[i..j] {
                let r = d as usize - d0;
                let name = text
                    .get(offs[r] as usize - base..offs[r + 1] as usize - base)
                    .ok_or("names out of order")?;
                let weight = weights[r] as i32;
                let vs = name_vs(name, q);
                let mut s = f64::from(total[d as usize]) * 60.0;
                if vs == 0 {
                    s += 250.0;
                } else if vs == 1 {
                    s += if words.len() > 1 { 150.0 } else { 40.0 };
                } else if vs == 2 && q.len() >= 3 {
                    s += 100.0;
                }
                s += crate::js_math::log2(1.0 + f64::from(weight)) * 40.0;
                s -= name.len() as f64 * 0.5;
                let strong = vs == 0
                    || vs == 1
                    || (words.len() >= 2 && (vs == 2 || total[d as usize] == all_whole));
                scored.push(Scored {
                    s,
                    k,
                    d: d as usize,
                    weight,
                    strong,
                });
            }
            i = j;
        }
        scored.sort_by(|a, b| b.s.total_cmp(&a.s).then(a.k.cmp(&b.k)));
        scored.truncate(limit);
        Ok(scored)
    }

    /// People `d`: id and name.
    fn who(&self, d: usize) -> Result<(i64, String), String> {
        let p = self.cat.num(&self.person, d)? as usize;
        let id = self.cat.num(&self.cat.section("person.id")?, p)? as i64;
        let name = self.cat.num(&self.cat.section("person.name")?, p)? as u32;
        Ok((id, self.cat.text(name)?.unwrap_or_default()))
    }

    fn hit(&self, d: usize) -> Result<Hit, String> {
        let p = self.cat.num(&self.person, d)? as usize;
        let id = self.cat.num(&self.cat.section("person.id")?, p)? as i64;
        let name = self.cat.num(&self.cat.section("person.name")?, p)? as u32;
        let name = self.cat.text(name)?.unwrap_or_default();
        let photo = self.cat.num(&self.cat.section("person.photo")?, p)? as u32;
        let photo = unpack_photo(self.cat.text(photo)?);
        let kinds = self.cat.num(&self.kinds, d)? as u8;
        let weight = self.cat.num(&self.weight, d)? as i64;
        let mut json = format!(
            "{{\"id\":{id},\"name\":{},\"photo\":null,\"knownFor\":{},\"titles\":{weight}",
            js_string(&name),
            js_string(&kinds_label(kinds)),
        );
        if let Some(shows) = &self.shows {
            let s = self.cat.num(shows, d)? as i64;
            json.push_str(&format!(",\"shows\":{s},\"movies\":{}", weight - s));
        }
        json.push('}');
        Ok(Hit { id, json, photo })
    }
}

struct Scored {
    s: f64,
    /// Where among the candidates it was found.
    k: usize,
    d: usize,
    weight: i32,
    strong: bool,
}

/// peopleSearch.ts nameVs: the normalized name equals q (0), starts with q then a space (1),
/// starts with q (2), else -1.
fn name_vs(name: &[u8], q: &[u8]) -> i32 {
    if name.len() < q.len() || !name.starts_with(q) {
        -1
    } else if name.len() == q.len() {
        0
    } else if name[q.len()] == b' ' {
        1
    } else {
        2
    }
}

/// JSON.stringify of a string.
fn js_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

// ── People tab (peopleSearch.ts browsePeople) ───────────────────────────────────────────────
//
// Extras are made once per snapshot file (the lead keeps them) and answer every page. They hold,
// per person id (as Node's PeopleExtras): gender (u8) and the titles directed, created and wrote
// (u16, capped at 65535), read from the database (people.ts readGenders / readRoleCounts); and,
// per people number d of the search index, what a list needs (id, major credits, shows among
// them, kinds, has-photo) so a page never walks the sections. The lists per (role, kind) are
// made on first use and kept in the Extras (Node's browseList cache).
//
// Node reloads its extras (a) on the first People request, (b) when the people index is
// another one than they were read for (a new snapshot, or a rebuilt worker index), and (c)
// after each gender fill run that stored a gender (peopleGender.ts calls loadGenders). Nothing
// else: people tidy / enrichment do not reload them until the index changes. `Extras::snapshot`
// is the snapshot version they were made for; `browse` leaves the request to Node (None) for
// another file's.

/// peopleSearch.ts MIN_BROWSE_TITLES.
const MIN_BROWSE_TITLES: i32 = 3;
/// peopleSearch.ts PEOPLE_ROLES.
const ROLES: [&str; 6] = ["all", "actor", "actress", "director", "creator", "writer"];
/// peopleSearch.ts PEOPLE_KINDS.
const KINDS: [&str; 3] = ["all", "movie", "series"];
/// Extras are indexed by person id; a larger id leaves the request to Node (7 bytes per id).
const MAX_PERSON_ID: i64 = 16_000_000;
/// Sections are streamed in blocks of this many elements.
const BLOCK: usize = 1 << 16;
/// people.ts peopleOfTitles: at most this many distinct content ids.
const BOOST_TITLES: usize = 400;

/// People numbers in list order, by (role, kind) index.
type RoleLists = HashMap<(usize, usize), Arc<Vec<u32>>>;

pub struct Extras {
    /// The snapshot version these were made for.
    pub snapshot: i64,
    genders: Vec<u8>,
    directed: Vec<u16>,
    created: Vec<u16>,
    wrote: Vec<u16>,
    /// Per people number d: person id, major credits, of those on shows (None: an older
    /// snapshot), kinds bits, has a photo.
    ids: Vec<i32>,
    weight: Vec<i32>,
    shows: Option<Vec<i32>>,
    kinds: Vec<u8>,
    photo: Vec<u8>,
    /// Lists made so far, by (role, kind) index: people numbers in list order.
    lists: Mutex<RoleLists>,
}

/// One page of the People tab.
#[derive(Clone, Debug, PartialEq)]
pub struct Browse {
    pub people: Vec<Hit>,
    pub total: usize,
    /// JSON of the people per role: {"all":N,"actor":N,...}.
    pub counts: String,
    pub gender_ready: bool,
}

/// Calls `f(first index, values)` for a section streamed in blocks.
fn blocks(
    cat: &CatalogFile,
    s: &Section,
    mut f: impl FnMut(usize, &[f64]) -> Result<(), String>,
) -> Result<(), String> {
    let mut at = 0;
    while at < s.len {
        let to = (at + BLOCK).min(s.len);
        f(at, &cat.nums(s, at, to)?)?;
        at = to;
    }
    Ok(())
}

/// Reads the extras of this snapshot's people; None leaves People requests to Node.
pub fn load_extras(cat: &CatalogFile, conn: &Connection) -> Option<Extras> {
    Extras::load(cat, conn).ok()
}

impl Extras {
    fn load(cat: &CatalogFile, conn: &Connection) -> Result<Extras, String> {
        let db = |e: rusqlite::Error| e.to_string();
        let mut gender_rows: Vec<(i64, u8)> = Vec::new();
        let mut stmt = conn
            .prepare("SELECT id, gender FROM people WHERE gender > 0")
            .map_err(db)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .map_err(db)?;
        for r in rows {
            let (id, g) = r.map_err(db)?;
            gender_rows.push((id, g as u8)); // a Uint8Array wraps the same way
        }
        let mut role_rows: Vec<(i64, [u16; 3])> = Vec::new();
        let mut stmt = conn
            .prepare(
                "SELECT personId AS id, COUNT(DISTINCT CASE WHEN kind = 'director' THEN titleKey END) AS d,
                    COUNT(DISTINCT CASE WHEN kind = 'creator' THEN titleKey END) AS c, COUNT(DISTINCT CASE WHEN kind = 'writer' THEN titleKey END) AS w
                 FROM title_people WHERE kind != 'cast' GROUP BY personId",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(db)?;
        let cap = |n: i64| n.clamp(0, 65535) as u16;
        for r in rows {
            let (id, d, c, w) = r.map_err(db)?;
            role_rows.push((id, [cap(d), cap(c), cap(w)]));
        }
        let max = gender_rows
            .iter()
            .map(|r| r.0)
            .chain(role_rows.iter().map(|r| r.0))
            .max()
            .unwrap_or(0)
            .max(0);
        if gender_rows.iter().any(|r| r.0 < 0)
            || role_rows.iter().any(|r| r.0 < 0)
            || max > MAX_PERSON_ID
        {
            return Err("person ids out of range".into());
        }
        let slots = max as usize + 1;
        let mut genders = vec![0u8; slots];
        for (id, g) in gender_rows {
            genders[id as usize] = g;
        }
        let (mut directed, mut created, mut wrote) =
            (vec![0u16; slots], vec![0u16; slots], vec![0u16; slots]);
        for (id, [d, c, w]) in role_rows {
            directed[id as usize] = d;
            created[id as usize] = c;
            wrote[id as usize] = w;
        }

        // Per people number: the snapshot's columns, streamed.
        let person = cat.section("ps.person")?;
        let n = person.len;
        let mut rows_of: Vec<u32> = Vec::with_capacity(n);
        blocks(cat, &person, |_, v| {
            rows_of.extend(v.iter().map(|&p| p as u32));
            Ok(())
        })?;
        let mut person_id: Vec<i32> = Vec::new();
        blocks(cat, &cat.section("person.id")?, |_, v| {
            person_id.extend(v.iter().map(|&p| p as i32));
            Ok(())
        })?;
        let mut person_photo: Vec<u32> = Vec::new();
        blocks(cat, &cat.section("person.photo")?, |_, v| {
            person_photo.extend(v.iter().map(|&p| p as u32));
            Ok(())
        })?;
        // Pooled texts that are empty (a photo "" counts as none).
        let start = cat.section("pool.start")?;
        let texts = cat.text_count();
        let mut empty: HashSet<u32> = HashSet::new();
        let mut at = 1;
        while at < texts {
            let to = (at + BLOCK).min(texts);
            let v = cat.nums(&start, at, to + 1)?;
            for (k, w) in v.windows(2).enumerate() {
                if w[0] == w[1] {
                    empty.insert((at + k) as u32);
                }
            }
            at = to;
        }
        let mut ids = Vec::with_capacity(n);
        let mut photo = Vec::with_capacity(n);
        for &p in &rows_of {
            let p = p as usize;
            ids.push(*person_id.get(p).ok_or("a person past the people")?);
            let t = *person_photo.get(p).ok_or("a person past the people")?;
            photo.push(u8::from(t != 0 && !empty.contains(&t)));
        }
        let mut weight: Vec<i32> = Vec::with_capacity(n);
        blocks(cat, &cat.section("ps.weight")?, |_, v| {
            weight.extend(v.iter().map(|&w| w as i32));
            Ok(())
        })?;
        let mut kinds: Vec<u8> = Vec::with_capacity(n);
        blocks(cat, &cat.section("ps.kinds")?, |_, v| {
            kinds.extend(v.iter().map(|&k| k as u8));
            Ok(())
        })?;
        let shows = match cat.section("ps.shows") {
            Ok(s) => {
                let mut out: Vec<i32> = Vec::with_capacity(n);
                blocks(cat, &s, |_, v| {
                    out.extend(v.iter().map(|&k| k as i32));
                    Ok(())
                })?;
                Some(out)
            }
            Err(_) => None,
        };
        if weight.len() != n || kinds.len() != n || shows.as_ref().is_some_and(|s| s.len() != n) {
            return Err("people columns of different lengths".into());
        }
        Ok(Extras {
            snapshot: cat.version,
            genders,
            directed,
            created,
            wrote,
            ids,
            weight,
            shows,
            kinds,
            photo,
            lists: Mutex::new(HashMap::new()),
        })
    }

    /// Memory held now, in bytes (the lists made so far included).
    pub fn bytes(&self) -> usize {
        let lists: usize = self
            .lists
            .lock()
            .map(|l| l.values().map(|v| v.capacity() * 4).sum())
            .unwrap_or(0);
        self.genders.capacity()
            + 2 * (self.directed.capacity() + self.created.capacity() + self.wrote.capacity())
            + 4 * (self.ids.capacity() + self.weight.capacity())
            + self.shows.as_ref().map_or(0, |s| 4 * s.capacity())
            + self.kinds.capacity()
            + self.photo.capacity()
            + lists
    }

    /// peopleSearch.ts `at(a, id)`: the value for a person id, 0 past the array.
    fn at<T: Copy + Default>(a: &[T], id: i32) -> T {
        usize::try_from(id)
            .ok()
            .and_then(|i| a.get(i))
            .copied()
            .unwrap_or_default()
    }

    /// peopleSearch.ts browseList: people numbers for (role, kind), as indexes into ROLES, KINDS.
    fn list(&self, role: usize, kind: usize) -> Arc<Vec<u32>> {
        // An older snapshot has no split: everyone.
        let kind = if self.shows.is_none() { 0 } else { kind };
        if let Some(l) = self
            .lists
            .lock()
            .ok()
            .and_then(|l| l.get(&(role, kind)).cloned())
        {
            return l;
        }
        let list = Arc::new(if kind == 0 {
            self.make_list(role)
        } else {
            self.make_kind_list(role, kind)
        });
        if let Ok(mut l) = self.lists.lock() {
            l.insert((role, kind), list.clone());
        }
        list
    }

    fn make_list(&self, role: usize) -> Vec<u32> {
        let roles = match role {
            3 => Some(self.directed.as_slice()),
            4 => Some(self.created.as_slice()),
            5 => Some(self.wrote.as_slice()),
            _ => None,
        };
        let mut out: Vec<u32> = (0..self.ids.len())
            .filter(|&d| {
                if self.photo[d] == 0 || self.weight[d] < MIN_BROWSE_TITLES {
                    return false;
                }
                let id = self.ids[d];
                match role {
                    0 => true,
                    1 => {
                        self.kinds[d] & KIND_CAST != 0 && Self::at(self.genders.as_slice(), id) == 2
                    }
                    2 => {
                        self.kinds[d] & KIND_CAST != 0 && Self::at(self.genders.as_slice(), id) == 1
                    }
                    _ => roles.is_some_and(|r| Self::at(r, id) > 0),
                }
            })
            .map(|d| d as u32)
            .collect();
        // d is popularity order already; a role list sorts by that role's titles (stable on d).
        if let Some(r) = roles {
            out.sort_by(|&a, &b| {
                let (ca, cb) = (
                    Self::at(r, self.ids[a as usize]),
                    Self::at(r, self.ids[b as usize]),
                );
                cb.cmp(&ca).then(a.cmp(&b))
            });
        }
        out
    }

    /// The role's list keeping people with at least one title of `kind` (1 movie, 2 series);
    /// All, Actors and Actresses then rank by those titles, stable on popularity.
    fn make_kind_list(&self, role: usize, kind: usize) -> Vec<u32> {
        let base = self.list(role, 0);
        let Some(shows) = &self.shows else {
            return (*base).clone();
        };
        let of = |d: u32| {
            let d = d as usize;
            if kind == 2 {
                shows[d]
            } else {
                self.weight[d] - shows[d]
            }
        };
        let mut kept: Vec<u32> = base.iter().copied().filter(|&d| of(d) > 0).collect();
        if role <= 2 {
            kept.sort_by(|&a, &b| of(b).cmp(&of(a)).then(a.cmp(&b)));
        }
        kept
    }
}

/// A page of the People tab for `role` and `kind` ("all", "actor", "actress", "director",
/// "creator", "writer"; "all", "movie", "series"), as Node's browsePeople: `boost` (person id ->
/// how many of the viewer's titles they are in) puts those people first. None leaves the request
/// to Node (another role or kind, extras of another snapshot, unreadable sections).
pub fn browse(
    cat: &CatalogFile,
    extras: &Extras,
    role: &str,
    kind: &str,
    offset: usize,
    limit: usize,
    boost: Option<&HashMap<i64, f64>>,
) -> Option<Browse> {
    if extras.snapshot != cat.version {
        return None;
    }
    let role_ix = ROLES.iter().position(|r| *r == role)?;
    let kind_ix = KINDS.iter().position(|k| *k == kind)?;
    let ix = Index::new(cat).ok()?;
    if ix.count() != extras.ids.len() {
        return None;
    }
    let list = extras.list(role_ix, kind_ix);
    let mut counts = String::from("{");
    let mut sizes = [0usize; 6];
    for (r, name) in ROLES.iter().enumerate() {
        sizes[r] = extras.list(r, kind_ix).len();
        if r > 0 {
            counts.push(',');
        }
        counts.push_str(&format!("\"{name}\":{}", sizes[r]));
    }
    counts.push('}');
    let order: Vec<u32>;
    let shown: &[u32] = match boost {
        Some(b) if !b.is_empty() => {
            let mut front: Vec<(u32, f64)> = Vec::new();
            let mut rest: Vec<u32> = Vec::new();
            for &d in list.iter() {
                match b.get(&i64::from(extras.ids[d as usize])) {
                    Some(&v) => front.push((d, v)),
                    None => rest.push(d),
                }
            }
            front.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            order = front.into_iter().map(|f| f.0).chain(rest).collect();
            &order
        }
        _ => &list,
    };
    let from = offset.min(shown.len());
    let to = offset.saturating_add(limit).min(shown.len()).max(from);
    let mut people = Vec::with_capacity(to - from);
    for &d in &shown[from..to] {
        people.push(ix.hit(d as usize).ok()?);
    }
    Some(Browse {
        people,
        total: list.len(),
        counts,
        gender_ready: sizes[1] + sizes[2] > 0,
    })
}

/// people.ts peopleOfTitles: the people of these content ids ("movie_123") with how many of
/// the titles each is in (directors, creators and the first 10 billed cast).
fn people_of_titles(conn: &Connection, content_ids: &[String]) -> Option<HashMap<i64, i64>> {
    let mut seen = HashSet::new();
    let ids: Vec<&String> = content_ids
        .iter()
        .filter(|id| seen.insert(*id))
        .take(BOOST_TITLES)
        .collect();
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Some(out);
    }
    let marks = vec!["?"; ids.len()].join(", ");
    let sql = format!(
        "SELECT tp.personId AS id, COUNT(DISTINCT tp.titleKey) AS n FROM title_people tp
         WHERE tp.titleKey IN (
           SELECT CASE WHEN tmdbId IS NOT NULL THEN (CASE WHEN type = 'series' THEN 'series:' ELSE 'movie:' END) || tmdbId ELSE id END
           FROM content_meta WHERE id IN ({marks}))
           AND (tp.kind IN ('director', 'creator') OR (tp.kind = 'cast' AND tp.sortOrder < 10))
         GROUP BY tp.personId"
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(ids), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })
        .ok()?;
    for r in rows {
        let (id, n) = r.ok()?;
        out.insert(id, n);
    }
    Some(out)
}

/// routes/discover/index.ts viewerCastBoost's arithmetic: the people of the viewer's recent
/// titles (`all_ids`: the last 200, `recent_ids`: the 20 most recent, content ids), the recent
/// ones counting four times.
pub fn cast_boost(
    conn: &Connection,
    all_ids: &[String],
    recent_ids: &[String],
) -> Option<HashMap<i64, f64>> {
    let all = people_of_titles(conn, all_ids)?;
    let recent = people_of_titles(conn, recent_ids)?;
    let mut boost: HashMap<i64, f64> = all.into_iter().map(|(id, n)| (id, n as f64)).collect();
    for (id, n) in recent {
        *boost.entry(id).or_insert(0.0) += 3.0 * n as f64;
    }
    Some(boost)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_file::Tiers;
    use crate::js_json::JsObject;
    use serde_json::Value;
    use std::path::Path;

    #[test]
    fn small_pieces() {
        assert_eq!(kinds_label(0), "Crew");
        assert_eq!(kinds_label(5), "Actor \u{b7} Creator");
        assert_eq!(name_vs(b"tom hanks", b"tom"), 1);
        assert_eq!(name_vs(b"tommy", b"tom"), 2);
        assert_eq!(name_vs(b"tom", b"tom"), 0);
        assert_eq!(name_vs(b"to", b"tom"), -1);
        assert_eq!(
            unpack_photo(Some("/a.jpg".into())).unwrap(),
            format!("{TMDB_W185}a.jpg")
        );
        assert_eq!(unpack_photo(Some("".into())), None);
        assert_eq!(
            unpack_photo(Some("http://x.invalid/a.jpg".into())).unwrap(),
            "http://x.invalid/a.jpg"
        );
    }

    /// Every case Node recorded, under the file alone and under the block cache: the same
    /// people in the same order with the same fields, the same featured person, and the cases
    /// Node keeps are left to Node.
    #[test]
    fn answers_as_node_does() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("people-search.json")).unwrap())
                .unwrap();
        let file = dir.join("catalog").join(data["file"].as_str().unwrap());
        let tiers = [
            Tiers::default(),
            Tiers {
                resident: vec![],
                cache_bytes: 1 << 20,
            },
        ];
        for t in &tiers {
            let cat = CatalogFile::open(&file, t).unwrap();
            let (mut answered, mut kept, mut with_people, mut featured) = (0, 0, 0, 0);
            for c in data["cases"].as_array().unwrap() {
                let query = c["query"].as_str().unwrap();
                let limit = c["limit"].as_u64().unwrap() as usize;
                let got = search(&cat, query, limit);
                if c["node"].as_bool() == Some(true) {
                    assert_eq!(got, None, "{query:?}");
                    kept += 1;
                    continue;
                }
                let got = got.unwrap_or_else(|| panic!("{query:?} left to Node"));
                let want: Vec<&str> = c["people"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| p.as_str().unwrap())
                    .collect();
                let have: Vec<String> = got
                    .people
                    .iter()
                    .map(|h| {
                        let mut o = JsObject::from_js(&h.json).unwrap();
                        o.set(
                            "photo",
                            Some(
                                h.photo
                                    .as_ref()
                                    .map_or("null".to_string(), |p| js_string(p)),
                            ),
                        );
                        o.to_json()
                    })
                    .collect();
                assert_eq!(have, want, "{query:?} limit {limit} {t:?}");
                let featured_want = c["featured"].as_object().map(|f| {
                    (
                        f["id"].as_i64().unwrap(),
                        f["name"].as_str().unwrap().to_string(),
                    )
                });
                assert_eq!(got.featured, featured_want, "{query:?} limit {limit}");
                answered += 1;
                with_people += usize::from(!want.is_empty());
                featured += usize::from(featured_want.is_some());
            }
            assert!(
                answered >= 300,
                "{t:?}: {answered} answered, {kept} left to Node"
            );
            assert!(
                with_people >= 200 && featured >= 50,
                "{with_people} with people, {featured} featured"
            );
        }
    }

    /// Every People tab page Node recorded (each role x kind, several pages, with and without
    /// a boost), under the file alone and under the block cache; the boosts from content ids;
    /// and Math.log2 of weights as exact bit patterns.
    #[test]
    fn browses_as_node_does() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("people-browse.json")).unwrap())
                .unwrap();
        let file = dir.join("catalog").join(data["file"].as_str().unwrap());
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        crate::catalog_route::tests::fill(&conn, &data["tables"]);

        let strings = |v: &Value| -> Vec<String> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_string())
                .collect()
        };
        let mut boosts: Vec<HashMap<i64, f64>> = Vec::new();
        for b in data["boosts"].as_array().unwrap() {
            let want: HashMap<i64, f64> = b["boost"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| (e[0].as_i64().unwrap(), e[1].as_f64().unwrap()))
                .collect();
            let got = cast_boost(&conn, &strings(&b["all"]), &strings(&b["recent"])).unwrap();
            assert_eq!(got, want, "boost of {}", b["all"]);
            boosts.push(want);
        }

        let tiers = [
            Tiers::default(),
            Tiers {
                resident: vec![],
                cache_bytes: 1 << 20,
            },
        ];
        for t in &tiers {
            let cat = CatalogFile::open(&file, t).unwrap();
            let extras = load_extras(&cat, &conn).unwrap();
            assert!(extras.bytes() > 0);
            let mut answered = 0;
            for c in data["cases"].as_array().unwrap() {
                let (role, kind) = (c["role"].as_str().unwrap(), c["kind"].as_str().unwrap());
                let offset = c["offset"].as_u64().unwrap() as usize;
                let limit = c["limit"].as_u64().unwrap() as usize;
                let boost = c["boost"].as_u64().map(|b| &boosts[b as usize]);
                let got = browse(&cat, &extras, role, kind, offset, limit, boost)
                    .unwrap_or_else(|| panic!("{role} {kind} {offset} left to Node"));
                let label =
                    format!("{role} {kind} offset {offset} limit {limit} boost {boost:?} {t:?}");
                let have: Vec<String> = got
                    .people
                    .iter()
                    .map(|h| {
                        let mut o = JsObject::from_js(&h.json).unwrap();
                        o.set(
                            "photo",
                            Some(
                                h.photo
                                    .as_ref()
                                    .map_or("null".to_string(), |p| js_string(p)),
                            ),
                        );
                        o.to_json()
                    })
                    .collect();
                assert_eq!(have, strings(&c["people"]), "{label}");
                assert_eq!(got.total as u64, c["total"].as_u64().unwrap(), "{label}");
                assert_eq!(got.counts, c["counts"].as_str().unwrap(), "{label}");
                assert_eq!(
                    got.gender_ready,
                    c["genderReady"].as_bool().unwrap(),
                    "{label}"
                );
                answered += 1;
            }
            assert_eq!(answered, data["cases"].as_array().unwrap().len());
            assert!(answered >= 120, "{answered} answered");
            // Not a role or kind: left to Node. Another snapshot's extras: left to Node.
            assert!(browse(&cat, &extras, "nobody", "all", 0, 8, None).is_none());
            assert!(browse(&cat, &extras, "all", "books", 0, 8, None).is_none());
        }

        // js_math::log2 gives the bits Math.log2 did, for weights up to 100000.
        let log2 = data["log2"].as_array().unwrap();
        assert!(log2.len() >= 1000);
        for e in log2 {
            let x = e[0].as_u64().unwrap() as f64;
            let want = u64::from_str_radix(e[1].as_str().unwrap(), 16).unwrap();
            assert_eq!(crate::js_math::log2(x).to_bits(), want, "log2({x})");
        }
    }
}
