//! My Library (the NAS or Jellyfin titles) in the catalog's answers, as Node's
//! src/content/library/catalog.ts gives it: its lists and searches (`category=local`, and first
//! among the results of every search), a title's files (`movieId=L5`), one file (`LF7`), a
//! show's seasons and episodes, and the label a version picker shows. Play links stay with Node.
//! rust/tests/cases/local-titles.json is recorded from Node's own routes.
//!
//! Held in memory per kind (`Titles`): the ids in list order, and what a search reads of each
//! (its normalized title, its year), about 40 bytes a title. Whether that is still so is asked of
//! SQLite's data_version; when anything was written since, of the counts and latest change of the
//! three tables it comes from. Everything shown is read from the database for the page's 14.
//!
//! A search goes over the titles one by one: they are few (thousands), so searchIndex.ts's
//! vocabulary would cost more memory than it saves time. The same words match, and the same score
//! orders them.
//!
//! Left to Node (None): an episode list whose TMDB season is not stored yet (Node fetches it,
//! `season_missing`), a language tag with a region ("pt-BR"), an episode file without an episode
//! number, and stored values of a type or form Node would read another way.

use crate::catalog_changed::cached_text;
use crate::catalog_page::{Cell, ImageCtx, Kind, js_number, json_str, proxied_image_url, raw_str};
use crate::catalog_search::{MIN_FUZZY_LEN, STOP_WORDS, is_year, normalize};
use crate::home_names;
use crate::js_json::{JsObject, falsy, restringify};
use crate::left_to_node::why;
use crate::local_art::{marker, with_art_urls};
use crate::settings::js_trim;
use crate::time::parse_sequelize_date;
use crate::title_clean::{compile, exact};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Row};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

/// metaEnrichment.ts LOCAL_CATEGORY.
pub(crate) const CATEGORY: &str = "local";
const CATEGORY_JSON: &str = "\"local\"";
/// itemsPerApiPage.
const PER_PAGE: usize = 14;
/// Longer ids are no ids of ours, and past what JavaScript holds exactly.
const MAX_DIGITS: usize = 15;

// ── ids and requests ───────────────────────────────────────────────────────────

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// catalog.ts isLocalTitleId.
pub(crate) fn is_title_id(id: &str) -> bool {
    id.strip_prefix('L').is_some_and(digits)
}

/// The number after `prefix`, written as Node writes it back.
fn number_after(text: &str, prefix: &str) -> Option<i64> {
    let number = text.strip_prefix(prefix)?;
    let plain = digits(number)
        && number.len() <= MAX_DIGITS
        && (number.len() == 1 || !number.starts_with('0'));
    plain.then(|| number.parse().ok()).flatten()
}

/// A request that only My Library answers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ask {
    /// `category=local`: a page of the list, or of a search in it.
    Page,
    /// `movies?movieId=L5`: a title's files.
    Files(i64),
    /// `movies?movieId=L5&episodeId=LF7`: one file of a show.
    EpisodeFile { title: i64, file: i64 },
    /// `movies?movieId=LF7`: a file asked for as a title.
    File(i64),
    /// `series?movieId=L5`.
    Seasons(i64),
    /// `series?movieId=L5&seasonId=L5S2`; no season: an id that is not one of ours.
    Episodes { title: i64, season: Option<i64> },
}

impl Ask {
    /// The routes' own order of checks (movies.ts, series.ts). Some(None): not My Library's.
    pub(crate) fn read(kind: Kind, given: &BTreeMap<&str, String>) -> Option<Option<Ask>> {
        let value = |key: &str| given.get(key).map_or("", String::as_str);
        let movie = value("movieId");
        if movie.starts_with('L') {
            return Some(Some(match kind {
                Kind::Movie if movie.starts_with("LF") => Ask::File(number_after(movie, "LF")?),
                Kind::Movie => {
                    let title = number_after(movie, "L")?;
                    match value("episodeId") {
                        "" | "0" => Ask::Files(title),
                        file => Ask::EpisodeFile {
                            title,
                            file: number_after(file, "LF")?,
                        },
                    }
                }
                Kind::Series => {
                    let title = number_after(movie, "L")?;
                    match value("seasonId") {
                        "" | "0" => Ask::Seasons(title),
                        season => Ask::Episodes {
                            title,
                            season: season_of(season)?,
                        },
                    }
                }
            }));
        }
        if value("category") == CATEGORY {
            return matches!(movie, "" | "0").then_some(Some(Ask::Page));
        }
        Some(None)
    }
}

/// The season number in "L5S2"; Some(None) for a provider's season id, which no local show has.
fn season_of(id: &str) -> Option<Option<i64>> {
    if digits(id) && id.bytes().any(|b| b != b'0') {
        return Some(None);
    }
    let (title, season) = id.strip_prefix('L')?.split_once('S')?;
    let ours = digits(title) && digits(season) && season.len() <= MAX_DIGITS;
    ours.then(|| season.parse().ok().map(Some)).flatten()
}

// ── the lists and their search ─────────────────────────────────────────────────

/// The titles of one kind that have a file, newest first.
#[derive(Default)]
struct Titles {
    ids: Vec<i64>,
    /// Every title's normalizeText, one after the other, and where each ends.
    text: String,
    ends: Vec<u32>,
    /// The year in the title's row (its first four characters), 0 when they are not a number.
    years: Vec<u16>,
}

/// COUNT, latest change and TOTAL(id) of what a list comes from.
type Print = [(i64, Option<String>, f64); 3];

#[derive(Default)]
struct Kept {
    /// SQLite's data_version when the prints were last compared.
    looked_at: Option<i64>,
    print: Option<Print>,
    titles: Titles,
}

/// Both lists, for one connection: its data_version says when to look again.
#[derive(Default)]
pub(crate) struct Library {
    movies: Kept,
    series: Kept,
}

impl Library {
    fn titles(&mut self, conn: &Connection, kind: Kind) -> Option<&Titles> {
        let kept = match kind {
            Kind::Movie => &mut self.movies,
            Kind::Series => &mut self.series,
        };
        let version: i64 = conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .ok()?;
        if kept.looked_at != Some(version) {
            let print = print_of(conn, kind).ok()?;
            if kept.print.as_ref() != Some(&print) {
                kept.looked_at = None;
                kept.print = None;
                kept.titles = Titles::default(); // the old list goes first
                kept.titles = Titles::load(conn, kind)?;
                kept.print = Some(print);
            }
            kept.looked_at = Some(version);
        }
        Some(&kept.titles)
    }

    /// catalog.ts localSearch: the matches of a search of the whole catalog.
    pub(crate) fn matches(
        &mut self,
        conn: &Connection,
        kind: Kind,
        query: &str,
    ) -> Option<Vec<i64>> {
        let titles = self.titles(conn, kind)?;
        if titles.ids.is_empty() || js_trim(query).is_empty() {
            return Some(Vec::new());
        }
        Some(titles.search(query))
    }

    /// catalog.ts localMoviesPage / localSeriesPage: how many titles the list or the search has,
    /// and this page's.
    pub(crate) fn page(
        &mut self,
        conn: &Connection,
        kind: Kind,
        page: usize,
        search: Option<&str>,
    ) -> Option<(usize, Vec<JsObject>)> {
        let titles = self.titles(conn, kind)?;
        let offset = (page - 1) * PER_PAGE;
        let cut =
            |ids: &[i64]| -> Vec<i64> { ids.iter().skip(offset).take(PER_PAGE).copied().collect() };
        let (total, ids) = match search {
            None => (titles.ids.len(), cut(&titles.ids)),
            Some(query) => {
                let found = titles.search(query);
                (found.len(), cut(&found))
            }
        };
        Some((total, items(conn, kind, &ids)?))
    }
}

/// `movie_L` and what comes after every id that starts so.
const fn meta_range(kind: Kind) -> [&'static str; 2] {
    match kind {
        Kind::Movie => ["movie_L", "movie_M"],
        Kind::Series => ["series_L", "series_M"],
    }
}

fn kind_text(kind: Kind) -> &'static str {
    crate::catalog_all::kind(kind == Kind::Series)
}

/// catalog.ts localContentId.
fn content_id(kind: Kind, id: i64) -> String {
    format!("{}_L{id}", kind_text(kind))
}

