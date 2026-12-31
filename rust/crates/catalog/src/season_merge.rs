//! A show the provider lists one season at a time, served as one show: the rules of
//! src/content/seasonParts.ts and the parts of src/routes/stalkerV2/seasonMerge.ts that only read
//! the database. title_open.rs asks for the lists and puts them together with these.
//!
//! A merged season's id names the parts it comes from ("m:2:15362.2~20983.5602"), so whoever gets
//! it back knows the season's number and where to ask, whichever half made it.
//!
//! Left to Node (None): names with a character the patterns read another way than JavaScript, and
//! numbers with a fraction.

use crate::cards::hidden_keys;
use crate::catalog_changed::js_string;
use crate::catalog_groups::{active_profile, strip_id};
use crate::catalog_page::json_str;
use crate::episode_info::{episode_number_of, given, number_of};
use crate::js_json::JsObject;
use crate::local_titles::CATEGORY;
use crate::settings::js_trim;
use crate::title_clean::{Rules, compile, exact};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

// ── what a name says ───────────────────────────────────────────────────────────

/// The seasons a series' name says it holds (seasonParts.ts SeasonMarker).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marker {
    pub from: i64,
    /// None: "to current"; equal to `from` for one season.
    pub to: Option<i64>,
}

const SEP: &str = r"(?:^|[\s\-–:|,.(])\s*";
const CURRENT: &str = "cur+ent|onwards";

/// RANGE_RE, SINGLE_RE and SHORT_RE.
static MARKERS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        format!(
            r"{SEP}seasons?\s*0*(\d{{1,3}})\s*(?:-|–|to|&|and|,)\s*(?:s(?:eason)?\s*)?0*(\d{{1,3}}|{CURRENT})\b.*$"
        ),
        format!(
            r"{SEP}season\s*0*(\d{{1,3}})\b\s*(?:(?:to|-|–|&)?\s*({CURRENT})|\+)?\s*[).]?\s*$"
        ),
        format!(
            r"{SEP}s0*(\d{{1,2}})(?:\s*(?:&|and|-|–|to)\s*(?:s?0*(\d{{1,2}})|({CURRENT})))?\s*[).]?\s*$"
        ),
    ]
    .map(|js| compile(&js, false))
});
static TRAILING_YEAR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"\s+[(\[]?(?:19|20)\d{2}[)\]]?$", false));
static MARKER_EDGE: LazyLock<Regex> = LazyLock::new(|| compile(r"[\s\-–:|,.(]+$", false));
static SEASON_NAME: LazyLock<Regex> = LazyLock::new(|| compile(r"season\s*0*(\d{1,3})", true));
static BARE_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"^\s*(?:episode|ep\.?)?\s*\d{1,4}\s*[.:\-–]?\s*(?:(?:episode|ep\.?)\s*\d{1,4})?\s*$",
        true,
    )
});

/// seasonMarkerOf (`name` passes title_clean::exact).
pub fn season_marker(rules: &Rules, name: &str) -> Option<Marker> {
    let key = rules.normalize_title_key(name);
    let key = TRAILING_YEAR.replacen(&key, 1, "");
    let found = MARKERS.iter().find_map(|re| re.captures(&key))?;
    let base = MARKER_EDGE.replacen(&key[..found.get(0)?.start()], 1, "");
    if js_trim(&base).is_empty() {
        return None; // the whole name is "Season 2": nothing to call the show
    }
    let from: i64 = found.get(1)?.as_str().parse().ok()?;
    let to = match found.get(3).or_else(|| found.get(2)) {
        None => Some(from),
        // Words, "to current", are no number.
        Some(end) => end.as_str().parse::<i64>().ok().map(|to| to.max(from)),
    };
    Some(Marker { from, to })
}

