//! What Node does to each item of an "All Movies" / "All Series" page before it goes out
//! (routes/stalkerV2/movies.ts and series.ts, category "*"):
//!
//! 1. the route's own changes: `id` as text, the poster falling back to the portal icon (a
//!    series also gets the series flag and its plot / cast / genre as fallbacks);
//! 2. shared.ts enrichArtworkFromTmdb: the title's stored details (content_meta) and its
//!    images as this server's addresses (portalAssets.ts proxiedImageUrl: TMDB images through
//!    the image cache, anything else through the signed image proxy), then the title group's
//!    rating and details (content/titleRatings.ts), the upstream fields dropped, and
//!    `title_key` / `clean_name` (title_clean.rs);
//! 3. for movies, content/mediaInfo.ts withVideoInfo: the measured video quality.
//!
//! The database is read as Node reads it, per page. Left to Node (None): a local-library item,
//! a stream link pointing upstream (Node seals it), local artwork, an image address with
//! characters the two URL parsers may read differently, stored values of a type Node would turn
//! into something else (text in a number column), and media_info ids not stored in normal form.

use crate::js_json::{JsObject, falsy};
use crate::secret::{Secret, b64url};
use crate::settings::js_trim;
use crate::title_clean::Rules;
use regex::Regex;
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Movie,
    Series,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Kind::Movie => "movie_",
            Kind::Series => "series_",
        }
    }
}

/// What an image address needs to be proxied (proxied_image_url).
pub(crate) struct ImageCtx<'a> {
    /// publicUrl.ts getPublicOrigin for the request.
    pub origin: &'a str,
    pub secret: &'a Secret,
    /// Setting imageCacheGb > 0 (content/imageCache.ts imageCacheEnabled).
    pub image_cache: bool,
}

/// What a page's items need besides the database.
pub struct PageCtx<'a> {
    pub images: ImageCtx<'a>,
    /// Setting seriesFlag.
    pub series_flag: &'a str,
    /// `(await getActiveProfileId()) || 0`.
    pub profile_id: i64,
    pub rules: &'a Rules,
    pub media_ids: &'a MediaIds,
    /// On search results: the kind's category titles by id, for `version_label`.
    pub categories: Option<&'a HashMap<String, String>>,
}

/// Whether every media_info id is stored as mediaInfo.ts normalizeId writes it (Node's lookup
/// normalizes stored ids; this one reads them by their normal form). Every row Node writes is
/// normal, so a yes is kept; a no is looked at again after a minute.
pub struct MediaIds(Mutex<Option<(Instant, bool)>>);

impl MediaIds {
    pub fn new() -> MediaIds {
        MediaIds(Mutex::new(None))
    }

    fn all_normal(&self, conn: &Connection) -> Option<bool> {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, ok)) = *slot
            && (ok || at.elapsed() < Duration::from_secs(60))
        {
            return Some(ok);
        }
        let mut statement = conn.prepare_cached("SELECT itemId FROM media_info").ok()?;
        let mut rows = statement.query([]).ok()?;
        let mut ok = true;
        while let Some(row) = rows.next().ok()? {
            let normal = match row.get_ref(0).ok()? {
                ValueRef::Text(t) => std::str::from_utf8(t)
                    .ok()
                    .and_then(|s| normalize_id(s).map(|n| n == s))
                    .unwrap_or(false),
                _ => false,
            };
            if !normal {
                ok = false;
                break;
            }
        }
        *slot = Some((Instant::now(), ok));
        Some(ok)
    }
}

/// A stored value as the SQLite driver hands it to Node.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

impl Cell {
    pub(crate) fn of(v: ValueRef) -> Option<Cell> {
        Some(match v {
            ValueRef::Null => Cell::Null,
            ValueRef::Integer(i) => Cell::Int(i),
            ValueRef::Real(f) => Cell::Real(f),
            ValueRef::Text(t) => Cell::Text(std::str::from_utf8(t).ok()?.to_string()),
            ValueRef::Blob(_) => return None,
        })
    }

    pub(crate) fn truthy(&self) -> bool {
        match self {
            Cell::Null => false,
            Cell::Int(i) => *i != 0,
            Cell::Real(f) => *f != 0.0 && !f.is_nan(),
            Cell::Text(s) => !s.is_empty(),
        }
    }