fn print_of(conn: &Connection, kind: Kind) -> rusqlite::Result<Print> {
    let read = |r: &Row| -> rusqlite::Result<(i64, Option<String>, f64)> {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    };
    Ok([
        conn.prepare_cached(
            "SELECT COUNT(*), MAX(updatedAt), TOTAL(id) FROM local_items WHERE kind = ?1 AND missingSince IS NULL",
        )?
        .query_row([kind_text(kind)], read)?,
        conn.prepare_cached(
            "SELECT COUNT(*), MAX(updatedAt), TOTAL(id) FROM media_files WHERE missingSince IS NULL",
        )?
        .query_row([], read)?,
        conn.prepare_cached(
            "SELECT COUNT(*), MAX(updatedAt), TOTAL(rowid) FROM content_meta WHERE id >= ?1 AND id < ?2",
        )?
        .query_row(meta_range(kind), read)?,
    ])
}

fn cell(row: &Row, i: usize) -> Option<Cell> {
    row.get_ref(i).ok().and_then(Cell::of)
}

static NULL: Cell = Cell::Null;

/// `String(v ?? "")` of a stored value.
fn plain(cell: &Cell) -> Option<String> {
    match cell {
        Cell::Null => Some(String::new()),
        Cell::Text(s) => Some(s.clone()),
        number => number.json(),
    }
}

/// `a || b || c`: the first truthy value, else the last.
fn first<'a>(values: &[&'a Cell]) -> &'a Cell {
    values
        .iter()
        .find(|c| c.truthy())
        .or(values.last())
        .copied()
        .unwrap_or(&NULL)
}

impl Titles {
    /// localMovieList / localSeriesList: present titles with a present file, newest first.
    fn load(conn: &Connection, kind: Kind) -> Option<Titles> {
        let mut statement = conn
            .prepare_cached(
                "SELECT i.id, m.trimmedName, m.name, i.name, m.year, i.year FROM local_items i
                 LEFT JOIN content_meta m ON m.id = ?2 || i.id
                 WHERE i.kind = ?1 AND i.missingSince IS NULL
                   AND EXISTS (SELECT 1 FROM media_files f WHERE f.itemId = i.id AND f.missingSince IS NULL)
                 ORDER BY i.createdAt DESC",
            )
            .ok()?;
        let mut rows = statement
            .query([kind_text(kind), meta_range(kind)[0]])
            .ok()?;
        let mut titles = Titles::default();
        while let Some(row) = rows.next().ok()? {
            let c = |i| cell(row, i);
            let name = plain(first(&[&c(1)?, &c(2)?, &c(3)?]))?;
            let year = plain(first(&[&c(4)?, &c(5)?]))?;
            titles.ids.push(row.get(0).ok()?);
            titles.text.push_str(&normalize(&name));
            titles.ends.push(u32::try_from(titles.text.len()).ok()?);
            let year: String = year.chars().take(4).collect();
            let year = Some(year).filter(|y| y.len() == 4 && digits(y));
            titles.years.push(year.map_or(Some(0), |y| y.parse().ok())?);
        }
        titles.ids.shrink_to_fit();
        titles.text.shrink_to_fit();
        titles.ends.shrink_to_fit();
        titles.years.shrink_to_fit();
        Some(titles)
    }

    fn norms(&self) -> impl Iterator<Item = &str> {
        let starts = std::iter::once(0).chain(self.ends.iter().copied());
        starts
            .zip(&self.ends)
            .map(move |(from, to)| &self.text[from as usize..*to as usize])
    }

    /// searchIndex.ts SearchIndex.search: the matching ids, best first; a query without a letter
    /// or digit gives them all.
    fn search(&self, query: &str) -> Vec<i64> {
        let q_norm = normalize(query);
        let all: Vec<&str> = q_norm.split(' ').filter(|w| !w.is_empty()).collect();
        if all.is_empty() {
            return self.ids.clone();
        }
        let q_year = all.iter().copied().find(|w| is_year(w)).unwrap_or("");
        let mut words: Vec<&str> = all.iter().copied().filter(|w| *w != q_year).collect();
        let meaningful: Vec<&str> = words
            .iter()
            .copied()
            .filter(|w| !STOP_WORDS.contains(w))
            .collect();
        if !meaningful.is_empty() {
            words = meaningful;
        }
        if words.is_empty() {
            words = all;
        }
        // Every word must match; one edit away counts only when no title at all has the word.
        let mut score: Vec<Option<i64>> = vec![Some(0); self.ids.len()];
        for w in &words {
            let mut found: Vec<i64> = self.norms().map(|norm| prefix_quality(norm, w)).collect();
            if w.len() >= MIN_FUZZY_LEN && found.iter().all(|q| *q == 0) {
                found = self
                    .norms()
                    .map(|norm| i64::from(near(norm, w.as_bytes())))
                    .collect();
            }
            for (s, q) in score.iter_mut().zip(found) {
                *s = s.filter(|_| q > 0).map(|s| s + (q - 1) * 20);
            }
        }
        let joined = words.join(" ");
        let year: u16 = q_year.parse().unwrap_or(0);
        // Twice Node's score, which has halves.
        let mut ranked: Vec<(i64, usize)> = Vec::new();
        for (i, (score, norm)) in score.into_iter().zip(self.norms()).enumerate() {
            let Some(mut s) = score else { continue };
            if norm == q_norm || norm == joined {
                s += 2000;
            } else if norm.starts_with(&joined) {
                s += 1000;
            } else if norm.contains(&joined) {
                s += 400;
            }
            if year != 0 && self.years[i] == year {
                s += 600;
            }
            ranked.push((s - norm.len() as i64, i));
        }
        ranked.sort_unstable_by_key(|(s, i)| (Reverse(*s), *i));
        ranked.into_iter().map(|(_, i)| self.ids[i]).collect()
    }
}

/// How well `w` starts a word of a title, or two neighbouring words written as one: 3 the whole
/// word, 2 its beginning, 0 not.
fn prefix_quality(norm: &str, w: &str) -> i64 {
    let mut best = 0;
    let mut before: Option<&str> = None;
    for word in norm.split(' ') {
        if word.starts_with(w) {
            best = best.max(if word.len() == w.len() { 3 } else { 2 });
        }
        if let Some(before) = before
            && let Some(rest) = w.strip_prefix(before)
            && !rest.is_empty()
            && word.starts_with(rest)
        {
            best = best.max(if word.len() == rest.len() { 3 } else { 2 });
        }
        if best == 3 {
            break;
        }
        before = Some(word);
    }
    best
}

/// Whether a word of a title, or two neighbouring ones joined, is one edit from `w`
/// (searchIndex.ts fuzzyTerms: only words of three letters or more are looked up).
fn near(norm: &str, w: &[u8]) -> bool {
    let mut joined: Vec<u8> = Vec::new();
    let mut before: &[u8] = b"";
    for word in norm.split(' ').map(str::as_bytes) {
        if !before.is_empty() {
            joined.clear();
            joined.extend_from_slice(before);
            joined.extend_from_slice(word);
            if one_edit(w, &joined) {
                return true;
            }
        }
        if word.len() >= MIN_FUZZY_LEN - 1 && one_edit(w, word) {
            return true;
        }
        before = word;
    }
    false
}

/// searchIndex.ts editsOne: whether one letter less, more or other, or two neighbours swapped,
/// makes `term` of `w`. Never asked for equal words.
fn one_edit(w: &[u8], term: &[u8]) -> bool {
    let same = w.iter().zip(term).take_while(|(a, b)| a == b).count();
    let (a, b) = (&w[same..], &term[same..]);
    match w.len().abs_diff(term.len()) {
        0 => match (a, b) {
            ([_, a @ ..], [_, b @ ..]) if a == b => true,
            ([a1, a2, a @ ..], [b1, b2, b @ ..]) => a1 == b2 && a2 == b1 && a == b,
            _ => false,
        },
        1 if w.len() > term.len() => a[1..] == *b,
        1 => *a == b[1..],
        _ => false,
    }
}

// ── titles as list items ───────────────────────────────────────────────────────

/// A row of content_meta, by the names in META.
struct Meta(Vec<Cell>);

const META: [&str; 17] = [
    "name",
    "trimmedName",
    "year",
    "poster",
    "backdrop",
    "backdropHd",
    "overview",
    "cast",
    "director",
    "tagline",
    "ageRating",
    "runtime",
    "studios",
    "collection",
    "writers",
    "premiered",
    "logo",
];