/// seasonParts.ts QUALITY_RANK, in lower case.
const QUALITIES: [(&[&str], i64); 5] = [
    (&["4k", "uhd", "2160p"], 5),
    (&["fhd", "1080p", "bluray", "blu-ray", "brrip"], 4),
    (
        &["hd", "720p", "hdrip", "web-dl", "webdl", "webrip", "hdtv"],
        3,
    ),
    (&["sd", "480p", "dvdrip", "dvd-rip", "pdvd"], 2),
    (&["cam", "hdcam", "hdts", "ts"], 1),
];

/// qualityRankOf: 0 (unknown) to 5 (4K), from a name's quality words or a badge.
pub fn quality_rank(rules: &Rules, name: &str, badge: Option<&str>) -> i64 {
    let mut tags = rules.quality_tags(name);
    tags.extend(badge.map(String::from));
    let rank = |tag: &String| {
        let tag = js_trim(tag).to_ascii_lowercase();
        let found = QUALITIES.iter().find(|(q, _)| q.contains(&tag.as_str()));
        found.map_or(0, |(_, rank)| *rank)
    };
    tags.iter().map(rank).max().unwrap_or(0)
}

// ── merged season ids ──────────────────────────────────────────────────────────

pub use portalcast_base::provider_ids::of_other_profile;

/// A part's own season.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub part: String,
    pub season: String,
}

/// encodeSeasonId.
fn encode(n: i64, sources: &[Source]) -> String {
    let sources: Vec<String> = sources
        .iter()
        .map(|s| format!("{}.{}", s.part, s.season))
        .collect();
    format!("m:{n}:{}", sources.join("~"))
}

/// decodeSeasonId: the season's number and its sources, best first.
pub fn decode(id: &str) -> Option<(i64, Vec<Source>)> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (n, rest) = id.strip_prefix("m:")?.split_once(':')?;
    if !digits(n) || n.len() > 4 {
        return None;
    }
    let sources = rest
        .split(['~', '+', ' '])
        .map(|piece| {
            let (part, season) = piece.split_once('.')?;
            let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            let plain = digits(part) && !season.is_empty() && season.bytes().all(word);
            plain.then(|| Source {
                part: part.into(),
                season: season.into(),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some((n.parse().ok()?, sources))
}

// ── the parts of a show ────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// The provider's series id.
    pub id: String,
    pub name: String,
    pub quality: i64,
    /// The title that was opened.
    pub opened: bool,
    pub tmdb: Option<i64>,
}

/// versionLabel.ts categoryNames for one kind; a row without a title counts as none here.
fn category_names(
    conn: &Connection,
    kind: &str,
    profile: Option<i64>,
) -> Option<HashMap<String, String>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT id, title FROM genres WHERE type = ?1 AND (?2 IS NULL OR profileId = ?2) ORDER BY rowid",
        )
        .ok()?;
    let mut rows = statement.query(rusqlite::params![kind, profile]).ok()?;
    let mut names = HashMap::new();
    while let Some(row) = rows.next().ok()? {
        let id: String = row.get(0).ok()?;
        let id = strip_id(&id, kind).to_string();
        match row.get::<_, Option<String>>(1).ok()? {
            Some(title) => names.insert(id, title),
            None => names.remove(&id),
        };
    }
    Some(names)
}