    /// `v != null && v !== ""` (titleRatings.ts firstWith).
    fn present(&self) -> bool {
        !matches!(self, Cell::Null) && *self != Cell::Text(String::new())
    }

    /// A number column: Some(None) for NULL; None for text (left to Node).
    pub(crate) fn number(&self) -> Option<Option<f64>> {
        match self {
            Cell::Null => Some(None),
            Cell::Int(i) => Some(Some(*i as f64)),
            Cell::Real(f) => Some(Some(*f)),
            Cell::Text(_) => None,
        }
    }

    /// `v > 0` for a number column.
    pub(crate) fn positive(&self) -> Option<bool> {
        Some(self.number()?.is_some_and(|n| n > 0.0))
    }

    /// JSON.stringify of the value.
    pub(crate) fn json(&self) -> Option<String> {
        match self {
            Cell::Null => Some("null".into()),
            Cell::Int(i) => (i.unsigned_abs() <= 1 << 53).then(|| i.to_string()),
            Cell::Real(f) => js_number(*f),
            Cell::Text(s) => Some(json_str(s)),
        }
    }
}

/// JavaScript's text for a number, where it has no exponent (else None).
fn js_number(f: f64) -> Option<String> {
    if f == 0.0 {
        return Some("0".into());
    }
    (f.is_finite() && f.abs() >= 1e-6 && f.abs() < 1e21).then(|| format!("{f}"))
}

/// `Number(x).toFixed(1)` for a positive rating: exact, a tie goes up (Rust's ties go even).
pub(crate) fn to_fixed1(x: f64) -> Option<String> {
    if !x.is_finite() || !(0.0..1e15).contains(&x) {
        return None;
    }
    let quarters = x * 4.0;
    if quarters.fract() == 0.0 && (quarters as i64) % 2 != 0 {
        let tenths = (x * 10.0).ceil() as i64;
        return Some(format!("{}.{}", tenths / 10, tenths % 10));
    }
    Some(format!("{x:.1}"))
}

pub(crate) fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// The text of a JSON string value; None for anything else.
fn raw_str(raw: &str) -> Option<String> {
    raw.starts_with('"')
        .then(|| serde_json::from_str::<String>(raw).ok())
        .flatten()
}

fn truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|r| !falsy(r))
}

/// `a || b || ...`: the first truthy value, else the last.
fn or<'a>(values: &[Option<&'a str>]) -> Option<&'a str> {
    values
        .iter()
        .copied()
        .find(|v| truthy(*v))
        .unwrap_or(*values.last()?)
}

/// `String(v)` of a stored value; None for an object or array.
fn js_string_of(raw: Option<&str>) -> Option<String> {
    let Some(raw) = raw else {
        return Some("undefined".into());
    };
    match raw.as_bytes().first()? {
        b'"' => raw_str(raw),
        b'{' | b'[' => None,
        _ => Some(raw.to_string()),
    }
}

/// `x ?? y` of stored values (absent and null go to the next).
fn coalesce<'a>(a: Option<&'a str>, b: Option<&'a str>) -> Option<&'a str> {
    a.filter(|v| *v != "null").or(b)
}

/// mediaInfo.ts normalizeId; None where JavaScript's number would not be exact.
pub(crate) fn normalize_id(id: &str) -> Option<String> {
    let s = js_trim(id);
    let s = ["movie_", "series_", "episode_"]
        .iter()
        .find_map(|p| s.strip_prefix(p))
        .unwrap_or(s);
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Some(s.to_string());
    }
    let digits = s.trim_start_matches('0');
    if digits.len() > 15 {
        return None;
    }
    Some(if digits.is_empty() {
        "0".into()
    } else {
        digits.to_string()
    })
}

/// mediaInfo.ts qualityLabel.
fn quality_label(width: f64, height: f64) -> &'static str {
    let h = height.max((width * 9.0 / 16.0 + 0.5).floor());
    match h {
        h if h >= 2000.0 => "2160p",
        h if h >= 1300.0 => "1440p",
        h if h >= 1000.0 => "1080p",
        h if h >= 700.0 => "720p",
        h if h >= 560.0 => "576p",
        h if h >= 460.0 => "480p",
        _ => "SD",
    }
}