impl Meta {
    /// NULL also where the title has no row (`meta?.x`).
    fn get<'a>(meta: Option<&'a Meta>, name: &str) -> &'a Cell {
        meta.zip(META.iter().position(|m| *m == name))
            .and_then(|(m, i)| m.0.get(i))
            .unwrap_or(&NULL)
    }
}

fn in_list(n: usize) -> String {
    vec!["?"; n].join(", ")
}

fn metas(conn: &Connection, ids: &[String]) -> Option<HashMap<String, Meta>> {
    let columns: Vec<String> = META.iter().map(|m| format!("`{m}`")).collect();
    let sql = format!(
        "SELECT id, {} FROM content_meta WHERE id IN ({})",
        columns.join(", "),
        in_list(ids.len())
    );
    let mut statement = conn.prepare(&sql).ok()?;
    let mut rows = statement.query(rusqlite::params_from_iter(ids)).ok()?;
    let mut out = HashMap::new();
    while let Some(row) = rows.next().ok()? {
        let cells = (1..=META.len())
            .map(|i| cell(row, i))
            .collect::<Option<_>>()?;
        out.insert(row.get(0).ok()?, Meta(cells));
    }
    Some(out)
}

/// Each title's genres, joined as the apps show them.
fn genres(conn: &Connection, ids: &[String]) -> Option<HashMap<String, String>> {
    let sql = format!(
        "SELECT contentId, value FROM content_genres WHERE contentId IN ({}) ORDER BY rowid",
        in_list(ids.len())
    );
    let mut statement = conn.prepare(&sql).ok()?;
    let mut rows = statement.query(rusqlite::params_from_iter(ids)).ok()?;
    let mut lists: HashMap<String, Vec<String>> = HashMap::new();
    while let Some(row) = rows.next().ok()? {
        let value = plain(&cell(row, 1)?)?;
        lists.entry(row.get(0).ok()?).or_default().push(value);
    }
    let join = |(id, list): (String, Vec<String>)| (id, list.join(", "));
    Some(lists.into_iter().map(join).collect())
}

/// A file, with what every answer reads of it.
struct File {
    id: i64,
    item: i64,
    height: Cell,
    version_label: Cell,
    hdr: Cell,
    duration: Cell,
    container: Cell,
}

const FILE: &str = "id, itemId, height, versionLabel, hdr, duration, container";

impl File {
    fn read(row: &Row) -> Option<File> {
        Some(File {
            id: row.get(0).ok()?,
            item: row.get(1).ok()?,
            height: cell(row, 2)?,
            version_label: cell(row, 3)?,
            hdr: cell(row, 4)?,
            duration: cell(row, 5)?,
            container: cell(row, 6)?,
        })
    }

    /// `f.height ?? 0`.
    fn tall(&self) -> Option<f64> {
        Some(self.height.number()?.unwrap_or(0.0))
    }

    /// `duration ? Math.round(duration / 60) : undefined`, in whole minutes.
    fn minutes(&self) -> Option<Option<i64>> {
        let Some(seconds) = self.duration.number()?.filter(|s| *s != 0.0) else {
            return Some(None);
        };
        let minutes = seconds / 60.0;
        if !(0.0..1e12).contains(&minutes) {
            return None;
        }
        let up = i64::from(minutes.fract() >= 0.5);
        Some(Some(minutes.floor() as i64 + up))
    }

    /// catalog.ts qualityLabel, its parts.
    fn quality(&self) -> Option<Vec<String>> {
        const SIZES: [&str; 9] = [
            "2160p", "4k", "uhd", "1080p", "1080i", "720p", "576p", "480p", "sd",
        ];
        let text = |c: &Cell| match c {
            Cell::Null => Some(None),
            Cell::Text(s) => Some(Some(s.clone()).filter(|s| !s.is_empty())),
            _ => None,
        };
        let is = |label: &str, sizes: &[&str]| sizes.iter().any(|s| label.eq_ignore_ascii_case(s));
        let label = text(&self.version_label)?;
        let (named, custom) = match label {
            Some(label) if is(&label, &SIZES) => (Some(label), None),
            label => (None, label),
        };
        let tall = self.tall()?;
        let size = if tall != 0.0 {
            Some(match tall {
                h if h >= 1800.0 => "4K".to_string(),
                h if h >= 1000.0 => "1080p".into(),
                h if h >= 700.0 => "720p".into(),
                _ => "SD".into(),
            })
        } else {
            named.map(|n| if is(&n, &SIZES[..3]) { "4K".into() } else { n })
        };
        Some(
            [custom, size, text(&self.hdr)?]
                .into_iter()
                .flatten()
                .collect(),
        )
    }

    fn quality_label(&self) -> Option<String> {
        Some(self.quality()?.join(" · "))
    }

    /// The version shown in pickers.
    fn variant(&self) -> Option<String> {
        let label = self.quality_label()?;
        Some(if label.is_empty() {
            "Local file".into()
        } else {
            label
        })
    }
}

/// The tallest file, the first of equals (Node's `>`).
fn best(files: &[File]) -> Option<Option<&File>> {
    let mut best: Option<(f64, &File)> = None;
    for f in files {
        let tall = f.tall()?;
        if best.is_none_or(|(b, _)| tall > b) {
            best = Some((tall, f));
        }
    }
    Some(best.map(|(_, f)| f))
}

/// itemsWithMeta / seriesWithMeta: these titles in this order as list items, less those without
/// a file. The keys are Node's, in its order, the undefined ones too: a later change keeps their
/// place.
pub(crate) fn items(conn: &Connection, kind: Kind, ids: &[i64]) -> Option<Vec<JsObject>> {
    if ids.is_empty() {
        return Some(Vec::new());
    }
    let marks = in_list(ids.len());
    let mut files: HashMap<i64, Vec<File>> = HashMap::new();
    let mut with_file: HashSet<i64> = HashSet::new();
    if kind == Kind::Movie {
        let sql = format!(
            "SELECT {FILE} FROM media_files WHERE itemId IN ({marks}) AND missingSince IS NULL ORDER BY rowid"
        );
        let mut statement = conn.prepare(&sql).ok()?;
        let mut rows = statement.query(rusqlite::params_from_iter(ids)).ok()?;
        while let Some(row) = rows.next().ok()? {
            let file = File::read(row)?;
            files.entry(file.item).or_default().push(file);
        }
        with_file.extend(files.keys());
    } else {
        let sql = format!(
            "SELECT DISTINCT itemId FROM media_files WHERE itemId IN ({marks}) AND missingSince IS NULL"
        );
        let mut statement = conn.prepare(&sql).ok()?;
        let mut rows = statement.query(rusqlite::params_from_iter(ids)).ok()?;
        while let Some(row) = rows.next().ok()? {
            with_file.insert(row.get(0).ok()?);
        }
    }
    let sql = format!("SELECT id, name, year, createdAt FROM local_items WHERE id IN ({marks})");
    let mut statement = conn.prepare(&sql).ok()?;
    let mut rows = statement.query(rusqlite::params_from_iter(ids)).ok()?;
    let mut own: HashMap<i64, [Cell; 3]> = HashMap::new();
    while let Some(row) = rows.next().ok()? {
        own.insert(
            row.get(0).ok()?,
            [cell(row, 1)?, cell(row, 2)?, cell(row, 3)?],
        );
    }
    let content_ids: Vec<String> = ids.iter().map(|id| content_id(kind, *id)).collect();
    let metas = metas(conn, &content_ids)?;
    let genres = genres(conn, &content_ids)?;
    let mut out = Vec::with_capacity(ids.len());
    for (id, content_id) in ids.iter().zip(&content_ids) {
        let Some([name, year, created]) = own.get(id).filter(|_| with_file.contains(id)) else {
            continue;
        };
        let meta = metas.get(content_id);
        let of = |name: &str| Meta::get(meta, name);
        let name = first(&[of("trimmedName"), of("name"), name]).json()?;
        let Cell::Text(created) = created else {
            return None;
        };
        let added = parse_sequelize_date(created)? / 1000;
        let title_id = format!("\"L{id}\"");
        let genres = genres.get(content_id).filter(|g| !g.is_empty());
        let movie = kind == Kind::Movie;
        let best = match files.get(id) {
            Some(files) => best(files)?,
            None => None,
        };
        let mut o = JsObject::from_js("{}")?;
        o.set("id", Some(title_id.clone()));
        o.set(
            if movie { "stream_id" } else { "series_id" },
            Some(title_id),
        );
        o.set("num", Some(id.to_string()));
        o.set("name", Some(name.clone()));
        o.set("title", Some(name));
        if movie {
            o.set("stream_type", Some("\"movie\"".into()));
        }
        o.set("category_id", Some(CATEGORY_JSON.into()));
        o.set("year", first(&[of("year"), year]).or_undefined()?);
        o.set("added", Some(added.to_string()));
        o.set("screenshot_uri", of("poster").or_undefined()?);
        o.set("backdrop_path", of("backdrop").or_undefined()?);
        o.set("backdrop_hd_path", of("backdropHd").or_undefined()?);
        o.set("description", of("overview").or_undefined()?);
        o.set("actors", of("cast").or_undefined()?);
        o.set("director", of("director").or_undefined()?);
        o.set("genres_str", genres.map(|g| json_str(g)));
        if let Some(best) = best {
            o.set("duration", best.minutes()?.map(|m| m.to_string()));
            o.set("container_extension", best.container.or_undefined()?);
        }
        o.set("is_series", Some(u8::from(!movie).to_string()));
        o.set("is_local", Some("1".into()));
        if let Some(best) = best {
            o.set("quality", Some(json_str(&best.quality_label()?)));
        }
        o.set("tagline", of("tagline").or_undefined()?);
        o.set("rating_mpaa", of("ageRating").or_undefined()?);
        o.set("runtime", of("runtime").or_undefined()?);
        o.set("studios", of("studios").or_undefined()?);
        if movie {
            o.set("collection", of("collection").or_undefined()?);
            o.set("writers", of("writers").or_undefined()?);
        }
        o.set("premiered", of("premiered").or_undefined()?);
        o.set("logo_path", of("logo").or_undefined()?);
        out.push(o);
    }
    Some(out)
}

