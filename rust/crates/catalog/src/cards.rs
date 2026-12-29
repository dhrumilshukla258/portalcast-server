//! Discover's cards, read from the database as Node makes them (routes/discover/index.ts
//! `toMediaItem` and `cardsOf`, content/catalog/cards.ts `titleRowsFromDb`), and the versions
//! picker (`GET /api/v2/discover/variants`: `variantRowsFromDb`, seasonParts.ts `onePerLanguage`).
//!
//! A card is the title's content_meta row, its genre and country tags and, for a movie, the
//! measured video quality (mediaInfo.ts withVideoInfo). The channel in the name shows as a
//! logo: the logos are Node's state, which reaches Rust in the answer stamp (`channelLogos`,
//! content/channels.ts channelStampState).
//!
//! Left to Node (None): a name with a
//! character this engine's case folding reads differently (`title_clean::exact`), stored
//! values of a type Node would turn into something else (text in a number column), and the
//! cases catalog_page.rs leaves to Node (images, media_info ids).

use crate::catalog_page::{
    Cell, ImageCtx, MediaIds, PageCtx, json_str, proxied_image_url, to_fixed1, with_video_info,
};
use crate::js_json::JsObject;
use crate::local_titles;
use crate::settings::js_trim;
use crate::title_clean::{self, Rules, compile};
use regex::Regex;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// What a card needs besides the database.
pub struct CardCtx<'a> {
    pub images: ImageCtx<'a>,
    pub rules: &'a Rules,
    /// The stamp's `channelLogos` (api.rs Stamp::channel_logos).
    pub logos: &'a HashMap<String, String>,
    /// `await getActiveProfileId()`.
    pub profile_id: Option<i64>,
    pub media_ids: &'a MediaIds,
}

// ── rows ───────────────────────────────────────────────────────────────────────

const COLUMNS: &str = "id, type, name, trimmedName, year, poster, backdrop, backdropHd, portalCategoryId, `cast`, director, overview, tagline, ageRating, runtime, studios, collection, writers, premiered, logo, tmdbId, rating, ratingCount, imdbId, imdbRating, imdbVotes, rtRating, metascore, originalLanguage";
const ID: usize = 0;
const TYPE: usize = 1;
const NAME: usize = 2;
const TRIMMED: usize = 3;
const YEAR: usize = 4;
const POSTER: usize = 5;
const BACKDROP: usize = 6;
const BACKDROP_HD: usize = 7;
const CATEGORY: usize = 8;
const CAST: usize = 9;
const DIRECTOR: usize = 10;
const OVERVIEW: usize = 11;
const TAGLINE: usize = 12;
const AGE: usize = 13;
const RUNTIME: usize = 14;
const STUDIOS: usize = 15;
const COLLECTION: usize = 16;
const WRITERS: usize = 17;
const PREMIERED: usize = 18;
const LOGO: usize = 19;
const TMDB_ID: usize = 20;
const RATING: usize = 21;
const RATING_COUNT: usize = 22;
const IMDB_ID: usize = 23;
const IMDB_RATING: usize = 24;
const IMDB_VOTES: usize = 25;
const RT_RATING: usize = 26;
const METASCORE: usize = 27;
const ORIGINAL_LANGUAGE: usize = 28;

struct Row(Vec<Cell>);

impl Row {
    fn text(&self, i: usize) -> Option<&str> {
        match &self.0[i] {
            Cell::Text(s) => Some(s),
            _ => None,
        }
    }
}

/// A title of My Library (`portalCategoryId === LOCAL_CATEGORY`).
fn is_local(row: &Row) -> bool {
    row.text(CATEGORY) == Some(local_titles::CATEGORY)
}

fn in_list(n: usize) -> String {
    vec!["?"; n].join(", ")
}

fn read_rows(conn: &Connection, tail: &str, params: &[String]) -> Option<Vec<Row>> {
    let sql = format!("SELECT {COLUMNS} FROM content_meta {tail}");
    let mut statement = conn.prepare(&sql).ok()?;
    let mut rows = statement.query(rusqlite::params_from_iter(params)).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let cells: Vec<Cell> = (0..=ORIGINAL_LANGUAGE)
            .map(|i| row.get_ref(i).ok().and_then(Cell::of))
            .collect::<Option<_>>()?;
        if !matches!(cells[ID], Cell::Text(_)) {
            return None;
        }
        out.push(Row(cells));
    }
    Some(out)
}