static TMDB_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^https?://image\.tmdb\.org/t/p/([a-z0-9]+)/([A-Za-z0-9_-]+\.[a-z]+)$")
        .expect("TMDB image address")
});
static TMDB_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9_-]{4,80}\.(jpg|jpeg|png|svg|webp)$").expect("TMDB image file")
});
static CACHED_TMDB_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^/api/images/tmdb/(w[0-9]+|original)/[A-Za-z0-9_-]+\.(jpg|jpeg|png|webp|svg)$")
        .expect("cached TMDB image path")
});
static UPSTREAM_LINK: LazyLock<Regex> = LazyLock::new(|| {
    let s = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";
    Regex::new(&format!(r"(?i)^{s}*(?:ffmpeg{s}+|ffrt{s}+)?https?://")).expect("upstream link")
});
const TMDB_SIZES: &[&str] = &[
    "w45", "w92", "w154", "w185", "w300", "w342", "w500", "w780", "w1280", "h632", "original",
];

/// imageCache.ts cachedTmdbUrl.
fn cached_tmdb_url(url: &str, ctx: &ImageCtx) -> String {
    if !ctx.image_cache {
        return url.to_string();
    }
    match TMDB_URL.captures(url) {
        Some(c) if TMDB_SIZES.contains(&&c[1]) && TMDB_FILE.is_match(&c[2]) => {
            format!("{}/api/images/tmdb/{}/{}", ctx.origin, &c[1], &c[2])
        }
        _ => url.to_string(),
    }
}

/// Characters both URL parsers leave as they are in a path or query.
fn plain_url_part(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~/%=&+:,;!*'()@$?".contains(&b))
}

/// portalAssets.ts proxiedImageUrl for a non-empty address.
pub(crate) fn proxied_image_url(url: &str, ctx: &ImageCtx) -> Option<String> {
    if url.starts_with("local-art:") {
        return None;
    }
    if !url.starts_with("http") {
        return Some(url.to_string());
    }
    if url.chars().any(|c| !c.is_ascii() || c.is_ascii_control()) {
        return None;
    }
    if let Ok(parsed) = url::Url::parse(url) {
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return None;
        }
        if parsed.host_str() == Some("image.tmdb.org") {
            return Some(cached_tmdb_url(url, ctx));
        }
        let path = parsed.path();
        if path.starts_with("/api/images/") {
            let query = parsed.query();
            if !plain_url_part(path) || !query.is_none_or(plain_url_part) {
                return None;
            }
            if parsed.query_pairs().any(|(k, _)| k == "s") {
                let search = query
                    .filter(|q| !q.is_empty())
                    .map_or(String::new(), |q| format!("?{q}"));
                return Some(format!("{}{path}{search}", ctx.origin));
            }
            if CACHED_TMDB_PATH.is_match(path) {
                return Some(format!("{}{path}", ctx.origin));
            }
        }
    }
    let u = b64url(url.as_bytes());
    let s = ctx.secret.image_proxy_signature(&u);
    Some(format!("{}/api/images/proxy?u={u}&s={s}", ctx.origin))
}

/// proxiedImageUrl of an item's value, as JSON: "" for a falsy one; None for a value that is
/// not text (Node's call would throw).
fn proxied_value(raw: Option<&str>, ctx: &PageCtx) -> Option<String> {
    if !truthy(raw) {
        return Some("\"\"".into());
    }
    Some(json_str(&proxied_image_url(&raw_str(raw?)?, &ctx.images)?))
}

fn proxied_cell(cell: &Cell, ctx: &PageCtx) -> Option<String> {
    match cell {
        Cell::Text(s) if !s.is_empty() => Some(json_str(&proxied_image_url(s, &ctx.images)?)),
        _ => None,
    }
}

