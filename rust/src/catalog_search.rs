//! The ranked title search of the "*" list, as Node's AllView.searchPositions (src/content/catalog/
//! views.ts) gives it, over the catalog snapshot file: the query's words are looked up in the
//! snapshot's vocabulary (terms sorted, postings per term, an exact-term hash), candidates are
//! the entries having every word (whole word 3, prefix 2, one edit away 1; one edit only when no
//! visible title has the word as a prefix), and the order is the score (integer 2*s), then
//! position. rust/tests/cases/catalog-search.json is recorded from Node.
//!
//! Left to Node (None): a blank query
//! or one with no letters or digits (Node lists everything), more positions than the sort key
//! holds, a view with a changed list whose titles are not ASCII (Node's NFKD fold), and any read
//! error. Items of lists written since the snapshot (catalog_changed.rs) are Node's "extra"
//! entries: a raw entry with `EXTRA_BIT` is one of them, found by its terms, ranked by the same
//! score with the title's relation to the query counted from its normalized text.

use crate::catalog_changed::{EXTRA_BIT, ExtraSet};
use crate::catalog_file::{CatalogFile, Section};
use std::collections::HashSet;

/// searchIndex.ts STOP_WORDS.
pub(crate) const STOP_WORDS: [&str; 5] = ["the", "a", "an", "of", "and"];
/// searchIndex.ts MIN_FUZZY_LEN: shortest word that gets the one-edit pass.
pub(crate) const MIN_FUZZY_LEN: usize = 4;
/// searchIndex.ts ALPHABET.
const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
/// views.ts BONUS, by relation of the title to the query (0 none, 1 contains, 2 starts with,
/// 3 equal).
const BONUS: [i64; 4] = [0, 200, 500, 1000];
/// Postings are read in blocks of about this many entries.
const POST_BLOCK: usize = 1 << 16;
/// Node's sort key is `-2s * 2^20 + position`: past 2^20 positions its order differs.
const MAX_POSITIONS: usize = 1 << 20;

/// What a character beyond ASCII becomes in normalizeText (accents off, full-width forms,
/// ligatures), recorded from Node (gen-search-fold.ts); one not listed only breaks a word.
const FOLD: &[(u32, &str)] = include!("search_fold.in");

/// searchIndex.ts normalizeText.
pub(crate) fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    let mut add = |c: char| match c {
        'a'..='z' | '0'..='9' => {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        }
        _ => gap = true,
    };
    for c in s.chars() {
        match c {
            '\'' | '`' => {}
            '&' => " and ".chars().for_each(&mut add),
            c if c.is_ascii() => add(c.to_ascii_lowercase()),
            c => match FOLD.binary_search_by_key(&u32::from(c), |e| e.0) {
                Ok(i) => FOLD[i].1.chars().for_each(&mut add),
                Err(_) => add(' '),
            },
        }
    }
    out
}

/// views.ts: /^(19|20)\d\d$/.
pub(crate) fn is_year(w: &str) -> bool {
    w.len() == 4
        && w.bytes().all(|b| b.is_ascii_digit())
        && (w.starts_with("19") || w.starts_with("20"))
}

/// searchIndex.ts editsOne: every string one edit (delete, adjacent swap, substitute, insert)
/// away from `w`.
pub(crate) fn edits_one(w: &[u8]) -> Vec<Vec<u8>> {
    let n = w.len();
    let mut out: Vec<Vec<u8>> = (0..n).map(|i| [&w[..i], &w[i + 1..]].concat()).collect();
    out.extend((0..n.saturating_sub(1)).map(|i| {
        let mut e = w.to_vec();
        e.swap(i, i + 1);
        e
    }));
    out.extend((0..n).flat_map(|i| {
        ALPHABET
            .iter()
            .filter(move |&&c| c != w[i])
            .map(move |&c| [&w[..i], &[c][..], &w[i + 1..]].concat())
    }));
    out.extend((0..=n).flat_map(|i| {
        ALPHABET
            .iter()
            .map(move |&c| [&w[..i], &[c][..], &w[i..]].concat())
    }));
    out
}