/// Tags of these titles in stored order (the genre / country tables), a NULL value as "".
fn tags_of(conn: &Connection, table: &str, ids: &[String]) -> Option<HashMap<String, Vec<String>>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for chunk in ids.chunks(500) {
        let sql = format!(
            "SELECT contentId, value FROM {table} WHERE contentId IN ({}) ORDER BY rowid",
            in_list(chunk.len())
        );
        let mut statement = conn.prepare(&sql).ok()?;
        let mut rows = statement.query(rusqlite::params_from_iter(chunk)).ok()?;
        while let Some(row) = rows.next().ok()? {
            let Cell::Text(id) = row.get_ref(0).ok().and_then(Cell::of)? else {
                return None;
            };
            let value = match row.get_ref(1).ok().and_then(Cell::of)? {
                Cell::Null => String::new(),
                Cell::Text(s) => s,
                _ => return None,
            };
            map.entry(id).or_default().push(value);
        }
    }
    Some(map)
}

// ── a card ─────────────────────────────────────────────────────────────────────

/// channels.ts channelLogo, from the stamp's pre-origin values: Some(None) is no logo, None is
/// left to Node.
pub fn channel_logo(channel: &str, ctx: &CardCtx) -> Option<Option<String>> {
    let Some(value) = ctx.logos.get(channel) else {
        return Some(None);
    };
    if let Some(tmdb) = value.strip_prefix('=') {
        return Some(Some(tmdb.to_string()));
    }
    if value.starts_with("http") {
        return Some(Some(proxied_image_url(value, &ctx.images)?));
    }
    Some(Some(value.clone()))
}

/// `proxiedImageUrl(value, origin)` for a stored address: Some(None) when it is falsy.
fn image(cell: &Cell, ctx: &CardCtx) -> Option<Option<String>> {
    match cell {
        Cell::Text(s) if !s.is_empty() => Some(Some(proxied_image_url(s, &ctx.images)?)),
        c if !c.truthy() => Some(None),
        _ => None,
    }
}

/// A stored text that may be NULL, as "".
fn text_or_empty(cell: &Cell) -> Option<&str> {
    match cell {
        Cell::Null => Some(""),
        Cell::Text(s) => Some(s),
        _ => None,
    }
}

/// ratingFields' rating_best / rating_source (titleRatings.ts bestRating).
fn best_rating(row: &Row) -> Option<Option<(String, &'static str)>> {
    let c = |i: usize| &row.0[i];
    let votes = |cell: &Cell| Some(cell.number()?.unwrap_or(0.0));
    Some(
        if c(IMDB_RATING).positive()? && votes(c(IMDB_VOTES))? >= 20.0 {
            Some((to_fixed1(c(IMDB_RATING).number()??)?, "IMDb"))
        } else if c(TMDB_ID).truthy() && c(RATING).positive()? && votes(c(RATING_COUNT))? >= 5.0 {
            Some((to_fixed1(c(RATING).number()??)?, "TMDB"))
        } else if !c(TMDB_ID).truthy() && c(RATING).positive()? {
            Some((to_fixed1(c(RATING).number()??)?, "TVmaze"))
        } else {
            None
        },
    )
}

