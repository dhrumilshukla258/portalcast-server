//! What an app shows of a season's episodes beyond what the provider or the library says
//! (src/content/tmdbEpisodes.ts): plain names instead of a stamp repeated on every episode, then
//! the still, name, description, length and date TMDB has for each, and the measured quality of
//! the ones that were played (src/content/mediaInfo.ts withVideoInfo). Used for My Library's shows
//! (local_titles.rs) and the provider's (title_open.rs).
//!
//! A season TMDB was not asked for yet is `Season::Missing`: the caller decides who asks.
//!
//! Left to Node (None): names with a character the patterns read another way than JavaScript, and
//! values of a type or form this cannot turn into JavaScript's text or number for certain.

use crate::catalog_changed::{cached_text, js_string};
use crate::catalog_page::{
    Cell, ImageCtx, js_number, json_str, normalize_id, proxied_image_url, quality_label,
};
use crate::js_json::{JsObject, falsy};
use crate::settings::js_trim;
use crate::title_clean::{compile, exact};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// The largest whole number a JavaScript number holds exactly.
const MAX_SAFE: u64 = (1 << 53) - 1;

// ── values as JavaScript reads them ────────────────────────────────────────────

/// `!!value` of a member as written.
pub(crate) fn truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|r| !falsy(r))
}

/// `a ?? b ?? ...` of members as written.
pub(crate) fn given<'a>(values: &[Option<&'a str>]) -> Option<&'a str> {
    values
        .iter()
        .copied()
        .find(|v| v.is_some_and(|v| v != "null"))
        .flatten()
}

/// `Number(value)`, NaN too. None: an object, a list, or a text this cannot be sure of.
pub(crate) fn number_of(raw: Option<&str>) -> Option<f64> {
    let Some(raw) = raw else {
        return Some(f64::NAN);
    };
    match raw {
        "null" | "false" => return Some(0.0),
        "true" => return Some(1.0),
        _ => {}
    }
    match raw.as_bytes().first()? {
        b'{' | b'[' => None,
        b'"' => {
            let text: String = serde_json::from_str(raw).ok()?;
            let text = js_trim(&text);
            if text.is_empty() {
                return Some(0.0);
            }
            let bare = text.strip_prefix(['-', '+']).unwrap_or(text);
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            let plain = match bare.split_once('.') {
                Some((whole, part)) => digits(whole) && digits(part),
                None => digits(bare),
            };
            if plain {
                return text.parse().ok();
            }
            // What any other number is written with ("1e3", "0x1f", ".5").
            let could_be = |c: char| c.is_ascii_hexdigit() || "xXoO+-.".contains(c);
            let not_one = !text.chars().all(could_be) && bare != "Infinity";
            not_one.then_some(f64::NAN)
        }
        _ => raw.parse().ok(),
    }
}

/// A number above 0 that is whole; 0 for any other number. None: one with a fraction.
fn count_of(raw: Option<&str>) -> Option<i64> {
    let n = number_of(raw)?;
    if n.is_nan() || n <= 0.0 {
        return Some(0);
    }
    (n.fract() == 0.0 && n <= MAX_SAFE as f64).then_some(n as i64)
}

/// `String(item.name || item.title || "")`, when the patterns below read it as JavaScript does.
fn name_of(item: &JsObject) -> Option<String> {
    let raw = [item.get("name"), item.get("title")]
        .into_iter()
        .flatten()
        .find(|raw| !falsy(raw));
    match raw {
        None => Some(String::new()),
        // The patterns' case folding differs from JavaScript's on two characters.
        raw => js_string(raw).filter(|name| exact(name)),
    }
}

// ── numbers and names ──────────────────────────────────────────────────────────

/// Pattern text from tmdbEpisodes.ts, all without case.
fn pattern(js: &str) -> Regex {
    compile(js, true)
}

static SEASON_IN_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"\bseason\s*:?\s*(\d{1,3})\b"));
static NUMBER_IN_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"(\d{1,3})\b"));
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