/// The route's own changes (movies.ts / series.ts, category "*").
fn route_changes(item: &mut JsObject, kind: Kind, series_flag: &str) -> Option<()> {
    match kind {
        Kind::Movie => {
            let id = json_str(&js_string_of(item.get("stream_id"))?);
            let shot = or(&[
                item.get("screenshot_uri"),
                item.get("stream_icon"),
                Some("\"\""),
            ])?
            .to_string();
            item.set("id", Some(id));
            item.set("screenshot_uri", Some(shot));
        }
        Kind::Series => {
            if series_flag == "__proto__" {
                return None;
            }
            let id = json_str(&js_string_of(item.get("series_id"))?);
            let empty = Some("\"\"");
            let shot = or(&[item.get("screenshot_uri"), item.get("cover"), empty])?.to_string();
            let description = or(&[item.get("description"), item.get("plot"), empty])?.to_string();
            let actors = or(&[item.get("actors"), item.get("cast"), empty])?.to_string();
            let genres = or(&[item.get("genres_str"), item.get("genre"), empty])?.to_string();
            item.set("id", Some(id));
            item.set(series_flag, Some("1".into()));
            item.set("screenshot_uri", Some(shot));
            item.set("description", Some(description));
            item.set("actors", Some(actors));
            item.set("genres_str", Some(genres));
        }
    }
    Some(())
}

/// `WHERE <column> IN (?, ?, ...)` with the values.
fn in_list(n: usize) -> String {
    vec!["?"; n].join(", ")
}

struct Meta {
    poster: Cell,
    backdrop: Cell,
    backdrop_hd: Cell,
    overview: Cell,
    cast: Cell,
    director: Cell,
    trailer_key: Cell,
    tmdb_id: Cell,
}

fn read_meta(conn: &Connection, ids: &[String]) -> Option<HashMap<String, Meta>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Some(out);
    }
    let sql = format!(
        "SELECT id, poster, backdrop, backdropHd, overview, `cast`, director, trailerKey, tmdbId FROM content_meta WHERE id IN ({})",
        in_list(ids.len())
    );
    let mut statement = conn.prepare(&sql).ok()?;
    let mut rows = statement.query(rusqlite::params_from_iter(ids)).ok()?;
    while let Some(row) = rows.next().ok()? {
        let c = |i: usize| row.get_ref(i).ok().and_then(Cell::of);
        let Cell::Text(id) = c(0)? else { return None };
        out.insert(
            id,
            Meta {
                poster: c(1)?,
                backdrop: c(2)?,
                backdrop_hd: c(3)?,
                overview: c(4)?,
                cast: c(5)?,
                director: c(6)?,
                trailer_key: c(7)?,
                tmdb_id: c(8)?,
            },
        );
    }
    Some(out)
}

/// shared.ts enrichArtworkFromTmdbRaw for one item (no owner id).
fn with_stored_details(item: &mut JsObject, meta: Option<&Meta>, ctx: &PageCtx) -> Option<()> {
    let existing_backdrop = item
        .get("backdrop_path")
        .filter(|r| r.starts_with('"') && *r != "\"\"")
        .map(String::from);
    let Some(meta) = meta.filter(|m| m.tmdb_id.truthy()) else {
        let shot = proxied_value(item.get("screenshot_uri"), ctx)?;
        item.set("screenshot_uri", Some(shot));
        item.set("backdrop_path", existing_backdrop);
        return Some(());
    };
    let shot = if meta.poster.truthy() {
        proxied_cell(&meta.poster, ctx)?
    } else {
        proxied_value(item.get("screenshot_uri"), ctx)?
    };
    let backdrop = if meta.backdrop.truthy() {
        Some(proxied_cell(&meta.backdrop, ctx)?)
    } else {
        existing_backdrop
    };
    let backdrop_hd = if meta.backdrop_hd.truthy() {
        Some(proxied_cell(&meta.backdrop_hd, ctx)?)
    } else {
        None
    };
    // `item.x || meta.y || item.x`
    let fill = |own: Option<&str>, stored: &Cell| -> Option<Option<String>> {
        Some(if truthy(own) {
            own.map(String::from)
        } else if stored.truthy() {
            Some(stored.json()?)
        } else {
            own.map(String::from)
        })
    };
    let description = fill(item.get("description"), &meta.overview)?;
    let actors = fill(item.get("actors"), &meta.cast)?;
    let director = fill(item.get("director"), &meta.director)?;
    let trailer = if meta.trailer_key.truthy() {
        Some(meta.trailer_key.json()?)
    } else {
        None
    };
    item.set("screenshot_uri", Some(shot));
    item.set("backdrop_path", backdrop);
    item.set("backdrop_hd_path", backdrop_hd);
    item.set("description", description);
    item.set("actors", actors);
    item.set("director", director);
    item.set("trailer_key", trailer);
    Some(())
}