// ── JSON columns ───────────────────────────────────────────────────────────────

/// `f.audioTracks ?? []` and the like.
fn list(cell: &Cell) -> Option<Vec<Value>> {
    match cell {
        Cell::Null => Some(Vec::new()),
        Cell::Text(text) => match serde_json::from_str(text).ok()? {
            Value::Null => Some(Vec::new()),
            Value::Array(list) => Some(list),
            _ => None,
        },
        _ => None,
    }
}

/// JSON.stringify of a plain value; None for the ones this could write another way.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("null".into()),
        Value::Bool(b) => Some(b.to_string()),
        Value::String(s) => Some(json_str(s)),
        Value::Number(n) => Cell::Int(n.as_i64()?).json(),
        _ => None,
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

/// The tracks an item lists: audio, or the subtitles inside the file and beside it.
fn tracks(audio: &Cell, embedded: &Cell, beside: &Cell) -> Option<[String; 2]> {
    // `value ?? null`, and a value as it is (`undefined` leaves the key out).
    let or_null = |t: &Value, key: &str| match t.get(key) {
        None => Some("null".to_string()),
        Some(v) => scalar(v),
    };
    let as_is = |t: &Value, key: &str| match t.get(key) {
        None => Some(None),
        Some(v) => scalar(v).map(Some),
    };
    let object = |fields: [(&str, Option<String>); 4]| -> String {
        let fields: Vec<String> = fields
            .into_iter()
            .filter_map(|(key, value)| Some(format!("\"{key}\":{}", value?)))
            .collect();
        format!("{{{}}}", fields.join(","))
    };
    let mut audio_out = Vec::new();
    for t in list(audio)? {
        t.as_object()?;
        audio_out.push(object([
            ("language", Some(or_null(&t, "language")?)),
            ("codec", as_is(&t, "codec")?),
            ("channels", Some(or_null(&t, "channels")?)),
            ("title", Some(or_null(&t, "title")?)),
        ]));
    }
    let mut subtitles = Vec::new();
    for t in list(embedded)? {
        t.as_object()?;
        subtitles.push(object([
            ("language", Some(or_null(&t, "language")?)),
            ("codec", as_is(&t, "codec")?),
            ("forced", Some(truthy(t.get("forced")).to_string())),
            ("embedded", Some("true".into())),
        ]));
    }
    for s in list(beside)? {
        s.as_object()?;
        subtitles.push(object([
            ("language", as_is(&s, "language")?),
            ("codec", as_is(&s, "format")?),
            ("forced", as_is(&s, "forced")?),
            ("embedded", Some("false".into())),
        ]));
    }
    let array = |parts: Vec<String>| format!("[{}]", parts.join(","));
    Some([array(audio_out), array(subtitles)])
}

// ── a title's files ────────────────────────────────────────────────────────────

/// localTitleFiles: every file of a title, best first, as playable items.
fn title_files(conn: &Connection, id: i64) -> Option<Vec<(i64, JsObject)>> {
    // The title's row as a movie's, whatever it is.
    let Some(base) = items(conn, Kind::Movie, &[id])?.pop() else {
        return Some(Vec::new());
    };
    let sql = format!(
        "SELECT {FILE}, audioTracks, subtitleTracks, sidecars FROM media_files WHERE itemId = ?1 AND missingSince IS NULL ORDER BY rowid"
    );
    let mut statement = conn.prepare_cached(&sql).ok()?;
    let mut rows = statement.query([id]).ok()?;
    let mut files: Vec<((f64, u8), File, [String; 2])> = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let file = File::read(row)?;
        // catalog.ts RES_ORDER, by the exact label.
        let by_name = match &file.version_label {
            Cell::Text(l) => match l.as_str() {
                "2160p" => 4,
                "1080p" => 3,
                "720p" => 2,
                "SD" => 1,
                _ => 0,
            },
            _ => 0,
        };
        let tracks = tracks(&cell(row, 7)?, &cell(row, 8)?, &cell(row, 9)?)?;
        files.push(((file.tall()?, by_name), file, tracks));
    }
    files.sort_by(|(a, ..), (b, ..)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = Vec::with_capacity(files.len());
    for (_, file, [audio, subtitles]) in files {
        let mut o = base.clone();
        let file_id = format!("\"LF{}\"", file.id);
        o.set("id", Some(file_id.clone()));
        o.set("stream_id", Some(file_id));
        o.set("variantLabel", Some(json_str(&file.variant()?)));
        if let Some(minutes) = file.minutes()? {
            o.set("duration", Some(minutes.to_string()));
        }
        o.set("container_extension", file.container.or_undefined()?);
        o.set("audio_tracks", Some(audio));
        o.set("subtitle_tracks", Some(subtitles));
        out.push((file.id, o));
    }
    Some(out)
}

/// The title a present file belongs to (`MediaFile.findByPk`, less a missing one).
fn title_of_file(conn: &Connection, file: i64) -> Option<Option<i64>> {
    conn.prepare_cached("SELECT itemId FROM media_files WHERE id = ?1 AND missingSince IS NULL")
        .ok()?
        .query_row([file], |r| r.get(0))
        .optional()
        .ok()
}

// ── shows ──────────────────────────────────────────────────────────────────────

/// A file of a show with its episode.
struct Episode {
    file: File,
    season: i64,
    number: i64,
    /// The last episode of a file that holds several.
    last: Option<i64>,
    title: Cell,
    nfo: Cell,
    thumb: Cell,
    changed_ms: Cell,
    tracks: [Cell; 3],
}

/// One show's files that are episodes, in stored order.
fn episodes_where(conn: &Connection, condition: &str, id: i64) -> Option<Vec<Episode>> {
    let sql = format!(
        "SELECT {FILE}, season, episode, episodeEnd, episodeTitle, nfo, thumb, mtimeMs, audioTracks, subtitleTracks, sidecars
         FROM media_files WHERE {condition} AND missingSince IS NULL AND episode IS NOT NULL ORDER BY rowid"
    );
    let mut statement = conn.prepare_cached(&sql).ok()?;
    let mut rows = statement.query([id]).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        out.push(Episode {
            file: File::read(row)?,
            season: row.get::<_, Option<i64>>(7).ok()?.unwrap_or(1),
            number: row.get(8).ok()?,
            last: row.get(9).ok()?,
            title: cell(row, 10)?,
            nfo: cell(row, 11)?,
            thumb: cell(row, 12)?,
            changed_ms: cell(row, 13)?,
            tracks: [cell(row, 14)?, cell(row, 15)?, cell(row, 16)?],
        });
    }
    Some(out)
}