/// discover/index.ts toMediaItem.
fn card(
    row: &Row,
    genres: &HashMap<String, Vec<String>>,
    countries: &HashMap<String, Vec<String>>,
    ctx: &CardCtx,
) -> Option<JsObject> {
    let c = |i: usize| &row.0[i];
    let id = row.text(ID)?;
    let name = row.text(NAME)?;
    let (network, shown) =
        ctx.rules
            .card_title(name, text_or_empty(c(TRIMMED))?, text_or_empty(c(YEAR))?)?;
    let network_logo = match &network {
        Some(n) => channel_logo(n, ctx)?.filter(|l| !l.is_empty()),
        None => None,
    };
    let poster = image(c(POSTER), ctx)?.unwrap_or_default();
    let backdrop = image(c(BACKDROP), ctx)?;
    let backdrop_hd = image(c(BACKDROP_HD), ctx)?;
    let logo = image(c(LOGO), ctx)?;
    let best = best_rating(row)?;
    let tags = |map: &HashMap<String, Vec<String>>| {
        json_str(&map.get(id).map(|v| v.join(", ")).unwrap_or_default())
    };

    let mut o = JsObject::from_js("{}")?;
    o.set("id", Some(json_str(id)));
    o.set("type", Some(c(TYPE).json()?));
    o.set("name", Some(json_str(&shown)));
    o.set("title", Some(json_str(&shown)));
    o.set("network", network.as_deref().map(json_str));
    o.set("network_logo", network_logo.as_deref().map(json_str));
    o.set("screenshot_uri", Some(json_str(&poster)));
    o.set("backdrop_path", backdrop.as_deref().map(json_str));
    o.set("backdrop_hd_path", backdrop_hd.as_deref().map(json_str));
    o.set("year", Some(c(YEAR).json()?));
    o.set("genres_str", Some(tags(genres)));
    o.set("country", Some(tags(countries)));
    o.set("category", c(CATEGORY).or_undefined()?);
    o.set("actors", c(CAST).or_undefined()?);
    o.set("director", c(DIRECTOR).or_undefined()?);
    o.set("description", c(OVERVIEW).or_undefined()?);
    if let Some((value, source)) = best {
        o.set("rating_best", Some(json_str(&value)));
        o.set("rating_source", Some(json_str(source)));
    }
    o.set("imdb_id", c(IMDB_ID).or_undefined()?);
    o.set("rt_rating", c(RT_RATING).or_undefined()?);
    o.set("metascore", c(METASCORE).or_undefined()?);
    if is_local(row) {
        o.set("is_local", Some("1".into()));
    }
    o.set("tagline", c(TAGLINE).or_undefined()?);
    o.set("rating_mpaa", c(AGE).or_undefined()?);
    o.set("runtime", c(RUNTIME).or_undefined()?);
    o.set("studios", c(STUDIOS).or_undefined()?);
    o.set("collection", c(COLLECTION).or_undefined()?);
    o.set("writers", c(WRITERS).or_undefined()?);
    o.set("premiered", c(PREMIERED).or_undefined()?);
    o.set("logo_path", logo.as_deref().map(json_str));
    Some(o)
}

fn page_ctx<'a>(ctx: &'a CardCtx<'a>) -> PageCtx<'a> {
    PageCtx {
        images: ImageCtx {
            origin: ctx.images.origin,
            secret: ctx.images.secret,
            image_cache: ctx.images.image_cache,
        },
        series_flag: "",
        profile_id: ctx.profile_id.unwrap_or(0),
        rules: ctx.rules,
        media_ids: ctx.media_ids,
        categories: None,
    }
}

/// The cards of these rows, in order, with `video` on movies (mediaInfo.ts withVideoInfo).
fn cards_of_rows(conn: &Connection, rows: &[&Row], ctx: &CardCtx) -> Option<Vec<JsObject>> {
    let ids: Vec<String> = rows
        .iter()
        .map(|r| r.text(ID).map(String::from))
        .collect::<Option<_>>()?;
    let genres = tags_of(conn, "content_genres", &ids)?;
    let countries = tags_of(conn, "content_countries", &ids)?;
    let mut out: Vec<Option<JsObject>> = rows
        .iter()
        .map(|r| card(r, &genres, &countries, ctx).map(Some))
        .collect::<Option<_>>()?;
    // Only movies are measured (`x.type === "movie"`).
    let movies: Vec<usize> = (0..rows.len())
        .filter(|i| rows[*i].text(TYPE) == Some("movie"))
        .collect();
    let mut measured: Vec<JsObject> = movies
        .iter()
        .map(|i| out[*i].take())
        .collect::<Option<_>>()?;
    with_video_info(conn, &mut measured, &page_ctx(ctx))?;
    for (i, o) in movies.into_iter().zip(measured) {
        out[i] = Some(o);
    }
    out.into_iter().collect()
}