/// seasonMerge.ts findParts: the parts of the show in the language of `movie`, that one first;
/// Some(None) when there is nothing to put together. `slot`: the active profile's id range; a part of
/// another profile is not this portal's to ask for.
pub fn find_parts(
    conn: &Connection,
    rules: &Rules,
    movie: &str,
    slot: i64,
) -> Option<Option<Vec<Part>>> {
    let own = format!("series_{movie}");
    let row: Option<(Option<String>, Option<String>, Option<String>)> = conn
        .prepare_cached("SELECT groupKey, portalCategoryId, name FROM content_meta WHERE id = ?1")
        .ok()?
        .query_row([&own], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()
        .ok()?;
    let Some((Some(group), category, name)) = row else {
        return Some(None);
    };
    if group.is_empty() || category.as_deref() == Some(CATEGORY) {
        return Some(None);
    }
    struct Member {
        id: String,
        name: String,
        category: String,
        tmdb: Option<i64>,
    }
    let members: Vec<Member> = conn
        .prepare_cached(
            "SELECT id, name, portalCategoryId, tmdbId FROM content_meta
             WHERE groupKey = ?1 AND type = 'series' AND portalCategoryId != ?2 ORDER BY rowid",
        )
        .ok()?
        .query_map([group.as_str(), CATEGORY], |r| {
            Ok(Member {
                id: r.get(0)?,
                name: r.get(1)?,
                category: r.get(2)?,
                tmdb: r.get(3)?,
            })
        })
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    if !members.iter().all(|m| exact(&m.name)) {
        return None;
    }
    if !members
        .iter()
        .any(|m| season_marker(rules, &m.name).is_some())
    {
        return Some(None);
    }
    let hidden = hidden_keys(conn)?;
    let profile = active_profile(conn)?;
    let series = category_names(conn, "series", profile)?;
    let movies = category_names(conn, "movie", profile)?;
    let mut languages: HashMap<&str, String> = HashMap::new();
    for m in &members {
        let category = series.get(&m.category).or_else(|| movies.get(&m.category));
        if category.is_some_and(|c| !exact(c)) {
            return None;
        }
        let language = rules.audio_language_of(&m.name, category.map(String::as_str));
        languages.insert(&m.id, language);
    }
    // A part of unknown language belongs to the show's only known language, if it has one.
    let known: HashSet<&String> = languages.values().filter(|l| !l.is_empty()).collect();
    let only = known.iter().next().filter(|_| known.len() == 1);
    let only = only.map_or("", |l| l.as_str());
    let language = |id: &str| -> &str {
        let own = languages.get(id).map_or("", String::as_str);
        if own.is_empty() { only } else { own }
    };
    let want = language(&own);
    let is_ours = |m: &&Member| {
        let id = m.id.strip_prefix("series_").unwrap_or(&m.id);
        !of_other_profile(id, slot)
    };
    let mut parts: Vec<Part> = members
        .iter()
        .filter(is_ours)
        .filter(|m| m.id == own || (!hidden.contains(&m.id) && language(&m.id) == want))
        .map(|m| Part {
            id: m.id.strip_prefix("series_").unwrap_or(&m.id).to_string(),
            name: m.name.clone(),
            quality: quality_rank(rules, &m.name, None),
            opened: m.id == own,
            tmdb: m.tmdb.filter(|id| *id != 0),
        })
        .collect();
    parts.sort_by_key(|p| !p.opened);
    // One part alone too, when its name says which season it is.
    let name = name?;
    if !exact(&name) {
        return None;
    }
    let show = parts.len() > 1 || season_marker(rules, &name).is_some();
    Some(show.then_some(parts))
}

/// The quality of these parts, by their names now.
pub fn qualities(conn: &Connection, rules: &Rules, sources: &[Source]) -> Option<Vec<i64>> {
    let mut statement = conn
        .prepare_cached("SELECT name FROM content_meta WHERE id = ?1")
        .ok()?;
    sources
        .iter()
        .map(|s| {
            let name: Option<Option<String>> = statement
                .query_row([format!("series_{}", s.part)], |r| r.get(0))
                .optional()
                .ok()?;
            let name = name.flatten().unwrap_or_default();
            exact(&name).then(|| quality_rank(rules, &name, None))
        })
        .collect()
}

// ── merging ────────────────────────────────────────────────────────────────────

/// A part with the seasons the provider lists for it.
pub struct PartSeasons {
    pub part: Part,
    pub seasons: Vec<JsObject>,
}

/// providerSeasonNumber; Some(None) for none.
fn provider_number(item: &JsObject) -> Option<Option<i64>> {
    let whole = |n: f64| (n.fract() == 0.0 && n < 1e9).then_some(n as i64);
    let own = item.get("season_number");
    let n = number_of(own)?;
    if n >= 0.0 && given(&[own]).is_some_and(|raw| raw != "\"\"") {
        return whole(n).map(Some);
    }
    let name = match given(&[item.get("name"), item.get("season_name")]) {
        None => String::new(),
        raw => js_string(raw).filter(|name| exact(name))?,
    };
    if let Some(found) = SEASON_NAME.captures(&name) {
        return found.get(1)?.as_str().parse().ok().map(Some);
    }
    // Xtream: the id is the number.
    let id = number_of(item.get("id"))?;
    let is_number = (0.0..100.0).contains(&id) && id.fract() == 0.0;
    Some(is_number.then_some(id as i64))
}

/// numberSeasons: the real number of each season, and whether TMDB's season count, not given, could
/// still change them.
fn number_seasons<'a>(
    rules: &Rules,
    list: &'a PartSeasons,
    count: Option<i64>,
) -> Option<(Vec<(i64, &'a JsObject)>, bool)> {
    let marker = season_marker(rules, &list.part.name);
    let items: Vec<&JsObject> = list
        .seasons
        .iter()
        .filter(|s| given(&[s.get("id")]).is_some())
        .collect();
    let numbers: Vec<Option<i64>> = items
        .iter()
        .map(|item| provider_number(item))
        .collect::<Option<_>>()?;
    let known = || numbers.iter().zip(&items);
    match marker {
        Some(m) if m.to == Some(m.from) && items.len() == 1 => {
            return Some((vec![(m.from, items[0])], false));
        }
        Some(m) if m.to != Some(m.from) && numbers.iter().all(Option::is_some) => {
            let least = numbers.iter().flatten().min().copied().unwrap_or(m.from);
            let most = numbers.iter().flatten().max().copied().unwrap_or(m.from);
            let mut shift = (m.from - least).max(0);
            // Moved past the show's last season it would name seasons there are not.
            if count.is_some_and(|count| most <= count && most + shift > count) {
                shift = 0;
            }
            let moved = known().filter_map(|(n, item)| Some(((*n)? + shift, *item)));
            return Some((moved.collect(), shift > 0 && count.is_none()));
        }
        _ => {}
    }
    let numbered = known().filter_map(|(n, item)| Some(((*n)?, *item)));
    Some((numbered.collect(), false))
}

/// mergeSeasonLists: one list from the parts of a show, the newest season first. True beside it:
/// `count`, how many seasons TMDB lists, is not given and could change it.
pub fn merge_seasons(
    rules: &Rules,
    lists: &[PartSeasons],
    count: Option<i64>,
) -> Option<(Vec<JsObject>, bool)> {
    let mut by_number: BTreeMap<i64, Vec<(&Part, &JsObject)>> = BTreeMap::new();
    let mut undecided = false;
    for list in lists {
        let (numbered, unsure) = number_seasons(rules, list, count)?;
        undecided |= unsure;
        for (n, item) in numbered {
            by_number.entry(n).or_default().push((&list.part, item));
        }
    }
    let mut out = Vec::with_capacity(by_number.len());
    for (n, mut copies) in by_number.into_iter().rev() {
        let alone = Marker {
            from: n,
            to: Some(n),
        };
        copies.sort_by_cached_key(|(part, _)| {
            let exact = season_marker(rules, &part.name) == Some(alone);
            (Reverse(part.quality), !part.opened, !exact)
        });
        let sources = copies
            .iter()
            .map(|(part, item)| {
                Some(Source {
                    part: part.id.clone(),
                    season: js_string(item.get("id"))?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let (best, item) = copies.first()?;
        let name = json_str(&format!("Season {n}"));
        let mut item = (*item).clone();
        item.set("id", Some(json_str(&encode(n, &sources))));
        item.set("video_id", Some(json_str(&best.id)));
        item.set("season_number", Some(format!("\"{n}\"")));
        item.set("name", Some(name.clone()));
        item.set("season_name", Some(name));
        out.push(item);
    }
    Some((out, undecided))
}

/// hasOwnTitle: more than "Episode 25. Episode 25".
fn has_own_title(item: &JsObject) -> Option<bool> {
    let name = match given(&[item.get("name"), item.get("title")]) {
        None => String::new(),
        raw => js_string(raw).filter(|name| exact(name))?,
    };
    Some(!BARE_EPISODE.is_match(&name))
}

/// mergeEpisodeLists: each episode from the best copy that has it, copies given best first with
/// their quality.
pub fn merge_episodes(
    rules: &Rules,
    mut copies: Vec<(i64, Vec<JsObject>)>,
) -> Option<Vec<JsObject>> {
    if copies.len() <= 1 {
        return Some(copies.pop().map(|(_, items)| items).unwrap_or_default());
    }
    let mut chosen: BTreeMap<i64, (i64, &JsObject)> = BTreeMap::new();
    let mut unnumbered: Vec<&JsObject> = Vec::new();
    let mut longest: Vec<i64> = Vec::new();
    let mut most = None;
    for (i, (quality, items)) in copies.iter().enumerate() {
        let mut order = Vec::with_capacity(items.len());
        for item in items {
            let Some(n) = episode_number_of(item)? else {
                if i == 0 {
                    unnumbered.push(item);
                }
                continue;
            };
            order.push(n);
            let badge = match given(&[item.get("quality_badge")]) {
                None | Some("\"\"") => None,
                raw => Some(js_string(raw)?),
            };
            let quality = (*quality).max(quality_rank(rules, "", badge.as_deref()));
            let better = match chosen.get(&n) {
                None => true,
                Some((have, _)) if quality != *have => quality > *have,
                Some((_, have)) => !has_own_title(have)? && has_own_title(item)?,
            };
            if better {
                chosen.insert(n, (quality, item));
            }
        }
        // Ordered as the copy with the most episodes, the first of equals.
        if most.is_none_or(|most| items.len() > most) {
            most = Some(items.len());
            longest = order;
        }
    }
    let descending = longest.len() > 1 && longest.first() > longest.last();
    let mut out: Vec<JsObject> = chosen.into_values().map(|(_, item)| item.clone()).collect();
    if descending {
        out.reverse();
    }
    out.extend(unnumbered.into_iter().cloned());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(json: &str) -> JsObject {
        JsObject::from_js(json).unwrap()
    }

    fn part(id: &str, name: &str, quality: i64, opened: bool) -> Part {
        Part {
            id: id.into(),
            name: name.into(),
            quality,
            opened,
            tmdb: None,
        }
    }

    #[test]
    fn names_say_which_seasons_they_hold() {
        let rules = Rules::new(None);
        let marker = |name: &str| season_marker(&rules, name).map(|m| (m.from, m.to));
        for (name, want) in [
            ("Quiet Harbour: Season 2", Some((2, Some(2)))),
            ("Quiet Harbour S07", Some((7, Some(7)))),
            ("Quiet Harbour S10 2026", Some((10, Some(10)))),
            ("Quiet Harbour : Season 1 to 10", Some((1, Some(10)))),
            ("Quiet Harbour : Season 9 to 3", Some((9, Some(9)))),
            ("Quiet Harbour : Season 04 To Current", Some((4, None))),
            ("Quiet Harbour S1 & S3", Some((1, Some(3)))),
            ("Season 2", None),
            ("Quiet Harbour", None),
        ] {
            assert_eq!(marker(name), want, "{name}");
        }
    }

    #[test]
    fn a_merged_id_gives_back_what_it_names() {
        let source = |part: &str, season: &str| Source {
            part: part.into(),
            season: season.into(),
        };
        let sources = vec![source("15362", "2"), source("20983", "5602")];
        let id = encode(2, &sources);
        assert_eq!(id, "m:2:15362.2~20983.5602");
        assert_eq!(decode(&id), Some((2, sources.clone())));
        // "+" is a space once it was in an address.
        assert_eq!(decode("m:2:15362.2 20983.5602"), Some((2, sources)));
        for odd in [
            "m:2:",
            "m:x:1.2",
            "m:2:1",
            "m:2:.5",
            "m:2:1.2~",
            "m:12345:1.2",
            "2",
        ] {
            assert_eq!(decode(odd), None, "{odd}");
        }
    }

    #[test]
    fn ids_belong_to_a_profile() {
        let second = (1u64 << 48) + 5;
        for (id, slot, other) in [
            ("5", 0, false),
            ("5", 1, true),
            (&*second.to_string(), 0, true),
            (&*second.to_string(), 1, false),
            ("0", 1, false),
            ("", 1, false),
            ("12345:2", 1, false),
            ("05", 1, false),
        ] {
            assert_eq!(of_other_profile(id, slot), other, "{id} {slot}");
        }
    }

    #[test]
    fn a_season_two_parts_have_is_listed_once() {
        let rules = Rules::new(None);
        let lists = [
            PartSeasons {
                part: part("5", "Quiet Harbour S07", 0, true),
                seasons: vec![item(r#"{"id":"1","season_number":"1","name":"Season 1"}"#)],
            },
            PartSeasons {
                part: part("7", "Quiet Harbour Season 7 HD", 3, false),
                seasons: vec![item(r#"{"id":"70","season_number":"7"}"#)],
            },
        ];
        let (merged, undecided) = merge_seasons(&rules, &lists, None).unwrap();
        assert!(!undecided);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].get("id"), Some("\"m:7:7.70~5.1\""));
        assert_eq!(merged[0].get("video_id"), Some("\"7\""));
    }

    #[test]
    fn a_range_below_its_first_season_needs_tmdbs_count() {
        let rules = Rules::new(None);
        let seasons = |from: i64| -> Vec<JsObject> {
            (from..from + 3)
                .map(|n| item(&format!(r#"{{"id":"{n}","season_number":{n}}}"#)))
                .collect()
        };
        for (first, count, want, unsure) in [
            (1, None, vec![6, 5, 4], true),
            (4, None, vec![6, 5, 4], false),
            // Six seasons or more: these are its fourth to sixth. Fewer: its first to third.
            (1, Some(6), vec![6, 5, 4], false),
            (1, Some(5), vec![3, 2, 1], false),
            (1, Some(3), vec![3, 2, 1], false),
            // TMDB lists fewer than there are: it says nothing about these.
            (1, Some(2), vec![6, 5, 4], false),
        ] {
            let list = PartSeasons {
                part: part("9", "Quiet Harbour : Season 04 To Current", 0, true),
                seasons: seasons(first),
            };
            let (merged, undecided) = merge_seasons(&rules, &[list], count).unwrap();
            let numbers: Vec<i64> = merged
                .iter()
                .map(|s| js_string(s.get("season_number")).unwrap().parse().unwrap())
                .collect();
            assert_eq!((numbers, undecided), (want, unsure));
        }
    }

    #[test]
    fn episodes_come_from_the_best_copy_that_has_them() {
        let rules = Rules::new(None);
        let e = |id: &str, name: &str, more: &str| {
            item(&format!(r#"{{"id":"{id}","name":"{name}"{more}}}"#))
        };
        let copies = vec![
            (
                3,
                vec![
                    e("a3", "Episode 3", ""),
                    e("a2", "Episode 2. Two", ""),
                    e("x", "Extra", ""),
                ],
            ),
            (
                3,
                vec![
                    e("b4", "Episode 4", ""),
                    e("b3", "Episode 3. Three", ""),
                    e("b2", "Episode 2. Other", ""),
                    e("b1", "Episode 1", ""),
                    e("y", "Extra", ""),
                ],
            ),
            (0, vec![e("c2", "Episode 2", r#","quality_badge":"4k""#)]),
        ];
        let merged = merge_episodes(&rules, copies).unwrap();
        let ids: Vec<&str> = merged.iter().filter_map(|i| i.get("id")).collect();
        assert_eq!(ids, ["\"b4\"", "\"b3\"", "\"c2\"", "\"b1\"", "\"x\""]);
    }
}