/// catalog.ts episodeFiles: the best file of each episode, by season and episode.
fn episode_files(conn: &Connection, show: i64) -> Option<Vec<Episode>> {
    let mut best: BTreeMap<(i64, i64), (f64, Episode)> = BTreeMap::new();
    for e in episodes_where(conn, "itemId = ?1", show)? {
        let tall = e.file.tall()?;
        let key = (e.season, e.number);
        if best.get(&key).is_none_or(|(b, _)| tall > *b) {
            best.insert(key, (tall, e));
        }
    }
    Some(best.into_values().map(|(_, e)| e).collect())
}

fn show_kind(conn: &Connection, id: i64) -> Option<Option<Option<String>>> {
    conn.prepare_cached("SELECT kind FROM local_items WHERE id = ?1")
        .ok()?
        .query_row([id], |r| r.get(0))
        .optional()
        .ok()
}

/// catalog.ts localSeasons.
fn seasons(conn: &Connection, id: i64) -> Option<Vec<JsObject>> {
    if show_kind(conn, id)?.flatten().as_deref() != Some("series") {
        return Some(Vec::new());
    }
    let show = items(conn, Kind::Series, &[id])?.pop();
    let poster = show
        .as_ref()
        .and_then(|s| s.get("screenshot_uri"))
        .map(String::from);
    // Specials (season 0) last.
    let mut by_season: BTreeMap<(bool, i64), Vec<String>> = BTreeMap::new();
    for e in episode_files(conn, id)? {
        by_season
            .entry((e.season == 0, e.season))
            .or_default()
            .push(e.number.to_string());
    }
    let mut out = Vec::with_capacity(by_season.len());
    for ((_, n), numbers) in by_season {
        let name = if n == 0 {
            "Specials".to_string()
        } else {
            format!("Season {n}")
        };
        let mut o = JsObject::from_js("{}")?;
        o.set("id", Some(format!("\"L{id}S{n}\"")));
        o.set("name", Some(json_str(&name)));
        o.set("number", Some(n.to_string()));
        o.set("season_number", Some(n.to_string()));
        o.set("is_season", Some("1".into()));
        o.set("series_id", Some(format!("\"L{id}\"")));
        o.set("series", Some(format!("[{}]", numbers.join(","))));
        o.set("screenshot_uri", poster.clone());
        o.set("category_id", Some(CATEGORY_JSON.into()));
        out.push(o);
    }
    Some(out)
}

/// The episode's NFO as an object; Some(None) without one.
fn nfo(cell: &Cell) -> Option<Option<JsObject>> {
    let text = match cell {
        Cell::Null => return Some(None),
        Cell::Text(text) => restringify(text)?,
        _ => return None,
    };
    if text == "null" {
        return Some(None);
    }
    JsObject::from_js(&text).map(Some)
}

/// catalog.ts episodeItem.
fn episode_item(e: &Episode, show: i64, base: JsObject) -> Option<JsObject> {
    let mut o = base;
    let id = format!("\"LF{}\"", e.file.id);
    let label = match e.last {
        Some(last) if last != 0 && last > e.number => format!("Episodes {}-{last}", e.number),
        _ => format!("Episode {}", e.number),
    };
    let name = match &e.title {
        t if !t.truthy() => label,
        Cell::Text(title) => format!("{label}. {title}"),
        _ => return None,
    };
    let minutes = e.file.minutes()?;
    let nfo = nfo(&e.nfo)?;
    // `nfo?.x || undefined`
    let own = |key: &str| -> Option<String> {
        let raw = nfo.as_ref()?.get(key)?;
        (!falsy(raw)).then(|| raw.to_string())
    };
    // `String(rating)`
    let rating = match own("rating") {
        None => None,
        Some(raw) if raw.starts_with('"') => Some(raw),
        Some(raw) if raw.starts_with(['{', '[']) => return None,
        Some(raw) => Some(json_str(&raw)),
    };
    let directors = match own("directors") {
        None => None,
        Some(raw) => {
            let list = serde_json::from_str::<Vec<Option<String>>>(&raw).ok()?;
            let names: Vec<String> = list.into_iter().map(Option::unwrap_or_default).collect();
            (!names.is_empty()).then(|| json_str(&names.join(", ")))
        }
    };
    o.set("id", Some(id.clone()));
    o.set("stream_id", Some(id));
    o.set("series_id", Some(format!("\"L{show}\"")));
    o.set("season_id", Some(format!("\"L{show}S{}\"", e.season)));
    o.set("name", Some(json_str(&name)));
    o.set("title", Some(json_str(&name)));
    o.set("series_number", Some(e.season.to_string()));
    o.set("episode_num", Some(e.number.to_string()));
    o.set("episode_number", Some(e.number.to_string()));
    o.set("is_episode", Some("1".into()));
    o.set("is_series", Some("1".into()));
    o.set("time", minutes.map(|m| format!("\"{m}\"")));
    o.set("duration", minutes.map(|m| m.to_string()));
    o.set("container_extension", e.file.container.or_undefined()?);
    o.set("variantLabel", Some(json_str(&e.file.variant()?)));
    o.set("description", own("plot"));
    o.set("air_date", own("premiered"));
    o.set("rating", rating);
    o.set("director", directors);
    // The episode's own thumbnail beats TMDB's still.
    if e.thumb.truthy() {
        let version = (e.changed_ms.number()?.unwrap_or(0.0) / 1000.0).floor();
        if !(0.0..1e15).contains(&version) {
            return None;
        }
        let still = marker(&format!("f{}", e.file.id), "still", version as i64);
        o.set("screenshot_uri", Some(json_str(&still)));
        o.set("local_still", Some("1".into()));
    }
    let [audio, embedded, beside] = &e.tracks;
    let [audio, subtitles] = tracks(audio, embedded, beside)?;
    o.set("audio_tracks", Some(audio));
    o.set("subtitle_tracks", Some(subtitles));
    Some(o)
}

/// What an episode takes from its show, before its own fields.
fn episode_base(show: Option<&JsObject>, keys: &[&str]) -> Option<JsObject> {
    let mut o = JsObject::from_js("{}")?;
    o.set("category_id", Some(CATEGORY_JSON.into()));
    o.set("is_local", Some("1".into()));
    for key in keys {
        o.set(key, show.and_then(|s| s.get(key)).map(String::from));
    }
    Some(o)
}

/// catalog.ts localEpisodes, then tmdbEpisodes.ts withTmdbEpisodes: how many the season has, and
/// this page's.
fn episodes(
    conn: &Connection,
    id: i64,
    season: i64,
    page: usize,
    images: &ImageCtx,
) -> Option<(usize, Vec<JsObject>)> {
    let show = items(conn, Kind::Series, &[id])?.pop();
    let base = episode_base(show.as_ref(), &["screenshot_uri", "genres_str", "year"])?;
    let all: Vec<Episode> = episode_files(conn, id)?
        .into_iter()
        .filter(|e| e.season == season)
        .collect();
    let shown = all
        .iter()
        .skip((page - 1) * PER_PAGE)
        .take(PER_PAGE)
        .map(|e| episode_item(e, id, base.clone()))
        .collect::<Option<Vec<_>>>()?;
    let shown = with_tmdb_episodes(conn, shown, &format!("L{id}"), season, images)?;
    Some((all.len(), shown))
}

/// catalog.ts localEpisodeFile.
fn episode_file(conn: &Connection, id: i64, file: i64) -> Option<Vec<JsObject>> {
    if title_of_file(conn, file)? != Some(id) {
        return Some(Vec::new());
    }
    let show = items(conn, Kind::Series, &[id])?.pop();
    let base = episode_base(show.as_ref(), &["screenshot_uri"])?;
    // One without an episode number (a film's file) is Node's.
    let found = episodes_where(conn, "id = ?1", file)?.pop()?;
    Some(vec![episode_item(&found, id, base)?])
}

/// The items a title's request gets and how many there are in all; `Ask::Page` is the caller's.
/// The page number an answer names is `page_of`'s.
pub(crate) fn title(
    conn: &Connection,
    ask: &Ask,
    page: usize,
    images: &ImageCtx,
) -> Option<(usize, Vec<JsObject>)> {
    let (total, mut data) = match ask {
        Ask::Page => return None,
        Ask::Files(id) => counted(title_files(conn, *id)?.into_iter().map(|(_, o)| o)),
        Ask::File(file) => {
            let files = match title_of_file(conn, *file)? {
                Some(id) => title_files(conn, id)?,
                None => Vec::new(),
            };
            let own = files.into_iter().filter(|(id, _)| id == file);
            counted(own.map(|(_, o)| o))
        }
        Ask::EpisodeFile { title, file } => counted(episode_file(conn, *title, *file)?),
        Ask::Seasons(id) => counted(seasons(conn, *id)?),
        Ask::Episodes { season: None, .. } => (0, Vec::new()),
        Ask::Episodes {
            title,
            season: Some(season),
        } => episodes(conn, *title, *season, page, images)?,
    };
    for item in &mut data {
        with_art_urls(item, images)?;
    }
    Some((total, data))
}