/// Cards for these ids in this order (ids without a row left out), as JSON objects, with `video` on movies (withVideoInfo).
pub fn cards(conn: &Connection, ids: &[String], ctx: &CardCtx) -> Option<Vec<(String, JsObject)>> {
    let mut by_id: HashMap<String, Row> = HashMap::new();
    let mut unique: Vec<&String> = Vec::new();
    for id in ids {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    for chunk in unique.chunks(500) {
        let params: Vec<String> = chunk.iter().map(|s| (*s).clone()).collect();
        let tail = format!("WHERE id IN ({})", in_list(params.len()));
        for row in read_rows(conn, &tail, &params)? {
            by_id.insert(row.text(ID)?.to_string(), row);
        }
    }
    let found: Vec<(&String, &Row)> = ids
        .iter()
        .filter_map(|id| by_id.get(id).map(|r| (id, r)))
        .collect();
    let rows: Vec<&Row> = found.iter().map(|(_, r)| *r).collect();
    let objects = cards_of_rows(conn, &rows, ctx)?;
    Some(
        found
            .into_iter()
            .zip(objects)
            .map(|((id, _), o)| (id.clone(), o))
            .collect(),
    )
}

/// overrides.ts getHiddenContentKeySet, read from the database (Node keeps it per override
/// generation in memory; every write goes through the model's hooks, so both agree).
pub fn hidden_keys(conn: &Connection) -> Option<HashSet<String>> {
    let mut statement = conn
        .prepare("SELECT item_key FROM content_overrides WHERE hidden = 1 AND item_type IN ('movie', 'series')")
        .ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut keys = HashSet::new();
    while let Some(row) = rows.next().ok()? {
        let Cell::Text(key) = row.get_ref(0).ok().and_then(Cell::of)? else {
            return None;
        };
        keys.insert(key);
    }
    Some(keys)
}

// ── versions ───────────────────────────────────────────────────────────────────

/// versionLabel.ts categoryNames: category id -> title (a later row wins; a NULL title stays).
type Names = HashMap<String, Option<String>>;

/// storage.ts readGenres' id: "1_movie_10" and "movie_10" are "10".
fn category_id(id: &str, kind: &str) -> String {
    let digits = id.bytes().take_while(u8::is_ascii_digit).count();
    let own = format!("_{kind}_");
    let rest = if digits > 0 && id[digits..].starts_with(&own) {
        &id[digits + own.len()..]
    } else {
        id
    };
    rest.strip_prefix(&format!("{kind}_"))
        .unwrap_or(rest)
        .to_string()
}

fn category_names(conn: &Connection, kind: &str, profile_id: Option<i64>) -> Option<Names> {
    let mut sql = "SELECT id, title FROM genres WHERE type = ?1".to_string();
    if profile_id.is_some() {
        sql.push_str(" AND profileId = ?2");
    }
    sql.push_str(" ORDER BY rowid");
    let mut statement = conn.prepare(&sql).ok()?;
    let mut rows = match profile_id {
        Some(p) => statement.query(rusqlite::params![kind, p]),
        None => statement.query(rusqlite::params![kind]),
    }
    .ok()?;
    let mut names = Names::new();
    while let Some(row) = rows.next().ok()? {
        let Cell::Text(id) = row.get_ref(0).ok().and_then(Cell::of)? else {
            return None;
        };
        let title = match row.get_ref(1).ok().and_then(Cell::of)? {
            Cell::Null => None,
            Cell::Text(t) => Some(t),
            _ => return None,
        };
        names.insert(category_id(&id, kind), title);
    }
    Some(names)
}

/// `String(row.portalCategoryId)`.
fn category_key(row: &Row) -> Option<String> {
    match &row.0[CATEGORY] {
        Cell::Null => Some("null".into()),
        Cell::Text(s) => Some(s.clone()),
        _ => None,
    }
}

const SEP: &str = r"(?:^|[\s\-–:|,.(])\s*";
const CURRENT: &str = "cur+ent|onwards";

/// seasonParts.ts RANGE_RE, SINGLE_RE and SHORT_RE.
static MARKERS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        compile(
            &format!(
                r"{SEP}seasons?\s*0*(\d{{1,3}})\s*(?:-|–|to|&|and|,)\s*(?:s(?:eason)?\s*)?0*(\d{{1,3}}|{CURRENT})\b.*$"
            ),
            false,
        ),
        compile(
            &format!(
                r"{SEP}season\s*0*(\d{{1,3}})\b\s*(?:(?:to|-|–|&)?\s*({CURRENT})|\+)?\s*[).]?\s*$"
            ),
            false,
        ),
        compile(
            &format!(
                r"{SEP}s0*(\d{{1,2}})(?:\s*(?:&|and|-|–|to)\s*(?:s?0*(\d{{1,2}})|({CURRENT})))?\s*[).]?\s*$"
            ),
            false,
        ),
    ]
});
static TRAILING_YEAR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"\s+[(\[]?(?:19|20)\d{2}[)\]]?$", false));
static MARKER_EDGE: LazyLock<Regex> = LazyLock::new(|| compile(r"[\s\-–:|,.(]+$", false));