/// titleRatings.ts groupDataFor's merged fields.
#[derive(Clone)]
struct GroupData {
    imdb_rating: Cell,
    imdb_votes: Cell,
    rating: Cell,
    rating_count: Cell,
    tmdb_id: Cell,
    imdb_id: Cell,
    rt_rating: Cell,
    metascore: Cell,
    overview: Cell,
    cast: Cell,
    director: Cell,
}

/// titleRatings.ts groupDataFor.
fn group_data(conn: &Connection, ids: &[String]) -> Option<HashMap<String, GroupData>> {
    let mut out = HashMap::new();
    let ids: Vec<&String> = {
        let mut seen = HashSet::new();
        ids.iter()
            .filter(|id| !id.is_empty() && seen.insert(*id))
            .collect()
    };
    if ids.is_empty() {
        return Some(out);
    }
    let sql = format!(
        "SELECT id, groupKey FROM content_meta WHERE id IN ({})",
        in_list(ids.len())
    );
    let mut own: Vec<(String, String)> = Vec::new();
    {
        let mut statement = conn.prepare(&sql).ok()?;
        let mut rows = statement.query(rusqlite::params_from_iter(&ids)).ok()?;
        while let Some(row) = rows.next().ok()? {
            let Some(Cell::Text(id)) = row.get_ref(0).ok().and_then(Cell::of) else {
                return None;
            };
            match row.get_ref(1).ok().and_then(Cell::of)? {
                Cell::Text(key) if !key.is_empty() => own.push((id, key)),
                Cell::Null | Cell::Text(_) => {}
                _ => return None,
            }
        }
    }
    let keys: Vec<&String> = {
        let mut seen = HashSet::new();
        own.iter()
            .map(|(_, k)| k)
            .filter(|k| seen.insert(*k))
            .collect()
    };
    if keys.is_empty() {
        return Some(out);
    }
    // A group's rows in storage order, as the indexed IN read returns them.
    let sql = format!(
        "SELECT groupKey, isRepresentative, tmdbId, imdbId, imdbRating, imdbVotes, rating, ratingCount, rtRating, metascore, overview, `cast`, director FROM content_meta WHERE groupKey IN ({}) ORDER BY rowid",
        in_list(keys.len())
    );
    let mut groups: HashMap<String, Vec<Vec<Cell>>> = HashMap::new();
    {
        let mut statement = conn.prepare(&sql).ok()?;
        let mut rows = statement.query(rusqlite::params_from_iter(&keys)).ok()?;
        while let Some(row) = rows.next().ok()? {
            let cells: Vec<Cell> = (0..13)
                .map(|i| row.get_ref(i).ok().and_then(Cell::of))
                .collect::<Option<_>>()?;
            let Cell::Text(key) = &cells[0] else {
                return None;
            };
            groups.entry(key.clone()).or_default().push(cells);
        }
    }
    let mut merged: HashMap<String, GroupData> = HashMap::new();
    for (key, mut list) in groups {
        list.sort_by_key(|m| std::cmp::Reverse(m[1].truthy()));
        let first_with = |f: usize| {
            list.iter()
                .find(|m| m[f].present())
                .map_or(Cell::Null, |m| m[f].clone())
        };
        let mut imdb = None;
        let mut tmdb = None;
        for m in &list {
            if imdb.is_none() && m[4].positive()? {
                imdb = Some(m);
            }
            if tmdb.is_none() && m[6].positive()? {
                tmdb = Some(m);
            }
        }
        let pick = |m: Option<&Vec<Cell>>, f: usize| m.map_or(Cell::Null, |m| m[f].clone());
        let data = GroupData {
            imdb_rating: pick(imdb, 4),
            imdb_votes: pick(imdb, 5),
            rating: pick(tmdb, 6),
            rating_count: pick(tmdb, 7),
            tmdb_id: match tmdb {
                Some(m) => m[2].clone(),
                None => first_with(2),
            },
            imdb_id: first_with(3),
            rt_rating: first_with(8),
            metascore: first_with(9),
            overview: first_with(10),
            cast: first_with(11),
            director: first_with(12),
        };
        merged.insert(key, data);
    }
    for (id, key) in own {
        if let Some(data) = merged.get(&key) {
            out.insert(id, data.clone());
        }
    }
    Some(out)
}

