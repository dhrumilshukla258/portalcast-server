//! What keeps Home fresh, the parts that choose: the seeded generator and `shuffled`, the day
//! number, the daily themes (content/homeThemes.ts `dailyThemes`), a viewer's chart countries and
//! the charts ready now (content/homeCharts.ts `viewerCountries`, `chartsFor`).
//! rust/tests/cases/home-themes.json is recorded from Node's own functions.
//!
//! Every draw and every threshold is Node's, in the same order: 32-bit integer maths for the
//! generator (FNV over UTF-16 units, `Math.imul`, `>>>`), a draw only where Node makes one, stable
//! sorts, ratings as `f32`. The time zone offset is the current one (Date#getTimezoneOffset,
//! minutes BEHIND UTC); Home only asks for "today", so the daylight-saving offset of another date
//! is never needed.
//!
//! Left to Node (None): a language row whose name this has no table entry for (`home_names.rs`,
//! generated from Intl.DisplayNames: the two-letter lower-case codes), a default chart country
//! with letters beyond ASCII (JS upper-casing differs), and, for the charts, a list that is
//! missing or past its TTL (Node answers and fetches it again).

use crate::home_facts::{ChartList, Facts, Online};
use crate::home_names::LANGUAGE_NAMES;
use crate::similar::Ranks;
use std::collections::HashSet;

const DAY_MS: i64 = 86_400_000;
/// The index's type code of a series (homeThemes.ts TYPE_SERIES).
const TYPE_SERIES: u8 = 2;
/// How long the Netflix and the TMDB lists are used before a fetch (homeCharts.ts).
pub const NETFLIX_TTL_MS: f64 = 24.0 * 3_600_000.0;
pub const TMDB_TTL_MS: f64 = 12.0 * 3_600_000.0;

// ── the generator ───────────────────────────────────────────────────────────────────────

/// homeThemes.ts `rng`: FNV-1a over the seed's UTF-16 units, then mulberry32.
pub struct Rng {
    a: u32,
}

impl Rng {
    pub fn new(seed: &str) -> Rng {
        let mut h: u32 = 2_166_136_261;
        for unit in seed.encode_utf16() {
            h ^= u32::from(unit);
            h = h.wrapping_mul(16_777_619);
        }
        Rng { a: h }
    }

    /// The next draw, in [0, 1).
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> f64 {
        self.a = self.a.wrapping_add(0x6d2b_79f5);
        let mut t = self.a;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        f64::from(t ^ (t >> 14)) / 4_294_967_296.0
    }

    /// `Math.floor(rand() * n)`.
    fn below(&mut self, n: usize) -> usize {
        (self.next() * n as f64).floor() as usize
    }

    /// `pick`: one of the list; no draw on an empty one.
    fn pick<'a, T>(&mut self, list: &'a [T]) -> Option<&'a T> {
        if list.is_empty() {
            None
        } else {
            let i = self.below(list.len());
            list.get(i)
        }
    }
}

/// `list` in an order fixed by `seed` (the same seed, the same order).
pub fn shuffled<T: Clone>(list: &[T], seed: &str) -> Vec<T> {
    let mut rng = Rng::new(seed);
    let mut out = list.to_vec();
    for i in (1..out.len()).rev() {
        let j = rng.below(i + 1);
        out.swap(i, j);
    }
    out
}

// ── the day ─────────────────────────────────────────────────────────────────────────────

/// A day number in the server's time zone (`tz_offset_min`: minutes behind UTC).
pub fn day_number(now_ms: u64, tz_offset_min: i32) -> i64 {
    (now_ms as i64 - i64::from(tz_offset_min) * 60_000).div_euclid(DAY_MS)
}

/// `new Date().getFullYear()` in the server's time zone.
pub fn year_of(now_ms: u64, tz_offset_min: i32) -> i32 {
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = day_number(now_ms, tz_offset_min) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let month = (5 * doy + 2) / 153;
    let year = yoe + era * 400 + i64::from(month >= 10);
    year as i32
}

// ── the daily themes ────────────────────────────────────────────────────────────────────

/// One themed row: its key, title and the ranks, best first.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub key: String,
    pub title: String,
    pub ranks: Vec<u32>,
}