fn counted(items: impl IntoIterator<Item = JsObject>) -> (usize, Vec<JsObject>) {
    let items: Vec<JsObject> = items.into_iter().collect();
    (items.len(), items)
}

/// The `page` a title's answer names: only a season's episodes come in pages, and only of a
/// show that is there (catalog.ts emptyPage).
pub(crate) fn page_of(conn: &Connection, ask: &Ask, page: usize) -> Option<usize> {
    Some(match ask {
        Ask::Page => page,
        Ask::Episodes {
            title,
            season: Some(_),
        } if show_kind(conn, *title)?.is_some() => page,
        _ => 1,
    })
}

// ── the version picker's label ─────────────────────────────────────────────────

/// `Intl.DisplayNames(["en"], { type: "language" })` of every three-letter code that has a name,
/// written by gen-local-titles.ts; the two-letter ones are home_names.rs's.
const LANGUAGES: &[(&str, &str)] = include!("language_names.in");

/// catalog.ts languageName: "mal" -> "Malayalam"; Some(None) for a code without a name.
fn language_name(code: Option<&Value>) -> Option<Option<&'static str>> {
    let code = match code {
        None | Some(Value::Null) => return Some(None),
        Some(Value::String(s)) => js_trim(s).to_lowercase(),
        // Neither a number nor "true" is a language.
        Some(Value::Number(_) | Value::Bool(_)) => return Some(None),
        Some(_) => return None,
    };
    if ["", "und", "zxx", "mis", "mul", "root"].contains(&code.as_str()) {
        return Some(None);
    }
    let table = match code.len() {
        2 => home_names::LANGUAGE_NAMES,
        3 => LANGUAGES,
        // "pt-br": a language and more, which only Node can name. Any other form has no name.
        _ if code.contains('-') => return None,
        _ => return Some(None),
    };
    let found = table.binary_search_by_key(&code.as_str(), |e| e.0).ok();
    let name = found.map(|i| table[i].1);
    Some(name.filter(|n| n.to_lowercase() != code))
}

/// catalog.ts localVersionLabel: "Local · Malayalam, English 1080p", from the audio languages of
/// the title's files (most common first) and its best file; Some(None) for any other id.
pub(crate) fn version_label(conn: &Connection, content_id: &str) -> Option<Option<String>> {
    let number = content_id
        .strip_prefix("movie_L")
        .or_else(|| content_id.strip_prefix("series_L"));
    let Some(number) = number.filter(|n| digits(n)) else {
        return Some(None);
    };
    let id = (number.len() <= MAX_DIGITS)
        .then(|| number.parse::<i64>().ok())
        .flatten()?;
    let sql = format!(
        "SELECT {FILE}, audioTracks FROM media_files WHERE itemId = ?1 AND missingSince IS NULL ORDER BY rowid LIMIT 300"
    );
    let mut statement = conn.prepare_cached(&sql).ok()?;
    let mut rows = statement.query([id]).ok()?;
    let mut files = Vec::new();
    let mut counts: Vec<(&str, usize)> = Vec::new();
    while let Some(row) = rows.next().ok()? {
        files.push(File::read(row)?);
        let mut own: Vec<&str> = Vec::new();
        for track in list(&cell(row, 7)?)? {
            if let Some(name) = language_name(track.as_object()?.get("language"))?
                && !own.contains(&name)
            {
                own.push(name);
            }
        }
        for name in own {
            match counts.iter_mut().find(|(n, _)| *n == name) {
                Some((_, count)) => *count += 1,
                None => counts.push((name, 1)),
            }
        }
    }
    counts.sort_by_key(|(_, count)| Reverse(*count));
    let languages: Vec<&str> = counts.iter().take(3).map(|(n, _)| *n).collect();
    let mut label = "Local".to_string();
    if !languages.is_empty() {
        label.push_str(" · ");
        label.push_str(&languages.join(", "));
    }
    if let Some(best) = best(&files)? {
        // `split(" · ").join(" ")`: a label of the file's own may hold the mark too.
        let quality = best.quality_label()?.replace(" · ", " ");
        if !quality.is_empty() {
            label.push(' ');
            label.push_str(&quality);
        }
    }
    Some(Some(label))
}

// ── episode names and TMDB's season (src/content/tmdbEpisodes.ts) ──────────────

/// Pattern text from tmdbEpisodes.ts, all without case.
fn pattern(js: &str) -> Regex {
    compile(js, true)
}

static SXXEYY: LazyLock<Regex> = LazyLock::new(|| pattern(r"\bS\d{1,2}\s*E(\d{1,4})\b"));
static LEADING_EPISODE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\s*(?:episode|ep\.?|e)\s*(\d{1,4})\s*(?:[.:\-–—)]\s*)?"));
static LEADING_NUMBER: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*(\d{1,4})\s*[.:\-–—)]\s+"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| pattern(r"\s+"));
static LEADING_MARKS: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[\-–—:.\s]+"));
static ONLY_NUMBERS: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[\d\s.\-–—:/]+$"));
static GENERIC_EPISODE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:ep\.?|episode)\s*\d+$"));
static SEASON_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^(?:season|s)\s*:?\s*\d{1,3}(?:\s*(?:[\-–—]|to)\s*(?:\d{1,3}|current))?$")
});
static SHOW_AND_SEASON: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"^.+?\s*[:\-–—|]\s*(?:season|s)\s*:?\s*\d{1,3}(?:\s*(?:[\-–—]|to)\s*(?:\d{1,3}|current))?$",
    )
});

fn name_of(item: &JsObject) -> Option<String> {
    let raw = [item.get("name"), item.get("title")]
        .into_iter()
        .flatten()
        .find(|raw| !falsy(raw));
    match raw {
        None => Some(String::new()),
        // The patterns' case folding differs from JavaScript's on two characters.
        Some(raw) => raw_str(raw).filter(|name| exact(name)),
    }
}

/// tmdbEpisodes.ts episodeNumberOf; 0 for none.
fn episode_number_of(item: &JsObject, name: &str) -> Option<i64> {
    for re in [&SXXEYY, &LEADING_EPISODE, &LEADING_NUMBER] {
        if let Some(found) = re.captures(name) {
            return found.get(1)?.as_str().parse().ok();
        }
    }
    let number = item.get("episode_num").and_then(|n| n.parse().ok());
    Some(number.filter(|n| *n > 0).unwrap_or(0))
}

fn stripped_title(name: &str) -> String {
    let name = SXXEYY.replacen(name, 1, " ");
    let name = LEADING_EPISODE.replacen(&name, 1, "");
    let name = LEADING_NUMBER.replacen(&name, 1, "");
    let name = SPACES.replace_all(&name, " ");
    LEADING_MARKS.replacen(js_trim(&name), 1, "").into_owned()
}

fn is_placeholder(stripped: &str) -> bool {
    stripped.is_empty()
        || ONLY_NUMBERS.is_match(stripped)
        || GENERIC_EPISODE.is_match(stripped)
        || SEASON_ONLY.is_match(stripped)
        || SHOW_AND_SEASON.is_match(stripped)
}

/// repeatedTitlesOf: titles on three or more episodes, in lower case.
fn repeated_titles(items: &[JsObject]) -> Option<HashSet<String>> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for item in items {
        let title = stripped_title(&name_of(item)?).to_lowercase();
        if !title.is_empty() {
            *counts.entry(title).or_default() += 1;
        }
    }
    counts.retain(|_, n| *n >= 3);
    Some(counts.into_keys().collect())
}

/// `out.name = name; if (item.title) out.title = out.name`.
fn rename(item: &mut JsObject, name: &str) {
    item.set("name", Some(json_str(name)));
    if item.get("title").is_some_and(|t| !falsy(t)) {
        item.set("title", Some(json_str(name)));
    }
}