/// shared.ts withGroupData for one item that has group data.
fn with_group_data(item: &mut JsObject, g: &GroupData) -> Option<()> {
    let votes = |c: &Cell| Some(c.number()?.unwrap_or(0.0));
    let best = if g.imdb_rating.positive()? && votes(&g.imdb_votes)? >= 20.0 {
        Some((to_fixed1(g.imdb_rating.number()??)?, "IMDb"))
    } else if g.tmdb_id.truthy() && g.rating.positive()? && votes(&g.rating_count)? >= 5.0 {
        Some((to_fixed1(g.rating.number()??)?, "TMDB"))
    } else if !g.tmdb_id.truthy() && g.rating.positive()? {
        Some((to_fixed1(g.rating.number()??)?, "TVmaze"))
    } else {
        None
    };
    let or_undefined = |c: &Cell| -> Option<Option<String>> {
        Some(if c.truthy() { Some(c.json()?) } else { None })
    };
    let blank = |raw: Option<&str>| {
        raw.is_none_or(|r| {
            matches!(
                r,
                "null" | "\"\"" | "\"-\"" | "\"No description available\""
            )
        })
    };
    let fill = |own: Option<&str>, stored: &Cell| -> Option<Option<String>> {
        Some(if !blank(own) {
            own.map(String::from)
        } else if stored.truthy() {
            Some(stored.json()?)
        } else {
            own.map(String::from)
        })
    };
    let imdb_id = or_undefined(&g.imdb_id)?;
    let rt = or_undefined(&g.rt_rating)?;
    let metascore = or_undefined(&g.metascore)?;
    let description = fill(item.get("description"), &g.overview)?;
    let actors = fill(item.get("actors"), &g.cast)?;
    let director = fill(item.get("director"), &g.director)?;
    if let Some((value, source)) = best {
        item.set("rating_best", Some(json_str(&value)));
        item.set("rating_source", Some(json_str(source)));
    }
    item.set("imdb_id", imdb_id);
    item.set("rt_rating", rt);
    item.set("metascore", metascore);
    item.set("description", description);
    item.set("actors", actors);
    item.set("director", director);
    Some(())
}

/// shared.ts stripUpstreamFields then withTitleKey.
fn without_upstream_fields(item: &mut JsObject, ctx: &PageCtx) -> Option<()> {
    let cover = item.get("cover").map(String::from);
    item.remove("stream_icon");
    item.remove("direct_source");
    item.remove("cover");
    if let Some(cover) = cover
        .as_deref()
        .filter(|c| c.starts_with('"') && *c != "\"\"")
    {
        item.set(
            "cover",
            Some(json_str(&proxied_image_url(&raw_str(cover)?, &ctx.images)?)),
        );
    }
    if let Some(cmd) = item.get("cmd")
        && let Some(text) = raw_str(cmd)
        && UPSTREAM_LINK.is_match(&text)
    {
        return None; // Node seals it (infra/sealedCmd.ts)
    }
    let name = or(&[item.get("name"), item.get("title")]).filter(|v| truthy(Some(*v)));
    let Some(name) = name else { return Some(()) };
    let name = js_string_of(Some(name))?;
    let year = match or(&[item.get("year"), item.get("releaseDate")]).filter(|v| truthy(Some(*v))) {
        Some(raw) => js_string_of(Some(raw))?,
        None => String::new(),
    };
    let (key, clean) = ctx.rules.title_fields(&name, &year)?;
    item.set("title_key", Some(json_str(&key)));
    item.set("clean_name", Some(json_str(&clean)));
    Some(())
}