/// What `dailyThemes` takes (the same inputs, typed).
pub struct ThemeArgs<'a, R: Ranks> {
    pub idx: &'a R,
    pub facts: &'a Facts,
    /// Allows a title (not watched, not hidden, the asked type).
    pub ok: &'a dyn Fn(u32) -> bool,
    pub seed: &'a str,
    /// The viewer's genres, most watched first.
    pub genres: &'a [String],
    /// The viewer's languages by weight, as the codes `idx.langs` holds.
    pub langs: &'a [String],
    /// Genres the catalog has most of.
    pub catalog_genres: &'a [String],
    pub count: usize,
    pub min_row: usize,
    /// `new Date().getFullYear()` (see `year_of`).
    pub this_year: i32,
}

enum Spec {
    Classics(String),
    Gems(String),
    Recent(String),
    Year(i32),
    Decade(i32),
    Language(String),
    AllTime,
}

struct Pending {
    key: String,
    /// None: the language has no entry in the name table.
    title: Option<String>,
    spec: Spec,
}

fn language_name(code: &str) -> Option<&'static str> {
    LANGUAGE_NAMES
        .binary_search_by_key(&code, |&(c, _)| c)
        .ok()
        .map(|i| LANGUAGE_NAMES[i].1)
}

/// Today's themed rows for one viewer: up to `count`, each ranked best first, only titles `ok`
/// allows. None when a row's language name is not in the table, or when the facts are shorter than
/// the index.
pub fn daily_themes<R: Ranks>(args: &ThemeArgs<R>) -> Option<Vec<Theme>> {
    let n = args.idx.count();
    let facts = args.facts;
    if facts.year.len() < n || facts.rating.len() < n || facts.votes.len() < n {
        return None;
    }
    let mut rng = Rng::new(args.seed);
    let this_year = args.this_year;
    let genre_theme = |rng: &mut Rng, g: &str| -> Pending {
        let kinds = [0u8, 1, 2];
        let kind = *rng.pick(&kinds).unwrap_or(&0);
        let g = g.to_string();
        match kind {
            0 => Pending {
                key: format!("theme:classics:{g}"),
                title: Some(format!("{g} classics")),
                spec: Spec::Classics(g),
            },
            1 => Pending {
                key: format!("theme:gems:{g}"),
                title: Some(format!("Hidden gems: {g}")),
                spec: Spec::Gems(g),
            },
            _ => Pending {
                key: format!("theme:recent:{g}"),
                title: Some(format!("Recent {g} favourites")),
                spec: Spec::Recent(g),
            },
        }
    };
    let time_theme = |rng: &mut Rng| -> Pending {
        if rng.next() < 0.6 {
            let y = this_year - 1 - (rng.next() * 12.0).floor() as i32;
            return Pending {
                key: format!("theme:year:{y}"),
                title: Some(format!("Best of {y}")),
                spec: Spec::Year(y),
            };
        }
        let d = *rng.pick(&[1970, 1980, 1990, 2000, 2010]).unwrap_or(&1970);
        Pending {
            key: format!("theme:decade:{d}"),
            title: Some(format!("{d}s favourites")),
            spec: Spec::Decade(d),
        }
    };
    let language_theme = |code: &str| Pending {
        key: format!("theme:lang:{code}"),
        title: language_name(code).map(|name| format!("Best in {name}")),
        spec: Spec::Language(code.to_string()),
    };
    let all_time = || Pending {
        key: "theme:alltime".to_string(),
        title: Some("All-time greats".to_string()),
        spec: Spec::AllTime,
    };

    let mine: Vec<&String> = args.genres.iter().take(3).collect();
    let others: Vec<&String> = args
        .catalog_genres
        .iter()
        .filter(|g| !mine.contains(g))
        .take(8)
        .collect();
    let mine_and_others: Vec<&String> = mine.iter().chain(others.iter()).copied().collect();

    // Slots, in order: one of the viewer's genres, a year or a decade, their language (or a genre
    // from outside their taste), and a wildcard. Each slot tries a few themes until one has a row.
    let mut out: Vec<Theme> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for slot in 0..4 {
        if out.len() >= args.count {
            break;
        }
        for _ in 0..4 {
            let theme = match slot {
                0 => {
                    let from: &[&String] = if mine.is_empty() { &others } else { &mine };
                    rng.pick(from).copied().map(|g| genre_theme(&mut rng, g))
                }
                1 => Some(time_theme(&mut rng)),
                2 => {
                    if !args.langs.is_empty() && rng.next() < 0.7 {
                        Some(language_theme(&args.langs[0]))
                    } else {
                        rng.pick(&others).copied().map(|g| genre_theme(&mut rng, g))
                    }
                }
                _ => {
                    if rng.next() < 0.35 {
                        Some(all_time())
                    } else {
                        rng.pick(&mine_and_others)
                            .copied()
                            .map(|g| genre_theme(&mut rng, g))
                    }
                }
            };
            let Some(theme) = theme else { continue };
            if !seen.insert(theme.key.clone()) {
                continue;
            }
            let ranks = ranks_of(&theme.spec, args, this_year);
            if ranks.len() >= args.min_row {
                out.push(Theme {
                    key: theme.key,
                    title: theme.title?,
                    ranks,
                });
                break;
            }
        }
    }
    Some(out)
}