/// seasonParts.ts seasonMarkerOf, as whether there is one (`name` passes title_clean::exact).
fn has_season_marker(rules: &Rules, name: &str) -> bool {
    let key = rules.normalize_title_key(name);
    let key = TRAILING_YEAR.replacen(&key, 1, "");
    for re in MARKERS.iter() {
        let Some(m) = re.captures(&key) else { continue };
        let start = m.get(0).map_or(0, |w| w.start());
        let base = MARKER_EDGE.replacen(&key[..start], 1, "");
        if js_trim(&base).is_empty() {
            return false; // the whole name is "Season 2": nothing to call the show
        }
        return m
            .get(1)
            .and_then(|n| n.as_str().parse::<u32>().ok())
            .is_some_and(|from| from < 1000);
    }
    false
}

/// seasonParts.ts onePerLanguage over (id, name, type, language): the indexes to keep.
fn one_per_language(
    rules: &Rules,
    rows: &[(String, String, Option<String>)],
    language: &[String],
) -> Vec<usize> {
    let any_series_part = rows.iter().any(|(_, name, kind)| {
        kind.as_deref().is_none_or(|k| k == "series") && has_season_marker(rules, name)
    });
    if !any_series_part {
        return (0..rows.len()).collect();
    }
    let known: HashSet<&str> = language
        .iter()
        .map(String::as_str)
        .filter(|l| !l.is_empty())
        .collect();
    let only = if known.len() == 1 {
        known.iter().next().copied().unwrap_or("")
    } else {
        ""
    };
    let langs: Vec<&str> = language
        .iter()
        .map(|l| if l.is_empty() { only } else { l.as_str() })
        .collect();
    let mut kept: HashMap<&str, usize> = HashMap::new();
    for (i, l) in langs.iter().enumerate() {
        let Some(&have) = kept.get(l) else {
            kept.insert(l, i);
            continue;
        };
        if have == 0 {
            continue; // the representative stays
        }
        if has_season_marker(rules, &rows[have].1) && !has_season_marker(rules, &rows[i].1) {
            kept.insert(l, i);
        }
    }
    (0..rows.len())
        .filter(|i| kept.get(langs[*i]) == Some(i))
        .collect()
}

const NO_VARIANTS: &str = "{\"variants\":[]}";