/// tmdbEpisodes.ts seasonNumberOf; 0 for none.
pub(crate) fn season_number_of(item: &JsObject) -> Option<i64> {
    let own = count_of(given(&[item.get("season_number"), item.get("number")]))?;
    if own > 0 {
        return Some(own);
    }
    let name = name_of(item)?;
    let found = SEASON_IN_NAME
        .captures(&name)
        .or_else(|| NUMBER_IN_NAME.captures(&name));
    match found {
        Some(found) => found.get(1)?.as_str().parse().ok(),
        None => Some(0),
    }
}

/// tmdbEpisodes.ts episodeNumberOf; Some(None) for none (a name can say 0).
pub(crate) fn episode_number_of(item: &JsObject) -> Option<Option<i64>> {
    let name = name_of(item)?;
    for re in [&SXXEYY, &LEADING_EPISODE, &LEADING_NUMBER] {
        if let Some(found) = re.captures(&name) {
            return found.get(1)?.as_str().parse().ok().map(Some);
        }
    }
    let n = count_of(given(&[
        item.get("episode_num"),
        item.get("episode_number"),
        item.get("series_number"),
    ]))?;
    Some((n > 0).then_some(n))
}

/// tmdbEpisodes.ts strippedTitle.
fn stripped_title(name: &str) -> String {
    let name = SXXEYY.replacen(name, 1, " ");
    let name = LEADING_EPISODE.replacen(&name, 1, "");
    let name = LEADING_NUMBER.replacen(&name, 1, "");
    let name = SPACES.replace_all(&name, " ");
    LEADING_MARKS.replacen(js_trim(&name), 1, "").into_owned()
}

/// tmdbEpisodes.ts isPlaceholderTitle.
fn is_placeholder(stripped: &str) -> bool {
    stripped.is_empty()
        || ONLY_NUMBERS.is_match(stripped)
        || GENERIC_EPISODE.is_match(stripped)
        || SEASON_ONLY.is_match(stripped)
        || SHOW_AND_SEASON.is_match(stripped)
}

/// tmdbEpisodes.ts repeatedTitlesOf: titles on three or more episodes, in lower case.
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
    if truthy(item.get("title")) {
        item.set("title", Some(json_str(name)));
    }
}

/// plainEpisodeNames: a show and season stamped on every episode becomes "Episode N".
pub(crate) fn plain_episode_names(items: &mut [JsObject]) -> Option<()> {
    let repeated = repeated_titles(items)?;
    for item in items {
        let Some(n) = episode_number_of(item)?.filter(|n| *n != 0) else {
            continue;
        };
        let stripped = stripped_title(&name_of(item)?);
        if !stripped.is_empty()
            && (SEASON_ONLY.is_match(&stripped)
                || SHOW_AND_SEASON.is_match(&stripped)
                || repeated.contains(&stripped.to_lowercase()))
        {
            rename(item, &format!("Episode {n}"));
        }
    }
    Some(())
}

// ── TMDB's season ──────────────────────────────────────────────────────────────