/// plainEpisodeNames: a show and season stamped on every episode becomes "Episode N".
fn plain_episode_names(items: &mut [JsObject]) -> Option<()> {
    let repeated = repeated_titles(items)?;
    for item in items {
        let name = name_of(item)?;
        let n = episode_number_of(item, &name)?;
        let stripped = stripped_title(&name);
        if n != 0
            && !stripped.is_empty()
            && (SEASON_ONLY.is_match(&stripped)
                || SHOW_AND_SEASON.is_match(&stripped)
                || repeated.contains(&stripped.to_lowercase()))
        {
            rename(item, &format!("Episode {n}"));
        }
    }
    Some(())
}

/// tmdbIdForSeries: the show's own TMDB id, else that of a version in its group.
fn tmdb_id_of(conn: &Connection, series: &str) -> Option<Option<i64>> {
    let own: Option<(Option<i64>, Option<String>)> = conn
        .prepare_cached("SELECT tmdbId, groupKey FROM content_meta WHERE id = ?1")
        .ok()?
        .query_row([format!("series_{series}")], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .ok()?;
    let Some((tmdb, group)) = own else {
        return Some(None);
    };
    if let Some(id) = tmdb.filter(|id| *id != 0) {
        return Some(Some(id));
    }
    let Some(group) = group.filter(|g| !g.is_empty()) else {
        return Some(None);
    };
    let other: Option<i64> = conn
        .prepare_cached(
            "SELECT tmdbId FROM content_meta WHERE groupKey = ?1 AND tmdbId IS NOT NULL LIMIT 1",
        )
        .ok()?
        .query_row([group], |r| r.get(0))
        .optional()
        .ok()?;
    Some(other.filter(|id| *id != 0))
}

/// tmdbEpisodes.ts withTmdbEpisodes for a season whose number is known.
fn with_tmdb_episodes(
    conn: &Connection,
    mut items: Vec<JsObject>,
    series: &str,
    season: i64,
    images: &ImageCtx,
) -> Option<Vec<JsObject>> {
    if items.is_empty() {
        return Some(items);
    }
    plain_episode_names(&mut items)?;
    if season == 0 {
        return Some(items); // specials: Node knows no number for them
    }
    let Some(tmdb) = tmdb_id_of(conn, series)? else {
        return Some(items);
    };
    let Some(stored) = cached_text(conn, &format!("tmdb_tv_season_{tmdb}_{season}"))? else {
        return why("season_missing");
    };
    let episodes = match serde_json::from_str(&stored) {
        Ok(Value::Array(list)) => list,
        Ok(Value::Object(_)) => return Some(items), // TMDB has none
        _ => return why("season_missing"),
    };
    // A number given twice: the later one counts.
    let mut by_number: HashMap<i64, &Value> = HashMap::new();
    for e in &episodes {
        by_number.insert(e.get("number")?.as_i64()?, e);
    }
    let repeated = repeated_titles(&items)?;
    for item in &mut items {
        let name = name_of(item)?;
        let n = episode_number_of(item, &name)?;
        let Some(e) = by_number.get(&n).filter(|_| n != 0) else {
            continue;
        };
        let text = |key: &str| -> Option<Option<&str>> {
            match e.get(key) {
                None | Some(Value::Null) => Some(None),
                Some(Value::String(s)) => Some(Some(s.as_str()).filter(|s| !s.is_empty())),
                Some(_) => None,
            }
        };
        if let Some(still) = text("still")?
            && item.get("local_still").is_none()
        {
            let url = proxied_image_url(still, images)?;
            item.set("screenshot_uri", Some(json_str(&url)));
        }
        let own = match item.get("description") {
            None => String::new(),
            Some(raw) => raw_str(raw)?,
        };
        if let Some(overview) = text("overview")?
            && js_trim(&own).is_empty()
        {
            item.set("description", Some(json_str(overview)));
        }
        if let Some(tmdb_name) = text("name")? {
            let stripped = stripped_title(&name);
            if is_placeholder(&stripped) || repeated.contains(&stripped.to_lowercase()) {
                let tmdb_name = js_trim(tmdb_name);
                if !exact(tmdb_name) {
                    return None;
                }
                let name = if GENERIC_EPISODE.is_match(tmdb_name) {
                    format!("Episode {n}")
                } else {
                    format!("Episode {n}. {tmdb_name}")
                };
                rename(item, &name);
            }
        }
        // `!(Number(item.time) > 0)`: a file's time is its minutes, or there is none.
        let timed = item.get("time").is_some_and(|t| t != "\"0\"");
        if !timed && let Some(runtime) = e.get("runtime").filter(|r| truthy(Some(*r))) {
            let runtime = js_number(runtime.as_f64()?)?;
            item.set("time", Some(json_str(&runtime)));
        }
        if let Some(aired) = text("airDate")?
            && item.get("air_date").is_none()
        {
            item.set("air_date", Some(json_str(aired)));
        }
    }
    Some(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::{difference, install};
    use crate::catalog_route::{self, Catalog};
    use crate::catalog_search::edits_one;
    use crate::discover_route::{self, Discover};
    use crate::secret::Secret;
    use crate::title_details;
    use hyper::Method;
    use hyper::header::{HeaderMap, HeaderName, HeaderValue};
    use std::path::{Path, PathBuf};

    fn titles(names: &[(&str, u16)]) -> Titles {
        let mut t = Titles::default();
        for (i, (name, year)) in names.iter().enumerate() {
            t.ids.push(i as i64);
            t.text.push_str(&normalize(name));
            t.ends.push(t.text.len() as u32);
            t.years.push(*year);
        }
        t
    }

    #[test]
    fn one_edit_is_what_nodes_list_of_edits_holds() {
        let words = [
            "dark", "darks", "drak", "abab", "aabb", "moon1", "mmoon", "1234",
        ];
        for w in words {
            let edits: HashSet<Vec<u8>> = edits_one(w.as_bytes()).into_iter().collect();
            let mut terms: Vec<Vec<u8>> = edits.iter().cloned().collect();
            for e in edits.iter().step_by(7) {
                terms.extend(edits_one(e).into_iter().step_by(11));
            }
            for term in terms.iter().filter(|t| t.as_slice() != w.as_bytes()) {
                assert_eq!(
                    one_edit(w.as_bytes(), term),
                    edits.contains(term),
                    "{w} {}",
                    String::from_utf8_lossy(term)
                );
            }
        }
    }

    #[test]
    fn words_match_across_a_space_and_one_edit_away() {
        let t = titles(&[
            ("Moon Base", 2020),
            ("Moonbase Two", 2021),
            ("The Quiet Harbour", 2019),
            ("Harbour", 0),
        ]);
        assert_eq!(t.search("moonbase"), [1, 0]);
        assert_eq!(t.search("harbour"), [3, 2]);
        assert_eq!(t.search("harbor quiet"), [2]);
        assert_eq!(t.search("moon 2021"), [1, 0]);
        assert_eq!(t.search("the"), [2]);
        assert_eq!(t.search("mon"), [] as [i64; 0]);
        assert_eq!(t.search("!!"), [0, 1, 2, 3]);
    }

    #[test]
    fn requests_for_my_library_are_told_apart() {
        let read = |kind, pairs: &[(&'static str, &str)]| {
            Ask::read(
                kind,
                &pairs.iter().map(|(k, v)| (*k, v.to_string())).collect(),
            )
        };
        let movie = |pairs: &[(&'static str, &str)]| read(Kind::Movie, pairs);
        let series = |pairs: &[(&'static str, &str)]| read(Kind::Series, pairs);
        assert_eq!(movie(&[("category", "10")]), Some(None));
        assert_eq!(movie(&[("category", "local")]), Some(Some(Ask::Page)));
        assert_eq!(movie(&[("category", "local"), ("movieId", "5")]), None);
        assert_eq!(movie(&[("movieId", "L5")]), Some(Some(Ask::Files(5))));
        assert_eq!(movie(&[("movieId", "LF5")]), Some(Some(Ask::File(5))));
        assert_eq!(
            movie(&[("movieId", "L5"), ("episodeId", "LF7")]),
            Some(Some(Ask::EpisodeFile { title: 5, file: 7 }))
        );
        for odd in ["L", "L05", "Lx", "L5 ", "LF", "L9999999999999999"] {
            assert_eq!(movie(&[("movieId", odd)]), None, "{odd}");
        }
        assert_eq!(series(&[("movieId", "LF5")]), None);
        assert_eq!(series(&[("movieId", "L5")]), Some(Some(Ask::Seasons(5))));
        for (season, want) in [("L5S2", Some(2)), ("L5S0", Some(0)), ("77", None)] {
            assert_eq!(
                series(&[("movieId", "L5"), ("seasonId", season)]),
                Some(Some(Ask::Episodes {
                    title: 5,
                    season: want
                }))
            );
        }
        assert_eq!(series(&[("movieId", "L5"), ("seasonId", "abc")]), None);
    }

    #[test]
    fn languages_have_nodes_names() {
        let name = |code: &str| language_name(Some(&Value::from(code)));
        assert_eq!(name(" MAL "), Some(Some("Malayalam")));
        assert_eq!(name("en"), Some(Some("English")));
        assert_eq!(name("ger"), Some(Some("German")));
        for none in ["und", "", "xx", "qaa", "english", "e1", "en_us"] {
            assert_eq!(name(none), Some(None), "{none}");
        }
        assert_eq!(name("pt-BR"), None);
        assert!(LANGUAGES.is_sorted_by_key(|e| e.0));
    }

    struct Recorded {
        data: Value,
        secret: Secret,
        catalog: Catalog,
        folder: PathBuf,
    }

    impl Recorded {
        fn new(name: &str) -> Recorded {
            let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
            let text = std::fs::read_to_string(cases.join("local-titles.json")).unwrap();
            let mut data: Value = serde_json::from_str(&text).unwrap();
            // The recording calls xtream_cache's `key` a name, for the secrets scan's sake.
            for state in data["states"].as_array_mut().unwrap() {
                let cache = state["tables"].get_mut("xtream_cache");
                for row in cache.and_then(Value::as_array_mut).into_iter().flatten() {
                    let key = row.as_object_mut().unwrap().remove("name").unwrap();
                    row["key"] = key;
                }
            }
            let folder =
                std::env::temp_dir().join(format!("pc-local-titles-{}-{name}", std::process::id()));
            let snapshot = cases
                .join("local-titles")
                .join(data["file"].as_str().unwrap());
            let database = install(&folder, &snapshot, &data["states"][0]["tables"]);
            let catalog = Catalog::new(database);
            assert!(catalog.refresh().unwrap().is_some());
            Recorded {
                secret: Secret::from_value(data["secret"].as_str().unwrap()),
                data,
                catalog,
                folder,
            }
        }

        /// A second connection writes, as Node does.
        fn write(&self, sql: &str) {
            let conn = Connection::open(self.folder.join("database.db")).unwrap();
            conn.execute_batch(sql).unwrap();
        }

        /// The answer, and whether an app may keep it for a year.
        fn answer(&self, discover: &Discover, case: &Value) -> Option<(String, bool)> {
            let url = case["url"].as_str().unwrap();
            let (path, query) = match url.split_once('?') {
                Some((path, query)) => (path, Some(query)),
                None => (url, None),
            };
            let mut headers = HeaderMap::new();
            headers.insert("host", HeaderValue::from_static("tv.example.invalid:3000"));
            for (name, value) in case["headers"].as_object().into_iter().flatten() {
                headers.insert(
                    HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value.as_str().unwrap()).unwrap(),
                );
            }
            let origin = catalog_route::origin(case["publicBaseUrl"].as_str().unwrap(), &headers)?;
            let images = ImageCtx {
                origin: &origin,
                secret: &self.secret,
                image_cache: case["imageCacheGb"].as_f64().unwrap() > 0.0,
            };
            let version = self.data["catalogVersion"].as_str();
            let now_ms = self.data["nowMs"].as_u64().unwrap();
            if path == "/api/v2/movies" || path == "/api/v2/series" {
                let asked = catalog_route::Asked::read(path, query)?;
                let ctx = catalog_route::Ctx {
                    origin: &origin,
                    secret: &self.secret,
                    image_cache: images.image_cache,
                    series_flag: "is_series",
                    title_words: None,
                    is_portal: self.data["isPortal"].as_bool().unwrap(),
                    now_ms,
                };
                let outcome = self.catalog.answer(&asked, &ctx)?;
                return Some((outcome.json, asked.pins_at() == version));
            }
            if let Some(asked) = title_details::Asked::read(path, query) {
                let outcome = self.catalog.details(&asked, &images)?;
                return Some((outcome.json, asked.pins_at() == version));
            }
            let asked = discover_route::Asked::read(&Method::GET, path, query)?;
            let ctx = discover_route::Ctx {
                wanted: std::cell::RefCell::default(),
                images,
                title_words: None,
                logos: &HashMap::new(),
                live: &[],
                user: case["user"].as_i64().unwrap(),
                home_version: None,
                online: None,
                now_ms,
            };
            let (outcome, current) = discover.answer(&self.catalog, &asked, &ctx)?;
            if !current {
                return why("not_current"); // made from an older state of the database
            }
            Some((outcome.json, asked.pins_at() == version))
        }
    }

    impl Drop for Recorded {
        fn drop(&mut self) {
            self.catalog.close();
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn answers_match_nodes_routes() {
        let mut recorded = Recorded::new("routes");
        let states = recorded.data["states"].as_array().unwrap().clone();
        let mut tables = states[0]["tables"].clone();
        let (mut answered, mut left) = (0, 0);
        // Every mismatch, told together at the end.
        let mut wrong: Vec<String> = Vec::new();
        for (i, state) in states.iter().enumerate() {
            let name = state["name"].as_str().unwrap();
            if i > 0 {
                // A later state holds only the tables that changed.
                for (table, rows) in state["tables"].as_object().unwrap() {
                    tables[table] = rows.clone();
                }
                recorded.catalog.close();
                let snapshot = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("rust/tests/cases/local-titles")
                    .join(recorded.data["file"].as_str().unwrap());
                let database = install(&recorded.folder, &snapshot, &tables);
                recorded.catalog = Catalog::new(database);
                assert!(recorded.catalog.refresh().unwrap().is_some(), "{name}");
            }
            let discover = Discover::default();
            let made = discover.refresh(&recorded.catalog, None);
            if !made.iter().any(|(what, _)| *what == "discover_index") {
                wrong.push(format!("{name}: no Discover index"));
            }
            for case in state["cases"].as_array().unwrap() {
                let label = format!("{name}: {}", case["url"].as_str().unwrap());
                let (got, reason) =
                    crate::left_to_node::watched(|| recorded.answer(&discover, case));
                let Some((json, year)) = got else {
                    if case["node"] != true {
                        wrong.push(format!("{label}: left to Node, {reason}"));
                    }
                    left += 1;
                    continue;
                };
                if case["node"] == true {
                    wrong.push(format!("{label}: not left to Node"));
                    continue;
                }
                let want = case["body"].as_str().unwrap();
                if json != want {
                    wrong.push(format!("{label}: {}", difference(&json, want)));
                }
                if case["year"] != year {
                    wrong.push(format!("{label}: for a year is {} in Node", case["year"]));
                }
                answered += 1;
            }
        }
        assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
        assert!(
            answered >= 155 && left >= 7,
            "{answered} answered, {left} left"
        );
    }

    #[test]
    fn a_change_in_the_library_is_seen_by_the_next_search() {
        let recorded = Recorded::new("changes");
        let discover = Discover::default();
        let total = |search: &str| -> u64 {
            let case = serde_json::json!({
                "url": format!("/api/v2/movies?category=local&search={search}"),
                "publicBaseUrl": "", "imageCacheGb": 1, "user": 1,
            });
            let (json, _) = recorded.answer(&discover, &case).unwrap();
            serde_json::from_str::<Value>(&json).unwrap()["total_items"]
                .as_u64()
                .unwrap()
        };
        assert_eq!((total("lantern"), total("beacon")), (2, 0));
        // Dates as Node writes them: in a DATETIME column a bare "2027" becomes a number.
        const LATER: &str = "2027-01-01 10:00:00.000 +00:00";
        // Something else is written: the same list.
        recorded.write("UPDATE user_progress SET progress = 61");
        assert_eq!((total("lantern"), total("beacon")), (2, 0));
        recorded.write(&format!(
            "UPDATE local_items SET name = 'Beacon', updatedAt = '{LATER}' WHERE id = 2"
        ));
        assert_eq!((total("lantern"), total("beacon")), (1, 1));
        recorded.write(&format!("UPDATE content_meta SET trimmedName = 'Beacon Two', updatedAt = '{LATER}' WHERE id = 'movie_L1'"));
        assert_eq!((total("lantern"), total("beacon")), (0, 2));
        recorded.write(&format!(
            "UPDATE media_files SET missingSince = '{LATER}' WHERE itemId = 2"
        ));
        assert_eq!(total("beacon"), 1);
    }
}