/// The ranks a row holds: `best` over the row's candidates with its filter.
fn ranks_of<R: Ranks>(spec: &Spec, args: &ThemeArgs<R>, this_year: i32) -> Vec<u32> {
    let facts = args.facts;
    let idx = args.idx;
    // Series get fewer votes.
    let scale = |r: u32| {
        if idx.kind_at(r) == TYPE_SERIES {
            0.4
        } else {
            1.0
        }
    };
    let votes = |r: u32| f64::from(facts.votes[r as usize]);
    let year = |r: u32| i32::from(facts.year[r as usize]);
    let rating = |r: u32| facts.rating[r as usize];
    let best = |candidates: &mut dyn Iterator<Item = u32>, keep: &dyn Fn(u32) -> bool| {
        let mut out: Vec<u32> = Vec::new();
        for r in candidates {
            if (args.ok)(r) && rating(r) > 0.0 && keep(r) {
                out.push(r);
            }
        }
        out.sort_by(|&a, &b| {
            rating(b)
                .partial_cmp(&rating(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(facts.votes[b as usize].cmp(&facts.votes[a as usize]))
        });
        out
    };
    let all = || 0..idx.count() as u32;
    match spec {
        Spec::Classics(g) => best(&mut idx.genre_ranks(g).iter().copied(), &|r| {
            (1..2000).contains(&year(r)) && votes(r) >= 10_000.0 * scale(r)
        }),
        Spec::Gems(g) => best(&mut idx.genre_ranks(g).iter().copied(), &|r| {
            rating(r) >= 7.0 && (1_000.0 * scale(r)..=25_000.0).contains(&votes(r))
        }),
        Spec::Recent(g) => best(&mut idx.genre_ranks(g).iter().copied(), &|r| {
            year(r) >= this_year - 3 && votes(r) >= 3_000.0 * scale(r)
        }),
        Spec::Year(y) => best(&mut all(), &|r| {
            year(r) == *y && votes(r) >= 5_000.0 * scale(r)
        }),
        Spec::Decade(d) => best(&mut all(), &|r| {
            (*d..*d + 10).contains(&year(r)) && votes(r) >= 20_000.0 * scale(r)
        }),
        Spec::Language(code) => best(&mut all(), &|r| {
            idx.language_at(r) == Some(code.as_str()) && votes(r) >= 1_000.0 * scale(r)
        }),
        Spec::AllTime => best(&mut all(), &|r| votes(r) >= 50_000.0 * scale(r)),
    }
}

// ── a viewer's countries ────────────────────────────────────────────────────────────────

/// Languages spoken mostly in one country (homeCharts.ts LANGUAGE_COUNTRY).
const LANGUAGE_COUNTRY: &[(&str, &str)] = &[
    ("hi", "IN"),
    ("ta", "IN"),
    ("te", "IN"),
    ("ml", "IN"),
    ("kn", "IN"),
    ("mr", "IN"),
    ("bn", "IN"),
    ("pa", "IN"),
    ("gu", "IN"),
    ("or", "IN"),
    ("as", "IN"),
    ("ko", "KR"),
    ("ja", "JP"),
    ("fr", "FR"),
    ("de", "DE"),
    ("it", "IT"),
    ("pt", "BR"),
    ("tr", "TR"),
    ("pl", "PL"),
    ("nl", "NL"),
    ("sv", "SE"),
    ("da", "DK"),
    ("no", "NO"),
    ("fi", "FI"),
    ("th", "TH"),
    ("id", "ID"),
    ("tl", "PH"),
    ("vi", "VN"),
    ("zh", "TW"),
    ("cn", "HK"),
    ("ur", "PK"),
    ("he", "IL"),
    ("el", "GR"),
    ("cs", "CZ"),
    ("hu", "HU"),
    ("ro", "RO"),
    ("uk", "UA"),
    ("ru", "RU"),
    ("fa", "IR"),
    ("ar", "EG"),
    ("ms", "MY"),
];

/// The viewer's chart countries from the languages they watch (code, weight): each language
/// votes for its country (others for the server's default, `chart_country` as the setting holds
/// it); the top one, and a second one when it has at least a quarter of the weight.
pub fn viewer_countries(
    chart_country: &str,
    lang_weights: &[(String, f64)],
) -> Option<Vec<String>> {
    let fallback = if chart_country.is_empty() {
        "US".to_string()
    } else if chart_country.is_ascii() {
        chart_country.to_ascii_uppercase()
    } else {
        return None;
    };
    let mut votes: Vec<(String, f64)> = Vec::new();
    let mut total = 0.0;
    for (code, weight) in lang_weights {
        if !weight.is_finite() {
            return None;
        }
        let lower = code.to_lowercase();
        // An object lookup in Node finds these on its prototype.
        if lower == "constructor" || lower == "__proto__" {
            return None;
        }
        let c = LANGUAGE_COUNTRY
            .iter()
            .find(|(l, _)| *l == lower)
            .map_or(fallback.as_str(), |(_, c)| c);
        match votes.iter_mut().find(|(k, _)| k == c) {
            Some(entry) => entry.1 += weight,
            None => votes.push((c.to_string(), *weight)),
        }
        total += weight;
    }
    votes.sort_by(|a, b| b.1.total_cmp(&a.1));
    let Some(first) = votes.first() else {
        return Some(vec![fallback]);
    };
    let mut out = vec![first.0.clone()];
    if let Some(second) = votes.get(1)
        && second.1 >= total * 0.25
    {
        out.push(second.0.clone());
    }
    Some(out)
}

// ── the charts ready now ────────────────────────────────────────────────────────────────

/// The charts for these countries that are ready now, in Node's order (each country's Netflix
/// chart, then its TMDB lists, then the on-air list). None when a source Node would use is
/// missing or past its TTL: Node answers and fetches it again.
pub fn charts_for(online: &Online, countries: &[String], now_ms: u64) -> Option<Vec<ChartList>> {
    let now = now_ms as f64;
    let (netflix_at, netflix) = online.netflix.as_ref()?;
    if now - netflix_at >= NETFLIX_TTL_MS {
        return None;
    }
    let (air_at, air) = online.on_air.as_ref()?;
    if now - air_at >= TMDB_TTL_MS {
        return None;
    }
    let mut out: Vec<ChartList> = Vec::new();
    for c in countries {
        if let Some(list) = netflix.get(c).filter(|l| !l.names.is_empty()) {
            out.push(list.clone());
        }
        let (at, lists) = online.countries.get(c)?;
        if now - at >= TMDB_TTL_MS {
            return None;
        }
        out.extend(lists.iter().cloned());
    }
    out.extend(air.iter().cloned());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home_facts::Kind;
    use serde_json::Value;
    use std::collections::HashMap;

    fn cases() -> Value {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let text = std::fs::read_to_string(dir.join("home-themes.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn the_generator_gives_nodes_draws() {
        let data = cases();
        let all = data["rng"].as_array().unwrap();
        assert_eq!(all.len(), 200);
        for c in all {
            let seed = c["seed"].as_str().unwrap();
            let mut rng = Rng::new(seed);
            for (i, want) in c["draws"].as_array().unwrap().iter().enumerate() {
                let got = rng.next();
                assert!((0.0..1.0).contains(&got));
                assert_eq!(
                    got * 4_294_967_296.0,
                    want.as_f64().unwrap(),
                    "{seed:?} draw {i}"
                );
            }
        }
    }

    #[test]
    fn shuffles_match() {
        let data = cases();
        let mut count = 0;
        for c in data["shuffles"].as_array().unwrap() {
            let seed = c["seed"].as_str().unwrap();
            let list: Vec<i64> = c["list"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect();
            let want: Vec<i64> = c["out"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect();
            assert_eq!(shuffled(&list, seed), want, "{seed:?}");
            count += 1;
        }
        for c in data["wordShuffles"].as_array().unwrap() {
            let seed = c["seed"].as_str().unwrap();
            assert_eq!(
                shuffled(&strings(&c["list"]), seed),
                strings(&c["out"]),
                "{seed:?}"
            );
            count += 1;
        }
        assert_eq!(count, 65);
    }

    #[test]
    fn day_and_year_match() {
        let data = cases();
        let all = data["days"].as_array().unwrap();
        assert_eq!(all.len(), 56);
        for c in all {
            let now = c["now"].as_u64().unwrap();
            let tz = c["tz"].as_i64().unwrap() as i32;
            assert_eq!(
                day_number(now, tz),
                c["day"].as_i64().unwrap(),
                "{now} {tz}"
            );
            assert_eq!(
                i64::from(year_of(now, tz)),
                c["year"].as_i64().unwrap(),
                "{now} {tz}"
            );
        }
    }

    struct Catalog {
        kind: Vec<u8>,
        lang: Vec<Option<String>>,
        genres: HashMap<String, Vec<u32>>,
    }

    impl Ranks for Catalog {
        fn count(&self) -> usize {
            self.kind.len()
        }
        fn rank_of(&self, _id: &str) -> Option<u32> {
            None
        }
        fn id_at(&self, rank: u32) -> String {
            rank.to_string()
        }
        fn kind_at(&self, rank: u32) -> u8 {
            self.kind[rank as usize]
        }
        fn language_at(&self, rank: u32) -> Option<&str> {
            self.lang[rank as usize].as_deref()
        }
        fn genre_ranks(&self, genre: &str) -> &[u32] {
            self.genres.get(genre).map_or(&[][..], |v| v)
        }
        fn genres(&self) -> Vec<&str> {
            self.genres.keys().map(String::as_str).collect()
        }
    }

    fn facts_of(catalog: &Value) -> Facts {
        let n = catalog["type"].as_array().unwrap().len();
        Facts {
            year: catalog["year"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap() as i16)
                .collect(),
            // A Float32Array in Node: the tenth as a double, rounded to f32.
            rating: catalog["tenths"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| (v.as_f64().unwrap() / 10.0) as f32)
                .collect(),
            votes: catalog["votes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u32)
                .collect(),
            added: vec![f64::INFINITY; n],
            provider_added: vec![0.0; n],
            provider_latest: vec![0.0; n],
            by_tmdb: Vec::new(),
            new_since: 0.0,
        }
    }

    fn catalog_of(catalog: &Value) -> Catalog {
        let langs = strings(&catalog["langs"]);
        Catalog {
            kind: catalog["type"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect(),
            lang: catalog["lang"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| {
                    usize::try_from(v.as_i64().unwrap())
                        .ok()
                        .map(|i| langs[i].clone())
                })
                .collect(),
            genres: catalog["genres"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(g, v)| {
                    (
                        g.clone(),
                        v.as_array()
                            .unwrap()
                            .iter()
                            .map(|r| r.as_u64().unwrap() as u32)
                            .collect(),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn daily_themes_match_nodes_function() {
        let data = cases();
        let facts = facts_of(&data["catalog"]);
        let idx = catalog_of(&data["catalog"]);
        let (mut answered, mut left) = (0, 0);
        let all = data["themes"].as_array().unwrap();
        assert_eq!(all.len(), 60);
        for (i, c) in all.iter().enumerate() {
            let want_type = c["want"].as_u64().unwrap() as u8;
            let hide_mod = c["hideMod"].as_u64().unwrap() as u32;
            let hide_rem = c["hideRem"].as_u64().unwrap() as u32;
            let ok = |r: u32| {
                (want_type == 0 || idx.kind[r as usize] == want_type)
                    && !(hide_mod > 0 && r % hide_mod == hide_rem)
            };
            let now = c["now"].as_u64().unwrap();
            let tz = c["tz"].as_i64().unwrap() as i32;
            let (genres, langs, catalog_genres) = (
                strings(&c["genres"]),
                strings(&c["langs"]),
                strings(&c["catalogGenres"]),
            );
            let args = ThemeArgs {
                idx: &idx,
                facts: &facts,
                ok: &ok,
                seed: c["seed"].as_str().unwrap(),
                genres: &genres,
                langs: &langs,
                catalog_genres: &catalog_genres,
                count: c["count"].as_u64().unwrap() as usize,
                min_row: c["minRow"].as_u64().unwrap() as usize,
                this_year: year_of(now, tz),
            };
            let got = daily_themes(&args);
            if c["needsName"].as_bool().unwrap() {
                assert_eq!(got, None, "case {i}");
                left += 1;
                continue;
            }
            let want: Vec<Theme> = c["themes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| Theme {
                    key: t["key"].as_str().unwrap().to_string(),
                    title: t["title"].as_str().unwrap().to_string(),
                    ranks: t["ranks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|r| r.as_u64().unwrap() as u32)
                        .collect(),
                })
                .collect();
            assert_eq!(got, Some(want), "case {i} {}", c["seed"]);
            answered += 1;
        }
        assert_eq!((answered, left), (58, 2));
    }

    #[test]
    fn empty_picks_use_no_draw() {
        let mut a = Rng::new("x");
        let mut b = Rng::new("x");
        assert_eq!(a.pick::<u8>(&[]), None);
        assert_eq!(a.next(), b.next());
    }

    #[test]
    fn viewer_countries_match() {
        let data = cases();
        let all = data["countries"].as_array().unwrap();
        assert_eq!(all.len(), 30);
        let (mut answered, mut left) = (0, 0);
        for (i, c) in all.iter().enumerate() {
            let chart = c["chart"].as_str().unwrap();
            let weights: Vec<(String, f64)> = c["weights"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| {
                    (
                        w["code"].as_str().unwrap().to_string(),
                        w["weight"].as_f64().unwrap(),
                    )
                })
                .collect();
            let got = viewer_countries(chart, &weights);
            if chart.is_ascii() {
                assert_eq!(got, Some(strings(&c["out"])), "case {i}");
                answered += 1;
            } else {
                assert_eq!(got, None, "case {i}");
                left += 1;
            }
        }
        assert_eq!((answered, left), (29, 1));
    }

    fn chart_list(v: &Value) -> ChartList {
        let kind = |k: &Value| {
            if k.as_str() == Some("series") {
                Kind::Series
            } else {
                Kind::Movie
            }
        };
        ChartList {
            key: v["key"].as_str().unwrap().to_string(),
            title: v["title"].as_str().unwrap().to_string(),
            tmdb: v["tmdb"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|t| (kind(&t["kind"]), t["id"].as_u64().unwrap() as u32))
                        .collect()
                })
                .unwrap_or_default(),
            names: v["names"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|t| (kind(&t["kind"]), t["name"].as_str().unwrap().to_string()))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    fn online_of(v: &Value) -> Online {
        let netflix = v["netflix"].as_object().map(|n| {
            (
                n["at"].as_f64().unwrap(),
                n["lists"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(c, l)| (c.clone(), chart_list(l)))
                    .collect(),
            )
        });
        let countries = v["countries"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(c, e)| {
                (
                    c.clone(),
                    (
                        e["at"].as_f64().unwrap(),
                        e["lists"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(chart_list)
                            .collect(),
                    ),
                )
            })
            .collect();
        let on_air = v["onAir"].as_object().map(|a| {
            (
                a["at"].as_f64().unwrap(),
                a["list"].as_object().map(|_| chart_list(&a["list"])),
            )
        });
        Online {
            tz_offset_min: 0,
            chart_country: "US".to_string(),
            trending: None,
            netflix,
            countries,
            on_air,
        }
    }

    #[test]
    fn charts_match_nodes_function() {
        let data = cases();
        let all = data["charts"].as_array().unwrap();
        assert_eq!(all.len(), 29);
        let (mut answered, mut left) = (0, 0);
        for (i, c) in all.iter().enumerate() {
            let online = online_of(&c["online"]);
            let asked = strings(&c["asked"]);
            let got = charts_for(&online, &asked, c["now"].as_u64().unwrap());
            if c["expect"].is_null() {
                assert_eq!(got, None, "case {i}");
                left += 1;
            } else {
                let want: Vec<ChartList> = c["expect"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(chart_list)
                    .collect();
                assert_eq!(got, Some(want), "case {i}");
                answered += 1;
            }
        }
        assert_eq!((answered, left), (17, 12));
    }
}