/// tmdbIdForSeries: the show's own TMDB id, else that of a version in its group.
pub(crate) fn tmdb_id_of(conn: &Connection, series: &str) -> Option<Option<i64>> {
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

/// What is stored of a season on TMDB.
pub(crate) enum Season {
    Episodes(Vec<Value>),
    /// TMDB was asked and has none.
    None,
    /// TMDB was not asked yet.
    Missing,
}

/// The season as xtream_cache or Node (provider_door.rs `TmdbSeason`) has it.
pub(crate) fn read_season(text: &str) -> Season {
    match serde_json::from_str(text) {
        Ok(Value::Array(list)) => Season::Episodes(list),
        Ok(Value::Object(_)) => Season::None,
        _ => Season::Missing,
    }
}

pub(crate) fn stored_season(conn: &Connection, tmdb: i64, season: i64) -> Option<Season> {
    let stored = cached_text(conn, &format!("tmdb_tv_season_{tmdb}_{season}"))?;
    Some(stored.map_or(Season::Missing, |text| read_season(&text)))
}

/// tmdbEpisodes.ts applyTmdbEpisodes, over items that have their plain names.
pub(crate) fn apply_tmdb_episodes(
    items: &mut [JsObject],
    episodes: &[Value],
    images: &ImageCtx,
) -> Option<()> {
    // A number given twice: the later one counts.
    let mut by_number: HashMap<i64, &Value> = HashMap::new();
    for e in episodes {
        by_number.insert(e.get("number")?.as_i64()?, e);
    }
    let repeated = repeated_titles(items)?;
    for item in items {
        let Some((n, e)) = episode_number_of(item)?
            .filter(|n| *n != 0)
            .and_then(|n| Some((n, *by_number.get(&n)?)))
        else {
            continue;
        };
        let text = |key: &str| -> Option<Option<&str>> {
            match e.get(key) {
                None | Some(Value::Null) => Some(None),
                Some(Value::String(s)) => Some(Some(s.as_str()).filter(|s| !s.is_empty())),
                Some(_) => None,
            }
        };
        let stripped = stripped_title(&name_of(item)?);
        if let Some(still) = text("still")?
            && !truthy(item.get("local_still"))
        {
            let url = proxied_image_url(still, images)?;
            item.set("screenshot_uri", Some(json_str(&url)));
        }
        let own = match item.get("description").filter(|raw| !falsy(raw)) {
            None => String::new(),
            raw => js_string(raw)?,
        };
        if let Some(overview) = text("overview")?
            && js_trim(&own).is_empty()
        {
            item.set("description", Some(json_str(overview)));
        }
        if let Some(tmdb_name) = text("name")?
            && (is_placeholder(&stripped) || repeated.contains(&stripped.to_lowercase()))
        {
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
        let time = number_of(item.get("time"))?;
        if (time.is_nan() || time <= 0.0)
            && let Some(runtime) = e.get("runtime").and_then(Value::as_f64)
            && runtime != 0.0
        {
            item.set("time", Some(json_str(&js_number(runtime)?)));
        }
        if let Some(aired) = text("airDate")?
            && !truthy(item.get("air_date"))
        {
            item.set("air_date", Some(json_str(aired)));
        }
    }
    Some(())
}

// ── measured quality ───────────────────────────────────────────────────────────

/// mediaInfo.ts normalizeId, also for the longer ids of a second profile (profileIds.ts).
fn normal_id(id: &str) -> Option<String> {
    normalize_id(id).or_else(|| {
        let digits = js_trim(id).trim_start_matches('0');
        let n: u64 = digits.parse().ok().filter(|n| *n <= MAX_SAFE)?;
        Some(n.to_string())
    })
}

/// mediaInfo.ts withVideoInfo of episodes, by their `id`.
pub(crate) fn with_episode_video(
    conn: &Connection,
    items: &mut [JsObject],
    profile: i64,
) -> Option<()> {
    if items.is_empty() {
        return Some(());
    }
    // As Node: every stored id in its normal form, the later of two counts.
    let mut statement = conn
        .prepare_cached(
            "SELECT itemId, width, height, fps, codec FROM media_info
             WHERE profileId = ?1 AND itemType = 'episode' ORDER BY rowid",
        )
        .ok()?;
    let mut rows = statement.query([profile]).ok()?;
    let wanted: Vec<Option<String>> = items
        .iter()
        .map(|item| match given(&[item.get("id")]) {
            None => Some(None),
            id => normal_id(&js_string(id)?).map(Some),
        })
        .collect::<Option<_>>()?;
    let mut video: HashMap<String, String> = HashMap::new();
    while let Some(row) = rows.next().ok()? {
        let c = |i: usize| row.get_ref(i).ok().and_then(Cell::of);
        let Cell::Text(id) = c(0)? else { return None };
        let id = normal_id(&id)?;
        if !wanted.iter().flatten().any(|w| *w == id) {
            continue;
        }
        let (width, height) = (c(1)?, c(2)?);
        let label = quality_label(width.number()??, height.number()??);
        let json = format!(
            "{{\"width\":{},\"height\":{},\"fps\":{},\"codec\":{},\"label\":\"{label}\"}}",
            width.json()?,
            height.json()?,
            c(3)?.json()?,
            c(4)?.json()?
        );
        video.insert(id, json);
    }
    for (item, id) in items.iter_mut().zip(&wanted) {
        if let Some(json) = id.as_ref().and_then(|id| video.get(id)) {
            item.set("video", Some(json.clone()));
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(json: &str) -> JsObject {
        JsObject::from_js(json).unwrap()
    }

    #[test]
    fn numbers_are_javascripts() {
        for (raw, want) in [
            ("7", 7.0),
            ("\" 14 \"", 14.0),
            ("\"\"", 0.0),
            ("null", 0.0),
            ("true", 1.0),
            ("\"-2.5\"", -2.5),
        ] {
            assert_eq!(number_of(Some(raw)), Some(want), "{raw}");
        }
        for raw in ["\"12:3\"", "\"none\"", "\"1 2\""] {
            assert!(number_of(Some(raw)).unwrap().is_nan(), "{raw}");
        }
        assert!(number_of(None).unwrap().is_nan());
        for raw in ["\"1e3\"", "\"0x1f\"", "\"Infinity\"", "[1]", "{}"] {
            assert_eq!(number_of(Some(raw)), None, "{raw}");
        }
    }

    #[test]
    fn seasons_and_episodes_are_numbered_as_node_numbers_them() {
        for (json, want) in [
            (r#"{"season_number":"4","name":"Season 9"}"#, Some(4)),
            (r#"{"season_number":null,"number":3}"#, Some(3)),
            (r#"{"name":"Season 5. A Show : Season 05"}"#, Some(5)),
            (r#"{"name":"24"}"#, Some(24)),
            (r#"{"name":"Specials","season_number":"0"}"#, Some(0)),
            (r#"{"name":"Season 1984"}"#, Some(984)),
            (r#"{"season_number":1.5}"#, None),
        ] {
            assert_eq!(season_number_of(&item(json)), want, "{json}");
        }
        for (json, want) in [
            (r#"{"name":"Episode 13. Friends"}"#, Some(Some(13))),
            (
                r#"{"name":"A Show S02E07","series_number":2}"#,
                Some(Some(7)),
            ),
            (r#"{"name":"Episode 0"}"#, Some(Some(0))),
            (r#"{"name":"Pilot","series_number":"3"}"#, Some(Some(3))),
            (
                r#"{"name":"Pilot","episode_number":4,"series_number":3}"#,
                Some(Some(4)),
            ),
            (r#"{"name":"Pilot"}"#, Some(None)),
            ("{\"name\":\"Epi\u{17f}ode 3\"}", None),
        ] {
            assert_eq!(episode_number_of(&item(json)), want, "{json}");
        }
    }

    #[test]
    fn a_stamp_on_every_episode_goes() {
        let mut items: Vec<JsObject> = (1..=3)
            .map(|n| {
                item(&format!(
                    r#"{{"name":"Episode {n}. The Show","title":"x"}}"#
                ))
            })
            .collect();
        items.push(item(r#"{"name":"Episode 4. Roadies: Season 1"}"#));
        items.push(item(r#"{"name":"Episode 5. A Real Name"}"#));
        plain_episode_names(&mut items).unwrap();
        let names: Vec<&str> = items.iter().filter_map(|i| i.get("name")).collect();
        assert_eq!(names[..2], ["\"Episode 1\"", "\"Episode 2\""]);
        assert_eq!(names[3..], ["\"Episode 4\"", "\"Episode 5. A Real Name\""]);
        assert_eq!(items[0].get("title"), Some("\"Episode 1\""));
    }

    #[test]
    fn ids_of_a_second_profile_are_exact() {
        assert_eq!(
            normal_id("2533274790395911").as_deref(),
            Some("2533274790395911")
        );
        assert_eq!(normal_id("episode_007").as_deref(), Some("7"));
        assert_eq!(normal_id("99007199254740993"), None);
    }
}