/// mediaInfo.ts withVideoInfo for movies.
pub(crate) fn with_video_info(
    conn: &Connection,
    items: &mut [JsObject],
    ctx: &PageCtx,
) -> Option<()> {
    let ids: Vec<Option<String>> = items
        .iter()
        .map(|it| match coalesce(it.get("stream_id"), it.get("id")) {
            None | Some("null") => Some(None),
            Some(raw) => normalize_id(&js_string_of(Some(raw))?).map(Some),
        })
        .collect::<Option<_>>()?;
    let wanted: Vec<&String> = ids.iter().flatten().collect();
    if wanted.is_empty() {
        return Some(());
    }
    if !ctx.media_ids.all_normal(conn)? {
        return None;
    }
    let sql = format!(
        "SELECT itemId, width, height, fps, codec FROM media_info WHERE profileId = ? AND itemType = 'movie' AND itemId IN ({})",
        in_list(wanted.len())
    );
    let mut statement = conn.prepare(&sql).ok()?;
    let params: Vec<rusqlite::types::Value> =
        std::iter::once(rusqlite::types::Value::Integer(ctx.profile_id))
            .chain(
                wanted
                    .iter()
                    .map(|s| rusqlite::types::Value::Text((*s).clone())),
            )
            .collect();
    let mut rows = statement.query(rusqlite::params_from_iter(params)).ok()?;
    let mut video: HashMap<String, String> = HashMap::new();
    while let Some(row) = rows.next().ok()? {
        let c = |i: usize| row.get_ref(i).ok().and_then(Cell::of);
        let Cell::Text(id) = c(0)? else { return None };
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
    for (item, id) in items.iter_mut().zip(&ids) {
        if let Some(json) = id.as_ref().and_then(|id| video.get(id)) {
            item.set("video", Some(json.clone()));
        }
    }
    Some(())
}

/// versionLabel.ts withVersionLabels for one provider item; None for a local-library one.
fn version_label(
    item: &JsObject,
    categories: &HashMap<String, String>,
    rules: &Rules,
) -> Option<String> {
    let id = [item.get("stream_id"), item.get("series_id"), item.get("id")]
        .into_iter()
        .fold(None, coalesce);
    let id = js_string_of(Some(id.unwrap_or("\"\"")))?;
    // Local ("L<digits>"), or already measured: neither comes from a provider's list.
    if id.starts_with('L') || item.get("video").is_some() {
        return None;
    }
    let name = coalesce(coalesce(None, item.get("name")), item.get("title"));
    let name = js_string_of(Some(name.filter(|n| *n != "null").unwrap_or("\"\"")))?;
    let category = categories.get(&js_string_of(item.get("category_id"))?);
    rules.version_label(&name, category.map(String::as_str), None)
}

/// The page's `data`: each catalog item (JSON as the list holds it) as Node sends it.
pub fn page_data(
    conn: &Connection,
    kind: Kind,
    items: &[String],
    ctx: &PageCtx,
) -> Option<Vec<String>> {
    let mut items: Vec<JsObject> = items
        .iter()
        .map(|t| JsObject::from_js(t))
        .collect::<Option<_>>()?;
    for item in &mut items {
        route_changes(item, kind, ctx.series_flag)?;
    }
    if items.iter().any(|it| truthy(it.get("is_local"))) {
        return None;
    }
    if let Some(categories) = ctx.categories {
        for item in &mut items {
            let label = version_label(item, categories, ctx.rules)?;
            item.set("version_label", Some(serde_json::to_string(&label).ok()?));
        }
    }
    // Stored details: each item's own content id ("movie_<id>").
    let ids: Vec<Option<String>> = items
        .iter()
        .map(|it| {
            let id = raw_str(it.get("id")?)?;
            (!id.is_empty()).then(|| format!("{}{id}", kind.prefix()))
        })
        .collect();
    let wanted: Vec<String> = ids.iter().flatten().cloned().collect();
    let meta = read_meta(conn, &wanted)?;
    for (item, id) in items.iter_mut().zip(&ids) {
        if let Some(id) = id {
            with_stored_details(item, meta.get(id), ctx)?;
        }
    }
    // The title group's rating and details (contentIdOf: stream_id / series_id first).
    let own_field = match kind {
        Kind::Movie => "stream_id",
        Kind::Series => "series_id",
    };
    let owners: Vec<Option<String>> = items
        .iter()
        .map(|it| match coalesce(it.get(own_field), it.get("id")) {
            None | Some("null") | Some("\"\"") => Some(None),
            Some(raw) => Some(Some(format!(
                "{}{}",
                kind.prefix(),
                js_string_of(Some(raw))?
            ))),
        })
        .collect::<Option<_>>()?;
    let wanted: Vec<String> = owners.iter().flatten().cloned().collect();
    let groups = group_data(conn, &wanted)?;
    if !groups.is_empty() {
        for (item, owner) in items.iter_mut().zip(&owners) {
            if let Some(g) = owner.as_ref().and_then(|o| groups.get(o)) {
                with_group_data(item, g)?;
            }
        }
    }
    for item in &mut items {
        without_upstream_fields(item, ctx)?;
    }
    if kind == Kind::Movie {
        with_video_info(conn, &mut items, ctx)?;
    }
    Some(items.iter().map(JsObject::to_json).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::types::Value as Sql;
    use serde_json::Value;

    fn recorded() -> Value {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/rust/tests/cases/catalog-page.json"
        ))
        .expect("recorded cases (npx tsx rust/tests/cases/gen-catalog-page.ts)");
        serde_json::from_str(&text).expect("cases JSON")
    }

    fn tables_of(all: &Value) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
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
        for table in ["content_meta", "media_info"] {
            for row in all["tables"][table].as_array().unwrap() {
                let row = row.as_object().unwrap();
                let columns: Vec<String> = row.keys().map(|k| format!("`{k}`")).collect();
                let mut values: Vec<Sql> = row.values().map(sql).collect();
                values.push(Sql::Text("2026-12-16".into()));
                let marks: Vec<String> = (1..=values.len() - 1).map(|i| format!("?{i}")).collect();
                let at = values.len();
                conn.execute(
                    &format!(
                        "INSERT INTO {table} ({}, createdAt, updatedAt) VALUES ({}, ?{at}, ?{at})",
                        columns.join(", "),
                        marks.join(", ")
                    ),
                    rusqlite::params_from_iter(values),
                )
                .unwrap();
            }
        }
        conn
    }

    #[test]
    fn pages_match_node() {
        let all = recorded();
        let conn = tables_of(&all);
        let secret = Secret::from_value(all["secret"].as_str().unwrap());
        let rules = Rules::new(None);
        let media_ids = MediaIds::new();
        let mut answered = 0;
        for case in all["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let ctx = PageCtx {
                images: ImageCtx {
                    origin: case["origin"].as_str().unwrap(),
                    secret: &secret,
                    image_cache: case["imageCacheGb"].as_f64().unwrap() > 0.0,
                },
                series_flag: case["seriesFlag"].as_str().unwrap(),
                profile_id: case["profileId"].as_i64().unwrap(),
                rules: &rules,
                media_ids: &media_ids,
                categories: None,
            };
            let kind = if case["kind"] == "series" {
                Kind::Series
            } else {
                Kind::Movie
            };
            let items: Vec<String> = case["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            let got = page_data(&conn, kind, &items, &ctx);
            match case["data"].as_array() {
                None => assert_eq!(got, None, "{name}: left to Node"),
                Some(want) => {
                    let got = got.unwrap_or_else(|| panic!("{name}: Rust left it to Node"));
                    assert_eq!(got.len(), want.len(), "{name}");
                    for (g, w) in got.iter().zip(want) {
                        assert_eq!(g, w.as_str().unwrap(), "{name}");
                    }
                    answered += 1;
                }
            }
        }
        assert!(answered >= 7, "only {answered} cases answered");
    }

    #[test]
    fn ids_not_in_normal_form_are_left_to_node() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        conn.execute_batch("INSERT INTO media_info (profileId, itemType, itemId, width, height, createdAt, updatedAt) VALUES (1, 'movie', '007', 640, 480, 'x', 'x')").unwrap();
        assert_eq!(MediaIds::new().all_normal(&conn), Some(false));
        assert_eq!(normalize_id(" movie_007 ").as_deref(), Some("7"));
        assert_eq!(normalize_id("abc").as_deref(), Some("abc"));
        assert_eq!(normalize_id("1234567890123456"), None);
    }

    #[test]
    fn ratings_round_as_javascript_does() {
        for (x, want) in [
            (7.25, "7.3"),
            (6.75, "6.8"),
            (0.25, "0.3"),
            (8.05, "8.1"),
            (1.05, "1.1"),
            (9.95, "9.9"),
            (7.0, "7.0"),
            (5.55, "5.5"),
        ] {
            assert_eq!(to_fixed1(x).as_deref(), Some(want), "{x}");
        }
    }
}