/// The whole body of GET /api/v2/discover/variants for `id`; `hidden`: content keys hidden now.
pub fn variants(
    conn: &Connection,
    id: &str,
    hidden: &HashSet<String>,
    ctx: &CardCtx,
) -> Option<String> {
    // The title's own group.
    let mut statement = conn
        .prepare("SELECT groupKey FROM content_meta WHERE id = ?")
        .ok()?;
    let mut found = statement.query([id]).ok()?;
    let group = match found.next().ok()? {
        None => return Some(NO_VARIANTS.into()),
        Some(row) => match row.get_ref(0).ok().and_then(Cell::of)? {
            Cell::Null => return Some(NO_VARIANTS.into()),
            Cell::Text(k) if k.is_empty() => return Some(NO_VARIANTS.into()),
            Cell::Text(k) => k,
            _ => return None,
        },
    };
    drop(found);
    drop(statement);
    // Every version, representative first, then by name, minus the hidden ones.
    let all: Vec<Row> = read_rows(
        conn,
        "WHERE groupKey = ? ORDER BY isRepresentative DESC, name ASC",
        &[group],
    )?
    .into_iter()
    .filter(|r| r.text(ID).is_some_and(|i| !hidden.contains(i)))
    .collect();
    if all.is_empty() {
        return Some(NO_VARIANTS.into());
    }
    // A show listed one season at a time: one version per language.
    let series_names = category_names(conn, "series", ctx.profile_id)?;
    let movie_names = category_names(conn, "movie", ctx.profile_id)?;
    let mut table = Vec::with_capacity(all.len());
    let mut language = Vec::with_capacity(all.len());
    for row in &all {
        let name = row.text(NAME)?;
        if !title_clean::exact(name) {
            return None;
        }
        table.push((
            row.text(ID)?.to_string(),
            name.to_string(),
            match &row.0[TYPE] {
                Cell::Null => None,
                Cell::Text(t) => Some(t.clone()),
                _ => return None,
            },
        ));
        language.push(if is_local(row) {
            local_titles::CATEGORY.to_string()
        } else {
            let category = series_names.get(&category_key(row)?).cloned().flatten();
            if category.as_deref().is_some_and(|c| !title_clean::exact(c)) {
                return None;
            }
            ctx.rules.audio_language_of(name, category.as_deref())
        });
    }
    let kept: Vec<&Row> = one_per_language(ctx.rules, &table, &language)
        .into_iter()
        .map(|i| &all[i])
        .collect();
    let mut objects = cards_of_rows(conn, &kept, ctx)?;
    for (row, o) in kept.iter().zip(&mut objects) {
        let video = o.get("video").map(String::from);
        // A measured resolution beats the quality words in the title.
        let measured = match &video {
            Some(v) => serde_json::from_str::<serde_json::Value>(v)
                .ok()?
                .get("label")?
                .as_str()
                .map(String::from),
            None => None,
        };
        // My Library's say "Local" and their files' languages: the title has no tags.
        let label = if is_local(row) {
            local_titles::version_label(conn, row.text(ID)?)?.unwrap_or_else(|| "Local".into())
        } else {
            let names = if row.text(TYPE) == Some("series") {
                &series_names
            } else {
                &movie_names
            };
            let category = names.get(&category_key(row)?).cloned().flatten();
            ctx.rules.version_label(
                row.text(NAME)?,
                category.as_deref(),
                measured.as_deref(),
                row.text(ORIGINAL_LANGUAGE),
            )?
        };
        o.remove("video");
        o.set("variantLabel", Some(json_str(&label)));
        if let Some(v) = video {
            o.set("video", Some(v));
        }
    }
    Some(format!(
        "{{\"variants\":[{}]}}",
        objects
            .iter()
            .map(JsObject::to_json)
            .collect::<Vec<_>>()
            .join(",")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::Secret;
    use crate::title_clean::Edits;
    use rusqlite::types::Value as Sql;
    use serde_json::Value;

    fn recorded() -> Value {
        let text = std::fs::read_to_string(portalcast_base::testing::cases().join("cards.json"))
            .expect("recorded cases (node scripts/in-temp.mjs rust/tests/cases/gen-cards.ts)");
        serde_json::from_str(&text).expect("cases JSON")
    }

    fn database(all: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let sql = |v: &Value| -> Sql {
            match v {
                Value::Null => Sql::Null,
                Value::String(s) => Sql::Text(s.clone()),
                Value::Number(n) if n.is_i64() => Sql::Integer(n.as_i64().unwrap()),
                Value::Number(n) => Sql::Real(n.as_f64().unwrap()),
                _ => panic!("{v}"),
            }
        };
        for table in [
            "content_meta",
            "content_genres",
            "content_countries",
            "content_overrides",
            "media_info",
            "genres",
        ] {
            let rows = &all["tables"][table];
            for row in rows.as_array().unwrap() {
                let row = row.as_object().unwrap();
                let mut columns: Vec<String> = row.keys().map(|k| format!("`{k}`")).collect();
                let mut values: Vec<Sql> = row.values().map(sql).collect();
                // Tables with timestamps need them; the rest take what they have.
                let stamped = conn
                    .prepare(&format!("SELECT createdAt FROM {table}"))
                    .is_ok();
                if stamped {
                    columns.push("createdAt".into());
                    columns.push("updatedAt".into());
                    values.push(Sql::Text("2026-12-22".into()));
                    values.push(Sql::Text("2026-12-22".into()));
                }
                let marks = vec!["?"; values.len()].join(", ");
                conn.execute(
                    &format!(
                        "INSERT INTO {table} ({}) VALUES ({marks})",
                        columns.join(", ")
                    ),
                    rusqlite::params_from_iter(values),
                )
                .unwrap();
            }
        }
        conn
    }

    struct Setup {
        origin: String,
        image_cache: bool,
        profile: Option<i64>,
        logos: HashMap<String, String>,
        rules: Rules,
    }

    fn setup(case: &Value, all: &Value) -> Setup {
        let edits = Edits::from_stamp(&case["edits"]).expect("edits apply");
        Setup {
            origin: case["origin"].as_str().unwrap().to_string(),
            image_cache: case["imageCacheGb"].as_f64().unwrap() > 0.0,
            profile: case["profileId"].as_i64(),
            logos: all["logos"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect(),
            rules: Rules::new(edits.as_ref()),
        }
    }

    #[test]
    fn cards_match_node() {
        let all = recorded();
        let conn = database(&all);
        let secret = Secret::from_value(all["secret"].as_str().unwrap());
        let media_ids = MediaIds::new();
        let mut answered = 0;
        let mut titles = 0;
        for case in all["cards"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let s = setup(case, &all);
            let ctx = CardCtx {
                images: ImageCtx {
                    origin: &s.origin,
                    secret: &secret,
                    image_cache: s.image_cache,
                },
                rules: &s.rules,
                logos: &s.logos,
                profile_id: s.profile,
                media_ids: &media_ids,
            };
            let ids: Vec<String> = case["ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            let got = cards(&conn, &ids, &ctx);
            match case["want"].as_array() {
                None => assert!(got.is_none(), "{name}: left to Node"),
                Some(want) => {
                    let got = got.unwrap_or_else(|| panic!("{name}: Rust left it to Node"));
                    assert_eq!(got.len(), want.len(), "{name}");
                    for ((id, card), want) in got.iter().zip(want) {
                        assert_eq!(card.to_json(), want.as_str().unwrap(), "{name}: {id}");
                    }
                    titles += got.len();
                    answered += 1;
                }
            }
        }
        assert!(answered >= 10, "only {answered} card cases answered");
        assert!(titles >= 100, "only {titles} cards compared");
    }

    #[test]
    fn versions_match_node() {
        let all = recorded();
        let conn = database(&all);
        let secret = Secret::from_value(all["secret"].as_str().unwrap());
        let media_ids = MediaIds::new();
        let hidden = hidden_keys(&conn).expect("hidden keys");
        let mut want_hidden: Vec<&str> = all["hidden"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        want_hidden.sort_unstable();
        let mut got_hidden: Vec<&str> = hidden.iter().map(String::as_str).collect();
        got_hidden.sort_unstable();
        assert_eq!(got_hidden, want_hidden);
        let (mut answered, mut empty) = (0, 0);
        for case in all["variants"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let s = setup(case, &all);
            let ctx = CardCtx {
                images: ImageCtx {
                    origin: &s.origin,
                    secret: &secret,
                    image_cache: s.image_cache,
                },
                rules: &s.rules,
                logos: &s.logos,
                profile_id: s.profile,
                media_ids: &media_ids,
            };
            let got = variants(&conn, case["id"].as_str().unwrap(), &hidden, &ctx);
            match case["want"].as_str() {
                None => assert_eq!(got, None, "{name}: left to Node"),
                Some(want) => {
                    assert_eq!(got.as_deref(), Some(want), "{name}");
                    answered += 1;
                    if want == NO_VARIANTS {
                        empty += 1;
                    }
                }
            }
        }
        assert!(answered >= 18, "only {answered} version cases answered");
        assert!(empty >= 3, "only {empty} empty answers");
    }

    #[test]
    fn category_ids_are_read_as_storage_reads_them() {
        assert_eq!(category_id("1_movie_10", "movie"), "10");
        assert_eq!(category_id("movie_10", "movie"), "10");
        assert_eq!(category_id("12_series_3", "movie"), "12_series_3");
        assert_eq!(category_id("7", "movie"), "7");
        assert_eq!(category_id("_movie_1", "movie"), "_movie_1");
    }

    #[test]
    fn season_markers_are_found_as_node_finds_them() {
        let rules = Rules::new(None);
        for (name, want) in [
            ("Lost: Season 2", true),
            ("The Simpsons : Season 1 to 10", true),
            ("Asianet : Mylanchi S07", true),
            ("Show S01-S05", true),
            ("Lost", false),
            ("Season 2", false),
            ("Bigg Boss Telugu S10 2026", true),
            ("Stranger Things S4 (2022)", true),
            ("Dune", false),
        ] {
            assert_eq!(has_season_marker(&rules, name), want, "{name}");
        }
    }
}