/// snapshot.ts searchNormRelation: relation | length << 2 of a title (bytes) to the query,
/// 3 = equal to `a` or `b`, 2 = starts with `b`, 1 = contains `b`, 0 = none.
fn relation(title: &[u8], a: &[u8], b: &[u8]) -> i64 {
    let len = title.len() as i64;
    let rel = if title == a || title == b {
        3
    } else if title.len() < b.len() {
        0
    } else if title.starts_with(b) {
        2
    } else if title.windows(b.len()).skip(1).any(|w| w == b) {
        1
    } else {
        0
    };
    rel | (len << 2)
}

/// The search sections of the snapshot file.
struct Index<'a> {
    cat: &'a CatalogFile,
    vocab: Section,
    vocab_off: Section,
    post: Section,
    post_off: Section,
    hash: Section,
    norm: Section,
    year: Section,
}

impl<'a> Index<'a> {
    fn new(cat: &'a CatalogFile) -> Result<Index<'a>, String> {
        Ok(Index {
            cat,
            vocab: cat.section("search.vocab")?,
            vocab_off: cat.section("search.vocabOff")?,
            post: cat.section("search.post")?,
            post_off: cat.section("search.postOff")?,
            hash: cat.section("search.termHash")?,
            norm: cat.section("search.norm")?,
            year: cat.section("search.year")?,
        })
    }

    fn term_count(&self) -> usize {
        self.vocab_off.len.saturating_sub(1)
    }

    /// Where vocabulary term `i` lies in `search.vocab`.
    fn span(&self, i: usize) -> Result<(usize, usize), String> {
        let o = self.cat.nums(&self.vocab_off, i, i + 2)?;
        Ok((o[0] as usize, o[1] as usize))
    }

    fn term(&self, i: usize) -> Result<Vec<u8>, String> {
        let (a, b) = self.span(i)?;
        Ok(self
            .cat
            .nums(&self.vocab, a, b)?
            .into_iter()
            .map(|v| v as u8)
            .collect())
    }

    /// [lo, hi) of the vocabulary terms starting with `q` (snapshot.ts termPrefixRange).
    fn prefix_range(&self, q: &[u8]) -> Result<(usize, usize), String> {
        let count = self.term_count();
        let (mut lo, mut hi) = (0, count);
        while lo < hi {
            let m = (lo + hi) / 2;
            if self.term(m)?.as_slice() < q {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        let (mut a, mut b) = (lo, count);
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

    /// Vocabulary index of exactly `term` (snapshot.ts termIndex: FNV-1a, linear probing).
    fn term_index(&self, term: &[u8]) -> Result<Option<usize>, String> {
        let slots = self.hash.len;
        if !slots.is_power_of_two() {
            return Err("no term hash".into());
        }
        let mut h: u32 = 2166136261;
        for &b in term {
            h = (h ^ u32::from(b)).wrapping_mul(16777619);
        }
        let mut k = h as usize & (slots - 1);
        for _ in 0..slots {
            let v = self.cat.num(&self.hash, k)? as usize;
            if v == 0 {
                return Ok(None);
            }
            let (a, b) = self.span(v - 1)?;
            if b - a == term.len() && self.term(v - 1)? == term {
                return Ok(Some(v - 1));
            }
            k = (k + 1) & (slots - 1);
        }
        Ok(None)
    }

    /// An entry's normalized title as bytes (ASCII), empty when it has none.
    fn title(&self, entry: u32) -> Result<Vec<u8>, String> {
        let id = self.cat.num(&self.norm, entry as usize)? as u32;
        Ok(self.cat.text(id)?.unwrap_or_default().into_bytes())
    }
}

/// Marks of one word's matches: quality per position (3 whole word, 2 prefix, 1 one edit away,
/// the best kept) and the positions marked, in the order first marked.
struct Marks {
    mark: Vec<i8>,
    touched: Vec<u32>,
}

impl Marks {
    fn touch(&mut self, d: usize, q: i8) {
        if self.mark[d] == 0 {
            self.touched.push(d as u32);
        }
        if self.mark[d] < q {
            self.mark[d] = q;
        }
    }
}

/// The visible lists of one "*" list, ready to search.
pub struct SearchView {
    /// Snapshot entry -> raw position, or -1 (not in a visible list).
    pos_of_entry: Vec<i32>,
    /// Item of a changed list (its global index) -> raw position.
    extra_pos: Vec<u32>,
    /// Number of raw positions it was made for.
    size: usize,
}

impl SearchView {
    /// `raw`: snapshot entry of each raw position (visible lists in genre order), or an item
    /// of a changed list (`EXTRA_BIT` and its index among `extras`).
    pub(crate) fn new(cat: &CatalogFile, raw: &[u32], extras: &ExtraSet) -> SearchView {
        let mut pos_of_entry = vec![-1i32; cat.list_entry_count()];
        let mut extra_pos = vec![0u32; extras.len()];
        for (pos, &entry) in raw.iter().enumerate() {
            if entry & EXTRA_BIT != 0 {
                if let Some(p) = extra_pos.get_mut((entry & !EXTRA_BIT) as usize) {
                    *p = pos as u32;
                }
            } else if let Some(p) = pos_of_entry.get_mut(entry as usize) {
                *p = pos as i32;
            }
        }
        SearchView {
            pos_of_entry,
            extra_pos,
            size: raw.len(),
        }
    }

    /// Raw positions matching `query`, best first; None leaves the request to Node.
    pub(crate) fn search(
        &self,
        cat: &CatalogFile,
        raw: &[u32],
        extras: &ExtraSet,
        query: &str,
    ) -> Option<Vec<u32>> {
        self.run(cat, raw, extras, query).ok()
    }

    /// Marks the visible entries among `entries` (postings) with quality `q`.
    fn mark_postings(&self, entries: &[f64], q: i8, marks: &mut Marks) -> Result<(), String> {
        for &entry in entries {
            let p = *self
                .pos_of_entry
                .get(entry as usize)
                .ok_or("a posting past the entries")?;
            if p >= 0 {
                marks.touch(p as usize, q);
            }
        }
        Ok(())
    }

    /// Prefix matches of `w`: 3 where the term is the word, 2 for a longer term.
    fn prefix_pass(&self, ix: &Index, w: &[u8], marks: &mut Marks) -> Result<(), String> {
        let (lo, hi) = ix.prefix_range(w)?;
        if lo == hi {
            return Ok(());
        }
        let starts = ix.cat.nums(&ix.vocab_off, lo, hi + 1)?;
        let offs = ix.cat.nums(&ix.post_off, lo, hi + 1)?;
        let count = hi - lo;
        let mut t = 0;
        while t < count {
            let first = offs[t] as usize;
            let mut e = t + 1;
            while e < count && offs[e + 1] as usize - first <= POST_BLOCK {
                e += 1;
            }
            let block = ix.cat.nums(&ix.post, first, offs[e] as usize)?;
            for j in t..e {
                let q = if (starts[j + 1] - starts[j]) as usize == w.len() {
                    3
                } else {
                    2
                };
                let part = block
                    .get(offs[j] as usize - first..offs[j + 1] as usize - first)
                    .ok_or("postings out of order")?;
                self.mark_postings(part, q, marks)?;
            }
            t = e;
        }
        Ok(())
    }

    /// Matches one edit away from `w`, quality 1.
    fn edit_pass(
        &self,
        ix: &Index,
        extras: &ExtraSet,
        w: &[u8],
        marks: &mut Marks,
    ) -> Result<(), String> {
        let mut seen = HashSet::new();
        for e in edits_one(w) {
            if e.len() < MIN_FUZZY_LEN - 1 || !seen.insert(e.clone()) {
                continue;
            }
            if let Some(vi) = ix.term_index(&e)? {
                let o = ix.cat.nums(&ix.post_off, vi, vi + 2)?;
                let entries = ix.cat.nums(&ix.post, o[0] as usize, o[1] as usize)?;
                self.mark_postings(&entries, 1, marks)?;
            }
            self.extra_pass(extras, &e, Some(1), marks);
        }
        Ok(())
    }

    /// Matches among the items of changed lists: terms starting with `w` (3 the word itself, 2
    /// longer), or with `exact` the terms equal to `w` only (quality 1, one edit away).
    fn extra_pass(&self, extras: &ExtraSet, w: &[u8], quality: Option<i8>, marks: &mut Marks) {
        for (start, list) in extras.parts() {
            for (term, item) in list.with_prefix(w) {
                let q = match quality {
                    Some(q) if term.len() == w.len() => q,
                    Some(_) => break,
                    None if term.len() == w.len() => 3,
                    None => 2,
                };
                marks.touch(self.extra_pos[*start as usize + item] as usize, q);
            }
        }
    }

    fn run(
        &self,
        cat: &CatalogFile,
        raw: &[u32],
        extras: &ExtraSet,
        query: &str,
    ) -> Result<Vec<u32>, String> {
        if !extras.searchable() {
            return Err("left to Node".into());
        }
        let n = raw.len();
        if n != self.size || n >= MAX_POSITIONS {
            return Err("left to Node".into());
        }
        let q_norm = normalize(query);
        let all_words: Vec<&str> = q_norm.split(' ').filter(|w| !w.is_empty()).collect();
        if all_words.is_empty() {
            return Err("left to Node".into());
        }
        let q_year = all_words.iter().copied().find(|w| is_year(w)).unwrap_or("");
        let mut words: Vec<&str> = all_words.iter().copied().filter(|w| *w != q_year).collect();
        let meaningful: Vec<&str> = words
            .iter()
            .copied()
            .filter(|w| !STOP_WORDS.contains(w))
            .collect();
        if !meaningful.is_empty() {
            words = meaningful;
        }
        if words.is_empty() {
            words = all_words;
        }

        let ix = Index::new(cat)?;
        let mut marks = Marks {
            mark: vec![0; n],
            touched: Vec::new(),
        };
        let mut total = vec![0i32; n];
        let mut cand: Option<Vec<u32>> = None;
        for w in &words {
            let w = w.as_bytes();
            marks.touched.clear();
            self.prefix_pass(&ix, w, &mut marks)?;
            self.extra_pass(extras, w, None, &mut marks);
            if marks.touched.is_empty() && w.len() >= MIN_FUZZY_LEN {
                self.edit_pass(&ix, extras, w, &mut marks)?;
            }
            if marks.touched.is_empty() {
                return Ok(Vec::new());
            }
            match &mut cand {
                None => {
                    for &d in &marks.touched {
                        total[d as usize] = i32::from(marks.mark[d as usize]) - 1;
                    }
                    cand = Some(marks.touched.clone());
                }
                Some(c) => c.retain(|&d| {
                    let m = i32::from(marks.mark[d as usize]);
                    if m > 0 {
                        total[d as usize] += m - 1;
                    }
                    m > 0
                }),
            }
            for &d in &marks.touched {
                marks.mark[d as usize] = 0;
            }
            if cand.as_ref().is_some_and(Vec::is_empty) {
                return Ok(Vec::new());
            }
        }

        let joined = words.join(" ");
        let (a, b) = (q_norm.as_bytes(), joined.as_bytes());
        let q_year: i64 = if q_year.is_empty() {
            0
        } else {
            q_year.parse().map_err(|_| "year")?
        };
        // Score s is a multiple of 0.5: 2s in whole numbers, best first, then position.
        let mut keyed: Vec<(i64, u32)> = Vec::new();
        for d in cand.unwrap_or_default() {
            let entry = raw[d as usize];
            let (rel, year) = if entry & EXTRA_BIT != 0 {
                let (norm, year) = extras
                    .norm_year(entry & !EXTRA_BIT)
                    .ok_or("an item of a changed list")?;
                (relation(norm.as_bytes(), a, b), year)
            } else {
                (
                    relation(&ix.title(entry)?, a, b),
                    ix.cat.num(&ix.year, entry as usize)? as i64,
                )
            };
            let mut s2 = i64::from(total[d as usize]) * 20 + 2 * BONUS[(rel & 3) as usize];
            if q_year != 0 && year == q_year {
                s2 += 600;
            }
            s2 -= rel >> 2;
            keyed.push((-s2, d));
        }
        keyed.sort_unstable();
        Ok(keyed.into_iter().map(|(_, d)| d).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_changed::Changed;
    use crate::catalog_file::Tiers;
    use serde_json::Value;
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn normalizes_as_node_does() {
        assert_eq!(normalize("  Spider-Man!! "), "spider man");
        assert_eq!(
            normalize("Fast & Furious 9 (2021)"),
            "fast and furious 9 2021"
        );
        assert_eq!(normalize("Don't Look Up"), "dont look up");
        assert_eq!(normalize("a&b"), "a and b");
        assert_eq!(normalize("&"), "and");
        assert_eq!(normalize("!!!"), "");
        let text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/search-fold.json"),
        )
        .unwrap();
        let names: Vec<(String, String)> = serde_json::from_str(&text).unwrap();
        assert!(names.len() > 2000);
        for (name, want) in names {
            assert_eq!(normalize(&name), want, "{name:?}");
        }
        assert!(is_year("1917") && is_year("2012") && !is_year("1817") && !is_year("20120"));
    }

    #[test]
    fn edits_are_one_away() {
        let edits = edits_one(b"ab");
        assert!(edits.contains(&b"a".to_vec()) && edits.contains(&b"ba".to_vec()));
        assert!(edits.contains(&b"ac".to_vec()) && edits.contains(&b"abc".to_vec()));
        assert!(edits.contains(&b"xab".to_vec()));
    }

    /// Every case Node recorded, under the file alone and under the block cache: the same
    /// positions in the same order, and the cases Node keeps are left to Node.
    #[test]
    fn ranks_as_node_does() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("catalog-search.json")).unwrap(),
        )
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
            let (mut answered, mut kept, mut with_extras) = (0, 0, 0);
            for v in data["views"].as_array().unwrap() {
                // Refs of the changed lists' items are negative: item -1 - ref of the lists in order.
                let raw: Vec<u32> = v["raw"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|e| {
                        let e = e.as_i64().unwrap();
                        if e < 0 {
                            EXTRA_BIT | (-1 - e) as u32
                        } else {
                            e as u32
                        }
                    })
                    .collect();
                let mut extras = ExtraSet::default();
                for list in v["changed"].as_array().map_or(&[][..], Vec::as_slice) {
                    let parsed = Changed::parse(list.as_str().unwrap(), v["type"] == "series")
                        .expect("a recorded changed list");
                    extras.push(Arc::new(parsed)).unwrap();
                }
                let non_ascii = v["nonAscii"].as_bool() == Some(true);
                let view = SearchView::new(&cat, &raw, &extras);
                for c in v["cases"].as_array().unwrap() {
                    let query = c["query"].as_str().unwrap();
                    let got = view.search(&cat, &raw, &extras, query);
                    if c["node"].as_bool() == Some(true) || non_ascii {
                        assert_eq!(got, None, "{} {query:?}", v["type"]);
                        kept += 1;
                        continue;
                    }
                    let want: Vec<u32> = c["positions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|p| p.as_u64().unwrap() as u32)
                        .collect();
                    assert_eq!(
                        got,
                        Some(want),
                        "{} {} {query:?} {t:?}",
                        v["type"],
                        v["name"]
                    );
                    answered += 1;
                    if !extras.parts().is_empty() {
                        with_extras += 1;
                    }
                }
            }
            assert!(
                answered >= 70 && with_extras >= 1500,
                "{t:?}: {answered} answered ({with_extras} over changed lists), {kept} left to Node"
            );
        }
    }
}
