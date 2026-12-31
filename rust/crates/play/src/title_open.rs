//! Opening one of the provider's titles: a movie's files, a show's seasons and a season's
//! episodes (GET /api/v2/movies and /api/v2/series with a `movieId`), as Node's
//! routes/stalkerV2/movies.ts and series.ts answer behind seasonMerge.ts. My Library's titles are
//! local_titles.rs. rust/tests/cases/title-open-*.json are recorded from Node's own routes over a
//! stand-in portal.
//!
//! One request: the answer kept in content_cache (24 h, `movie-detail-v2:` and
//! `series-detail-v2:`, which both halves read and write in the same form), else the category from
//! the database and the provider through Node (provider_door.rs); then stored details, pictures
//! and sealed links, and the answer is kept. A season's episodes then get TMDB's stills and the
//! measured quality, which are never kept with them.
//!
//! What must stay true:
//! - **The portal is asked no more often than Node would.** Equal questions at the same moment
//!   are one (`ask`). A list Node's provider client answered is given again from its memory, so
//!   leaving a request to Node after it costs nothing; a play link is not, so everything that
//!   could leave the request is tried before one is made.
//! - **A title is only said to be gone when the portal gave an empty first page.** No answer, a
//!   failed one, one without a list, or a page past the last says nothing about the title. A portal
//!   answers empty for a category that is stale, so it is asked once more in every category; what it
//!   then gives is the answer.
//! - **Node only hides a title that is gone** (metaEnrichment.ts hideTitle). Nothing here ends a
//!   viewer's progress.
//! - **Nothing of one profile becomes another's.** An id of another profile is not found, and nobody
//!   is asked. What the provider of another profile gave (`Given::slot`), or what came after a
//!   switch, is neither kept nor taken for a title that is gone.
//! - **An empty answer is never kept.**
//! - The work goes on when the app hangs up, as in Node: what the portal gave is then kept.
//!
//! Which number a season has, and which part an episode came from, is learnt from the lists given
//! out (`Memory`); after a restart, or when Node gave them, from the lists kept in content_cache.
//! No released TV app sends the number. For a season's episodes left to Node, `for_node` adds it.
//!
//! Left to Node (Err): a search inside a title, parameters no app sends, and whatever the modules
//! this uses leave to it.

use crate::catalog_changed::{cached_text, js_string};
use crate::catalog_groups::strip_id;
use crate::catalog_page::{
    ImageCtx, Kind, Owner, PageCtx, enriched, json_str, proxied_image_url, raw_str,
};
use crate::catalog_route::{Catalog, decoded};
use crate::episode_info::{
    Season, apply_tmdb_episodes, given, number_of, plain_episode_names, read_season,
    season_number_of, stored_season, tmdb_id_of, truthy, with_episode_video,
};
use crate::js_json::{JsObject, falsy};
use crate::left_to_node::{watched, why};
use crate::live_portal::PortalCalls;
use crate::outcome::{Outcome, reply};
use crate::provider_door::{Answer, Op, ProviderDoor};
use crate::sealed_cmd::seal;
use crate::season_merge::{
    PartSeasons, Source, decode, find_parts, merge_episodes, merge_seasons, of_other_profile,
    qualities,
};
use crate::secret::Secret;
use crate::time::{now_ms, parse_sequelize_date, sequelize_date};
use crate::title_clean::{Edits, Rules};
use hyper::StatusCode;
use portalcast_base::catalog_build_json::{self, push_js_text, push_number};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{OnceCell, Semaphore};

/// itemsPerApiPage: what the provider pages episodes by.
const PER_PAGE: usize = 14;
/// shared.ts DETAIL_CACHE_MS.
const KEPT_MS: u64 = 24 * 60 * 60 * 1000;
/// seasonMerge.ts MAX_EPISODE_PAGES.
const MAX_PAGES: usize = 80;
/// How many parts of a show, and copies of a season, are asked for at once.
const PARTS_AT_ONCE: usize = 3;
const COPIES_AT_ONCE: usize = 2;
/// Seasons, and episodes, remembered at most (the oldest go first).
const MAX_REMEMBERED: usize = 20_000;
/// How long an answer waits until it is kept; it is kept later all the same.
const KEPT_WAIT: Duration = Duration::from_millis(500);
/// How long Node may take to remove a title.
const GONE_LIMIT: Duration = Duration::from_secs(30);
/// How many titles are looked for in the category lists at once: that can read every list.
const LOOKUPS_AT_ONCE: usize = 2;
/// The largest id JavaScript holds exactly.
const MAX_ID: u64 = (1 << 53) - 1;

/// Why a request is left to Node.
type Left = &'static str;

// ── the request ────────────────────────────────────────────────────────────────

/// A request that opens a title of the provider. The values are as the app wrote them (Node hands
/// them on as text); None where it left one out.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    kind: Kind,
    movie: String,
    category: Option<String>,
    season: Option<String>,
    episode: Option<String>,
    page: Option<usize>,
    sort: Option<String>,
    /// `seasonNumber`, when it is above 0.
    number: Option<i64>,
    /// series.ts `...others`: handed to getSeries too.
    others: Vec<(&'static str, String)>,
}

impl Asked {
    /// The request, when it is one answered here that this reads as hapi does.
    pub fn read(path: &str, query: Option<&str>) -> Option<Asked> {
        let kind = match path {
            "/api/v2/movies" => Kind::Movie,
            "/api/v2/series" => Kind::Series,
            _ => return None,
        };
        let mut given: HashMap<&str, String> = HashMap::new();
        for pair in query?.split('&') {
            let (key, value) = pair.split_once('=')?;
            // A repeated name is a list to hapi.
            if given.insert(key, decoded(value)?).is_some() {
                return None;
            }
        }
        let mut take = |key: &str| given.remove(key);
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let id = |s: &str| {
            digits(s) && !s.starts_with('0') && s.parse::<u64>().is_ok_and(|n| n <= MAX_ID)
        };
        let word = |s: &str, more: &[u8]| {
            let plain = |b: u8| b.is_ascii_alphanumeric() || b"._-*".contains(&b);
            s.len() <= 1024 && s.bytes().all(|b| plain(b) || more.contains(&b))
        };
        let movie = take("movieId").filter(|m| id(m))?;
        let season = take("seasonId");
        if let Some(season) = &season
            && (!word(season, b":~+ ") || (season.starts_with("m:") && decode(season).is_none()))
        {
            return None;
        }
        let episode = take("episodeId");
        if !episode
            .as_deref()
            .is_none_or(|e| e.is_empty() || e == "0" || id(e))
        {
            return None;
        }
        let page = match take("page") {
            None => None,
            Some(p) if digits(&p) && p.len() <= 6 && !p.starts_with('0') => Some(p.parse().ok()?),
            Some(_) => return None,
        };
        let number = match take("seasonNumber") {
            None => None,
            Some(n) if n.is_empty() => None,
            Some(n) if digits(&n) && n.len() <= 6 => n.parse().ok().filter(|n| *n > 0),
            Some(_) => return None,
        };
        // A search inside a title is not kept and reads other lists.
        if take("search").is_some_and(|s| !s.is_empty()) {
            return None;
        }
        // A provider's own name for a category may be words.
        let category = take("category");
        if category.as_ref().is_some_and(|c| c.len() > 1024) {
            return None;
        }
        let sort = take("sort");
        let others: Vec<(&'static str, String)> = ["pageAtaTime", "v"]
            .into_iter()
            .filter_map(|key| Some((key, take(key)?)))
            .collect();
        let mut rest = sort.iter().chain(others.iter().map(|(_, v)| v));
        let plain = rest.all(|v| word(v, b""));
        (plain && given.is_empty()).then_some(Asked {
            kind,
            movie,
            category,
            season,
            episode,
            page,
            sort,
            number,
            others,
        })
    }

    /// `!!seasonId`: "0" is a text, so it counts.
    fn has_season(&self) -> bool {
        self.season.as_deref().is_some_and(|s| !s.is_empty())
    }

    fn has_episode(&self) -> bool {
        self.episode.as_deref().is_some_and(|e| !e.is_empty())
    }

    /// `Number(episodeId) > 0`: one episode's file, with a new link.
    fn one_episode(&self) -> bool {
        self.episode
            .as_deref()
            .is_some_and(|e| !e.is_empty() && e != "0")
    }

    fn page(&self) -> usize {
        self.page.unwrap_or(1)
    }

    fn kind_text(&self) -> &'static str {
        match self.kind {
            Kind::Movie => "movie",
            Kind::Series => "series",
        }
    }

    /// shared.ts detailCacheKey.
    fn kept_key(&self) -> Option<String> {
        // Season "0" (the specials) would have the key of the season list.
        if self.one_episode() || self.season.as_deref() == Some("0") {
            return None;
        }
        let season = self.season.as_deref().filter(|s| !s.is_empty());
        Some(format!(
            "{}-detail-v2:{}:{}:{}",
            self.kind_text(),
            self.movie,
            season.unwrap_or("0"),
            self.page()
        ))
    }

    /// The same request about a season of one of the show's parts.
    fn of(&self, source: &Source) -> Asked {
        Asked {
            movie: source.part.clone(),
            season: Some(source.season.clone()),
            ..self.clone()
        }
    }

    /// What Node hands to the provider; `native`: its shows have lists of their own.
    fn question(&self, category: &str, native: bool) -> (Op, Value) {
        let text = |value: &Option<String>| value.as_ref().map_or(json!(0), |v| json!(v));
        let mut args = json!({
            "page": self.page(),
            "movieId": self.movie,
            "seasonId": text(&self.season),
            "episodeId": text(&self.episode),
            "search": "",
            "sort": if self.sort.as_deref() == Some("alphabetic") { "name" } else { "added" },
        });
        args["category"] = match self.category {
            None => json!(0),
            _ if category.starts_with("vcat_") => json!("*"),
            _ => json!(category),
        };
        if !native {
            return (Op::Movies, args);
        }
        for (key, value) in &self.others {
            args[*key] = json!(value);
        }
        (Op::Series, args)
    }
}

// ── what an answer is made of ──────────────────────────────────────────────────

/// What an answer needs besides the database.
pub struct Ctx {
    /// publicUrl.ts getPublicOrigin for the request (catalog_route::origin).
    pub origin: String,
    pub secret: Secret,
    /// Setting imageCacheGb > 0.
    pub image_cache: bool,
    /// The stamp's title word changes; None: the defaults.
    pub title_words: Option<Edits>,
    pub is_portal: bool,
}

impl Ctx {
    fn images(&self) -> ImageCtx<'_> {
        ImageCtx {
            origin: &self.origin,
            secret: &self.secret,
            image_cache: self.image_cache,
        }
    }
}

/// An answer with its list apart.
#[derive(Clone)]
struct Body {
    head: JsObject,
    data: Vec<JsObject>,
}

/// JSON text of a list.
fn list_json(items: &[JsObject]) -> String {
    let items: Vec<String> = items.iter().map(JsObject::to_json).collect();
    format!("[{}]", items.join(","))
}

/// The objects of a list, from JSON.stringify's text; None for a list of anything else.
fn objects(list: &str) -> Option<Vec<JsObject>> {
    let inner = list.strip_prefix('[')?.strip_suffix(']')?;
    let (mut depth, mut quoted, mut escaped, mut start) = (0usize, false, false, 0usize);
    let mut out = Vec::new();
    for (i, b) in inner.bytes().enumerate() {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.checked_sub(1)?,
            b',' if depth == 0 => {
                out.push(JsObject::from_js(&inner[start..i])?);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start > 0 || !inner.is_empty() {
        out.push(JsObject::from_js(&inner[start..])?);
    }
    Some(out)
}

impl Body {
    /// The answer both routes give; `total` is JSON.
    fn new(page: usize, total: &str, data: Vec<JsObject>, is_portal: bool) -> Option<Body> {
        let head = JsObject::from_js(&format!(
            r#"{{"success":true,"page":{page},"pageAtaTime":1,"total_items":{total},"actual_length":{PER_PAGE},"total_loaded":{},"data":[],"errors":false,"isPortal":{is_portal}}}"#,
            data.len()
        ))?;
        Some(Body { head, data })
    }

    fn json(&self) -> String {
        let mut whole = self.head.clone();
        whole.set("data", Some(list_json(&self.data)));
        whole.to_json()
    }
}

/// What one request to the plain routes gives.
#[derive(Clone)]
enum Got {
    Body(Body),
    /// The provider did not answer: the route's error.
    Failed,
}

impl Got {
    /// seasonMerge.ts dataOf.
    fn data(&self) -> &[JsObject] {
        match self {
            Got::Body(body) => &body.data,
            Got::Failed => &[],
        }
    }
}

/// The provider's list for a title.
struct Listed {
    items: Vec<JsObject>,
    /// `total_items` of the answer, as JSON.
    total: String,
    /// The portal gave a list, if only an empty one.
    is_list: bool,
}

/// Why `listed` has nothing where Node's route fails too: `data` is no list, or holds a null.
const NO_LIST: &str = "no_list";

/// `Number(total_items)`. None: a number in another base, or an object with a `toString` of its own.
fn total_of(raw: Option<&str>) -> Option<f64> {
    let raw = match raw {
        None => return Some(f64::NAN),
        Some("null" | "false") => return Some(0.0),
        Some("true") => return Some(1.0),
        Some(raw) => raw,
    };
    let mut text = Vec::new();
    push_js_text(raw.as_bytes(), &mut text).ok()?;
    catalog_build_json::number_of(std::str::from_utf8(&text).ok()?).ok()
}

/// The list in a provider's answer, its items marked as episodes or seasons as the routes do.
fn listed(asked: &Asked, text: &str, is_portal: bool) -> Option<Listed> {
    let js = if text.starts_with('{') {
        JsObject::from_js(text)?.get("js").map(String::from)
    } else {
        None
    };
    let object = match js.as_deref() {
        Some(js) if js.starts_with('{') => Some(JsObject::from_js(js)?),
        _ => None,
    };
    let field = |key: &str| object.as_ref().and_then(|o| o.get(key));
    let (mut items, is_list) = match field("data") {
        None | Some("null") => (Vec::new(), false),
        Some(list) if list.starts_with('[') => match objects(list) {
            Some(items) => (items, true),
            None => {
                let entries: Vec<Value> = serde_json::from_str(list).ok()?;
                let fails = entries.iter().any(Value::is_null);
                return why(if fails { NO_LIST } else { "odd_answer" });
            }
        },
        Some(_) => return why(NO_LIST),
    };
    let total = field("total_items");
    let total = match asked.kind {
        // `res?.js?.total_items ?? 0`
        Kind::Series => given(&[total]).unwrap_or("0").to_string(),
        // `(res?.js && Number(res.js.total_items)) ?? 0`
        Kind::Movie => match js.as_deref() {
            None | Some("null") => "0".into(),
            Some(js) if falsy(js) => js.into(),
            _ => {
                let Some(n) = total_of(total) else {
                    return why("odd_total");
                };
                // As JSON.stringify writes it.
                if n.is_finite() {
                    let mut text = Vec::new();
                    push_number(n, &mut text);
                    String::from_utf8(text).ok()?
                } else {
                    "null".into()
                }
            }
        },
    };
    let (season, episode) = (asked.has_season(), asked.has_episode());
    for item in &mut items {
        if !is_portal {
            place_picture(item);
        }
        let own = item.get("is_episode").map(String::from);
        let named = truthy(item.get("series_number")) || truthy(own.as_deref());
        let is_episode = match asked.kind {
            Kind::Movie => (season && !episode) || named,
            Kind::Series => season || named,
        };
        item.set(
            "is_episode",
            if is_episode { Some("1".into()) } else { own },
        );
        if asked.kind == Kind::Movie && !season && !episode && !is_episode {
            item.set("is_season", Some("true".into()));
        }
    }
    Some(Listed {
        items,
        total,
        is_list,
    })
}

/// The Xtream and playlist clients write `screenshot_uri` right after `cmd`, undefined when there is
/// none. The door's JSON leaves that out, but in Node the key keeps its place for the picture set
/// later.
fn place_picture(item: &mut JsObject) {
    if item.get("screenshot_uri").is_some() {
        return;
    }
    let Some(cmd) = item.get("cmd").map(|cmd| format!("\"cmd\":{cmd}")) else {
        return;
    };
    let placed = format!("{cmd},\"screenshot_uri\":null");
    if let Some(mut placed) = JsObject::from_js(&item.to_json().replacen(&cmd, &placed, 1)) {
        placed.set("screenshot_uri", None);
        *item = placed;
    }
}

/// shared.ts stripUpstreamFields with a season's own picture (series.ts): an episode is no show,
/// so it has no stored details.
fn episode_out(item: &mut JsObject, ctx: &Ctx) -> Option<()> {
    let cover = item.get("cover").map(String::from);
    for upstream in ["stream_icon", "direct_source", "cover"] {
        item.remove(upstream);
    }
    if let Some(cover) = cover.filter(|c| c.starts_with('"') && c != "\"\"") {
        let url = proxied_image_url(&raw_str(&cover)?, &ctx.images())?;
        item.set("cover", Some(json_str(&url)));
    }
    let shot = match item.get("screenshot_uri").filter(|raw| !falsy(raw)) {
        None => String::new(),
        Some(raw) => proxied_image_url(&raw_str(raw)?, &ctx.images())?,
    };
    item.set("screenshot_uri", Some(json_str(&shot)));
    Some(())
}

// ── the database ───────────────────────────────────────────────────────────────

/// Whose answers these are: the active profile, and its last change, so that an answer from
/// another provider is never kept.
#[derive(Clone, Debug, PartialEq)]
struct Profile {
    /// The active one's id; None without one.
    active: Option<i64>,
    /// Its id range (profileSlots.ts).
    slot: i64,
    changed: Option<String>,
}

impl Profile {
    fn now(conn: &Connection) -> Option<Profile> {
        let row = conn
            .prepare_cached("SELECT id, updatedAt FROM config_profiles WHERE isActive = 1 LIMIT 1")
            .ok()?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()?;
        Some(match row {
            Some((id, changed)) => Profile {
                active: Some(id),
                slot: slot_of(conn, id)?,
                changed,
            },
            None => Profile {
                active: None,
                slot: 0,
                changed: None,
            },
        })
    }

    /// `(await getActiveProfileId()) || 0`.
    fn id(&self) -> i64 {
        self.active.unwrap_or(0)
    }

    /// xtreamCache.ts isNativeSeriesSource, for this profile's id range (profileSlots.ts).
    fn native_series(&self, conn: &Connection) -> Option<bool> {
        let key = match self.slot {
            0 => "portal_series_source".to_string(),
            slot => format!("portal_series_source@{slot}"),
        };
        let Some(stored) = cached_text(conn, &key)? else {
            return Some(false);
        };
        Some(serde_json::from_str::<Value>(&stored).ok()? == "native")
    }
}

/// The id range of a profile.
fn slot_of(conn: &Connection, profile: i64) -> Option<i64> {
    let slots: Option<String> = conn
        .prepare_cached("SELECT value FROM system_config WHERE key = 'profile_id_slots'")
        .ok()?
        .query_row([], |r| r.get(0))
        .optional()
        .ok()?;
    let slots: Option<Value> = slots.and_then(|text| serde_json::from_str(&text).ok());
    let slot = slots.and_then(|slots| slots.get(profile.to_string())?.as_i64());
    slot.or_else(|| why("no_id_range"))
}

/// shared.ts servesDetail: whether a kept answer without a season is the title's own list. Before
/// 2026-12-22 the episodes of season "0" were kept as that.
fn is_whole(stored: &str, body: &Body) -> Option<bool> {
    let marked = JsObject::from_js(stored)?.get("whole") == Some("true");
    Some(marked || !body.data.iter().any(|i| truthy(i.get("is_episode"))))
}

/// A row of content_cache, and until when it counts.
fn kept_row(conn: &Connection, key: &str, profile: i64) -> Option<Option<(String, u64)>> {
    let row: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT response, expiresAt FROM content_cache WHERE cacheKey = ?1 AND profileId = ?2",
        )
        .ok()?
        .query_row(params![key, profile], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .ok()?;
    match row {
        None => Some(None),
        Some((response, expires)) => Some(Some((response, parse_sequelize_date(&expires)?))),
    }
}

/// shared.ts rebaseOrigin: a kept answer, its addresses moved to `origin`.
fn unpacked(stored: &str, origin: &str) -> Option<Body> {
    let stored = JsObject::from_js(stored)?;
    let mut response = stored.get("response")?.to_string();
    let from = match stored.get("origin") {
        None | Some("null") => String::new(),
        raw => raw_str(raw?)?,
    };
    if !from.is_empty() && from != origin {
        response = response.replace(&from, origin);
    }
    let head = JsObject::from_js(&response)?;
    let data = objects(head.get("data")?)?;
    Some(Body { head, data })
}

/// The lists kept under keys that begin so, whether or not they still count.
fn kept_lists(conn: &Connection, prefix: &str, profile: i64) -> Option<Vec<Vec<JsObject>>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT response FROM content_cache WHERE cacheKey >= ?1 AND cacheKey < ?2 AND profileId = ?3",
        )
        .ok()?;
    // Every prefix ends with ":", and ";" comes next.
    let after = format!("{};", prefix.strip_suffix(':')?);
    let rows: Vec<String> = statement
        .query_map(params![prefix, after, profile], |r| r.get(0))
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    rows.iter()
        .map(|stored| Some(unpacked(stored, "")?.data))
        .collect()
}

/// Whether a category's list, as the cache keeps it, holds the title.
fn holds(list: &str, field: &str, id: &str) -> bool {
    // A quote inside a text is escaped, so this is only ever the field itself.
    let name = format!("\"{field}\":");
    list.match_indices(&name).any(|(at, _)| {
        let value = &list[at + name.len()..];
        let (value, end): (&str, &[u8]) = match value.strip_prefix('"') {
            Some(text) => (text, b"\""),
            None => (value, b",}"),
        };
        value.starts_with(id)
            && value
                .as_bytes()
                .get(id.len())
                .is_some_and(|b| end.contains(b))
    })
}

/// The category a title asked for with "*" is in: "*" when no list has it.
fn category_of(conn: &Connection, asked: &Asked, profile: &Profile) -> Option<String> {
    let kind = asked.kind_text();
    let (list, field) = match asked.kind {
        Kind::Movie => ("vod_streams_", "stream_id"),
        Kind::Series => ("series_list_", "series_id"),
    };
    let has = |category: &str| -> Option<bool> {
        let list = cached_text(conn, &format!("{list}{category}"))?;
        Some(list.is_some_and(|list| holds(&list, field, &asked.movie)))
    };
    if asked.kind == Kind::Movie && (asked.has_season() || asked.has_episode()) {
        // An episode's file: the apps ask the movies route, with the show's id. No list of movies
        // has it, and reading them all to find that out takes a while.
        let known = |kind: &str| -> Option<bool> {
            conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM content_meta WHERE id = ?1)")
                .ok()?
                .query_row([format!("{kind}_{}", asked.movie)], |r| r.get(0))
                .ok()
        };
        if known("series")? && !known("movie")? {
            return Some("*".into());
        }
    }
    let ids: Vec<String> = conn
        .prepare_cached("SELECT id FROM genres WHERE type = ?1 AND profileId = ?2 ORDER BY rowid")
        .ok()?
        .query_map(params![kind, profile.id()], |r| r.get(0))
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    let ids = ids.iter().map(|id| strip_id(id, kind));
    let ids: Vec<&str> = ids.filter(|id| !id.is_empty() && *id != "*").collect();
    if asked.kind == Kind::Series {
        // series.ts looks through the categories in their order, hidden ones too.
        for id in ids {
            if has(id)? {
                return Some(id.into());
            }
        }
        return Some("*".into());
    }
    // overrides.ts getHiddenGenreIds: the profile's own row decides, else the one for all.
    let hidden = |id: &str| -> Option<bool> {
        let own = profile.active.map(|p| format!("p{p}:{kind}_{id}"));
        for key in [own, Some(format!("{kind}_{id}"))].into_iter().flatten() {
            let row: Option<Option<bool>> = conn
                .prepare_cached("SELECT hidden FROM genre_overrides WHERE genre_key = ?1")
                .ok()?
                .query_row([key], |r| r.get(0))
                .optional()
                .ok()?;
            if let Some(hidden) = row {
                return Some(hidden.unwrap_or(false));
            }
        }
        Some(false)
    };
    // catalog/all.ts: where the title's row says it is, when its list agrees; else the first
    // category shown that has it; movies.ts then looks in the hidden ones.
    let told: Option<Option<String>> = conn
        .prepare_cached("SELECT portalCategoryId FROM content_meta WHERE id = ?1")
        .ok()?
        .query_row([format!("movie_{}", asked.movie)], |r| r.get(0))
        .optional()
        .ok()?;
    if let Some(told) = told.flatten()
        && ids.contains(&told.as_str())
        && !hidden(&told)?
        && has(&told)?
    {
        return Some(told);
    }
    let mut in_hidden = None;
    for id in ids {
        let is_hidden = hidden(id)?;
        if (!is_hidden || in_hidden.is_none()) && has(id)? {
            if !is_hidden {
                return Some(id.into());
            }
            in_hidden = Some(id.to_string());
        }
    }
    Some(in_hidden.unwrap_or_else(|| "*".into()))
}

// ── what is remembered ─────────────────────────────────────────────────────────

struct Remembered<T> {
    values: HashMap<String, T>,
    order: VecDeque<String>,
}

impl<T> Default for Remembered<T> {
    fn default() -> Self {
        Remembered {
            values: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T: Clone> Remembered<T> {
    fn put(&mut self, id: String, value: T) {
        if self.values.insert(id.clone(), value).is_none() {
            self.order.push_back(id);
            if self.order.len() > MAX_REMEMBERED
                && let Some(oldest) = self.order.pop_front()
            {
                self.values.remove(&oldest);
            }
        }
    }

    fn get(&self, id: &str) -> Option<T> {
        self.values.get(id).cloned()
    }
}

#[derive(Default)]
struct Memory {
    /// tmdbEpisodes.ts seasonNumbers.
    seasons: Remembered<i64>,
    /// seasonMerge.ts episodeSource.
    episodes: Remembered<Source>,
}

impl Memory {
    /// rememberSeasonNumbers. A season this cannot number is looked at again when asked for.
    fn seasons(&mut self, items: &[JsObject]) {
        for item in items {
            let id = given(&[item.get("id")]).and_then(|id| js_string(Some(id)));
            if let (Some(id), Some(n)) = (id, season_number_of(item).filter(|n| *n != 0)) {
                self.seasons.put(id, n);
            }
        }
    }

    /// rememberSource.
    fn episodes(&mut self, items: &[JsObject], source: &Source) {
        for item in items {
            if let Some(id) = given(&[item.get("id")]).and_then(|id| js_string(Some(id))) {
                self.episodes.put(id, source.clone());
            }
        }
    }
}

// ── answering ──────────────────────────────────────────────────────────────────

/// A question to the provider that others may be waiting for.
type Asking = Arc<OnceCell<Arc<Answer>>>;

/// Opens titles: one for the whole server.
pub struct Titles {
    catalog: Arc<Catalog>,
    /// The database file, for keeping answers.
    path: PathBuf,
    reader: Mutex<Option<Connection>>,
    writer: Mutex<Option<Connection>>,
    asking: Mutex<HashMap<String, Asking>>,
    /// Turns for `category`.
    lookups: Semaphore,
    memory: Mutex<Memory>,
}

impl Titles {
    pub fn new(path: PathBuf, catalog: Arc<Catalog>) -> Arc<Titles> {
        Arc::new(Titles {
            catalog,
            path,
            reader: Mutex::default(),
            writer: Mutex::default(),
            asking: Mutex::default(),
            lookups: Semaphore::new(LOOKUPS_AT_ONCE),
            memory: Mutex::default(),
        })
    }

    /// Answers a viewer's request. Err: left to Node, for this reason.
    pub async fn answer<D, N>(
        self: &Arc<Self>,
        asked: Asked,
        ctx: Ctx,
        door: Arc<D>,
        node: N,
    ) -> Result<Outcome, Left>
    where
        D: ProviderDoor + Send + Sync + 'static,
        N: PortalCalls,
    {
        let rules = self.catalog.rules(ctx.title_words.as_ref());
        let run = Run {
            titles: self.clone(),
            ctx: Arc::new(ctx),
            rules,
            door,
            node,
        };
        // On a task of its own: the app may hang up.
        let work = tokio::spawn(async move { run.open(&asked).await });
        work.await.map_err(|_| "failed")?
    }

    /// The query to send Node for a request that is left to it: with the number of the season,
    /// which Node does not know when the list of seasons was given out here. None: as it is.
    pub fn for_node(&self, asked: &Asked, query: &str) -> Option<String> {
        let season = asked.season.as_deref()?;
        if asked.kind != Kind::Series || asked.number.is_some() || season.starts_with("m:") {
            return None;
        }
        let n = self.memory().seasons.get(season)?;
        let had = |pair: &&str| !pair.starts_with("seasonNumber=");
        let rest: Vec<&str> = query.split('&').filter(had).collect();
        Some(format!("{}&seasonNumber={n}", rest.join("&")))
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps an answer, unless the profile was changed since it was asked for.
    fn keep(&self, key: &str, profile: &Profile, stored: &str) -> Option<()> {
        let mut held = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if held.is_none() {
            *held = crate::db::open(&self.path).ok();
        }
        let tx = (*held)
            .as_mut()?
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .ok()?;
        if Profile::now(&tx)? != *profile {
            return None;
        }
        let now = now_ms();
        tx.prepare_cached(
            "INSERT INTO content_cache (cacheKey, profileId, response, expiresAt, createdAt, updatedAt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT (cacheKey) DO UPDATE SET profileId = excluded.profileId,
             response = excluded.response, expiresAt = excluded.expiresAt, updatedAt = excluded.updatedAt",
        )
        .ok()?
        .execute(params![
            key,
            profile.id(),
            stored,
            sequelize_date(now + KEPT_MS),
            sequelize_date(now)
        ])
        .ok()?;
        tx.commit().ok()
    }
}

/// One request being answered.
struct Run<D, N> {
    titles: Arc<Titles>,
    ctx: Arc<Ctx>,
    rules: Arc<Rules>,
    door: Arc<D>,
    node: N,
}

impl<D, N: Clone> Clone for Run<D, N> {
    fn clone(&self) -> Self {
        Run {
            titles: self.titles.clone(),
            ctx: self.ctx.clone(),
            rules: self.rules.clone(),
            door: self.door.clone(),
            node: self.node.clone(),
        }
    }
}

/// A season's episodes, and what TMDB still has to be asked for.
enum Episodes {
    Done(Vec<JsObject>),
    Ask {
        items: Vec<JsObject>,
        tmdb: i64,
        season: i64,
    },
}

impl<D, N> Run<D, N>
where
    D: ProviderDoor + Send + Sync + 'static,
    N: PortalCalls,
{
    /// Work with the database, on a thread that may wait.
    async fn with_database<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Self, &Connection) -> Option<T> + Send + 'static,
    ) -> Result<T, Left> {
        let run = self.clone();
        let work = tokio::task::spawn_blocking(move || {
            let (made, reason) = watched(|| {
                let titles = &run.titles;
                let mut held = titles.reader.lock().unwrap_or_else(PoisonError::into_inner);
                if held.is_none() {
                    *held = titles.catalog.open().ok();
                }
                f(&run, held.as_ref()?)
            });
            made.ok_or(reason)
        });
        work.await.map_err(|_| "failed")?
    }

    /// Asks the provider; equal questions at the same moment are one.
    async fn ask(&self, op: Op, args: Value) -> Arc<Answer> {
        let key = format!("{} {args}", op.as_str());
        let asking = || {
            let asking = self.titles.asking.lock();
            asking.unwrap_or_else(PoisonError::into_inner)
        };
        let cell = asking().entry(key.clone()).or_default().clone();
        let door = self.door.clone();
        let answer = cell
            .get_or_init(move || async move { Arc::new(door.ask_provider(op, args).await) })
            .await
            .clone();
        let mut all = asking();
        if all.get(&key).is_some_and(|now| Arc::ptr_eq(now, &cell)) {
            all.remove(&key);
        }
        answer
    }

    /// seasonMerge.ts mergeSeriesHandler and mergeMoviesHandler.
    async fn open(&self, asked: &Asked) -> Result<Outcome, Left> {
        let season = asked.season.as_deref().unwrap_or("");
        let got = match (decode(season), asked.kind) {
            (Some((_, sources)), _) if asked.one_episode() => {
                self.episode_file(asked, sources).await?
            }
            (Some((n, sources)), Kind::Series) => self.merged_episodes(asked, n, sources).await?,
            // A season's episodes on the movies route: the first part's.
            (Some((_, sources)), Kind::Movie) => {
                let first = sources.first().ok_or("shape")?;
                self.plain(&asked.of(first)).await?
            }
            (None, Kind::Series) if season.is_empty() && !asked.one_episode() => {
                self.seasons(asked).await?
            }
            _ => self.plain(asked).await?,
        };
        Ok(match got {
            Got::Body(body) => reply(StatusCode::OK, body.json()),
            Got::Failed => {
                let what = match asked.kind {
                    Kind::Movie => "movies",
                    Kind::Series => "series",
                };
                reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(r#"{{"success":false,"error":"Failed to retrieve {what}."}}"#),
                )
            }
        })
    }

    // ── the plain routes ──

    /// movies.ts and series.ts for one title of the provider.
    async fn plain(&self, asked: &Asked) -> Result<Got, Left> {
        let key = asked.kept_key();
        let (look, of) = (key.clone(), asked.clone());
        let (profile, kept, native) = self
            .with_database(move |run, conn| {
                let profile = Profile::now(conn)?;
                let ids = [Some(&of.movie), of.season.as_ref(), of.episode.as_ref()];
                if ids
                    .into_iter()
                    .flatten()
                    .any(|id| of_other_profile(id, profile.slot))
                {
                    let nothing = Body::new(of.page(), "0", Vec::new(), run.ctx.is_portal)?;
                    return Some((profile, Some(nothing), false));
                }
                let kept = match &look {
                    Some(key) => kept_row(conn, key, profile.id())?,
                    None => None,
                };
                let kept = match kept.filter(|(_, until)| now_ms() < *until) {
                    Some((stored, _)) => {
                        let body = unpacked(&stored, &run.ctx.origin)?;
                        (of.has_season() || is_whole(&stored, &body)?).then_some(body)
                    }
                    None => None,
                };
                let native =
                    of.kind == Kind::Series && kept.is_none() && profile.native_series(conn)?;
                Some((profile, kept, native))
            })
            .await?;
        if let Some(body) = kept {
            return self.with_episodes(asked, &profile, body).await;
        }

        let category = match asked.category.as_deref() {
            // Only a portal is told the category; the others know a title by its id.
            Some("*") if self.ctx.is_portal => self.category(asked, &profile).await?,
            given => given.unwrap_or("0").to_string(),
        };
        let Some((mut list, mut slot)) = self.list(asked, &category, native).await? else {
            return Ok(Got::Failed);
        };
        let whole_title = match asked.kind {
            Kind::Movie => !asked.has_season() && !asked.has_episode(),
            Kind::Series => !asked.has_season(),
        };
        if list.items.is_empty() && list.is_list && whole_title && asked.page() == 1 {
            // "vcat_" is a category of ours: the portal was asked in every one of its own.
            let everywhere =
                !self.ctx.is_portal || category == "*" || category.starts_with("vcat_");
            let is_gone = if everywhere {
                true
            } else {
                // The category may be stale: once more, in every one.
                match self.list(asked, "*", native).await {
                    Ok(Some((all, of))) if all.is_list => {
                        let is_gone = all.items.is_empty() && of == slot;
                        if !all.items.is_empty() {
                            (list, slot) = (all, of);
                        }
                        is_gone
                    }
                    _ => false,
                }
            };
            if is_gone && slot == Some(profile.slot) {
                self.gone(asked, &profile, category);
            }
        }
        if !list.items.is_empty() && asked.one_episode() {
            // What could leave this to Node does so before a link is made.
            let (items, total) = (list.items.clone(), list.total.clone());
            let tried = self.finished(asked, &profile, items, total).await?;
            self.with_episodes(asked, &profile, tried).await?;
            self.with_links(asked, native, &mut list.items).await;
        }
        let keep = key.filter(|_| !list.items.is_empty() && slot == Some(profile.slot));
        let body = self
            .finished(asked, &profile, list.items, list.total)
            .await?;
        if let Some(key) = keep {
            self.keep(key, asked, &profile, &body).await;
        }
        self.with_episodes(asked, &profile, body).await
    }

    /// The provider's list for a title in a category, and the id range it is from; None: it failed.
    async fn list(
        &self,
        asked: &Asked,
        category: &str,
        native: bool,
    ) -> Result<Option<(Listed, Option<i64>)>, Left> {
        let (op, mut args) = asked.question(category, native);
        if category == "*" {
            args["category"] = json!("*");
        }
        let answer = self.ask(op, args).await;
        let Answer::Ok(given) = &*answer else {
            return Ok(None);
        };
        match watched(|| listed(asked, given, self.ctx.is_portal)) {
            (Some(made), _) => Ok(Some((made, given.slot))),
            (None, NO_LIST) => {
                let id = format!("{}_{}", asked.kind_text(), asked.movie);
                crate::log::log(json!({ "event": "title_not_listed", "id": id, "why": NO_LIST }));
                Ok(None)
            }
            (None, reason) => Err(reason),
        }
    }

    /// The category of a title asked for with "*". On a connection of its own: it can read every
    /// list, and an answer that is kept never waits for that.
    async fn category(&self, asked: &Asked, profile: &Profile) -> Result<String, Left> {
        let _turn = self.titles.lookups.acquire().await;
        let (titles, asked, profile) = (self.titles.clone(), asked.clone(), profile.clone());
        let work = tokio::task::spawn_blocking(move || {
            let (made, reason) = watched(|| {
                let conn = titles.catalog.open().ok()?;
                category_of(&conn, &asked, &profile)
            });
            made.ok_or(reason)
        });
        work.await.map_err(|_| "failed")?
    }

    /// The provider has the title no more: Node hides it. Its viewers keep what they have of it.
    fn gone(&self, asked: &Asked, profile: &Profile, category: String) {
        let (run, asked, profile) = (self.clone(), asked.clone(), profile.clone());
        tokio::spawn(async move {
            // The profile may have been switched while the provider was asked.
            let now = run.with_database(|_, conn| Profile::now(conn)).await;
            if now.as_ref() != Ok(&profile) {
                return;
            }
            let id = format!("{}_{}", asked.kind_text(), asked.movie);
            let message = json!({
                "id": &id,
                "category": category,
                "slot": profile.slot,
                "titles": 0,
            });
            let told = run
                .node
                .ask_node("/__front/title-gone", message, GONE_LIMIT);
            // The next one to open it says so again.
            if let Err(why) = told.await {
                crate::log::log(json!({ "event": "title_gone_not_told", "id": id, "why": why }));
            }
        });
    }

    /// A new play link for each file of an episode; one that cannot be made leaves the old.
    async fn with_links(&self, asked: &Asked, native: bool, items: &mut [JsObject]) {
        let op = match asked.kind {
            Kind::Series if native => Op::SeriesLink,
            _ => Op::MovieLink,
        };
        for item in items {
            let value = |raw: Option<&str>| -> Option<Value> { serde_json::from_str(raw?).ok() };
            let mut series = value(given(&[item.get("series_number")])).unwrap_or(json!("0"));
            if op == Op::SeriesLink && !series.is_string() {
                series = json!(series.to_string());
            }
            let id: Value = value(item.get("id")).unwrap_or(json!("undefined"));
            let args = json!({ "series": series, "id": id, "download": 0 });
            let answer = self.ask(op, args).await;
            let Answer::Ok(text) = &*answer else { continue };
            let link = JsObject::from_js(text)
                .and_then(|o| JsObject::from_js(o.get("js")?))
                .and_then(|js| raw_str(js.get("cmd")?));
            if let Some(link) = link.filter(|l| !l.is_empty()) {
                let link = link.strip_prefix("ffrt ").unwrap_or(&link);
                item.set("cmd", Some(json_str(link)));
            }
        }
    }

    /// The items as they go out: stored details, this server's pictures, sealed links.
    async fn finished(
        &self,
        asked: &Asked,
        profile: &Profile,
        items: Vec<JsObject>,
        total: String,
    ) -> Result<Body, Left> {
        let (asked, profile) = (asked.clone(), profile.id());
        self.with_database(move |run, conn| {
            let ctx = &run.ctx;
            let mut items = items;
            let items = if asked.kind == Kind::Series && asked.has_season() {
                for item in &mut items {
                    let link = item.get("cmd").and_then(raw_str);
                    if let Some(link) = link {
                        let sealed = seal(&link, Some(&ctx.origin), &ctx.secret);
                        item.set("cmd", Some(json_str(&sealed)));
                    }
                    episode_out(item, ctx).or_else(|| why("episode_item"))?;
                }
                items
            } else {
                let page_ctx = PageCtx {
                    images: ctx.images(),
                    series_flag: "",
                    profile_id: profile,
                    rules: &run.rules,
                    media_ids: run.titles.catalog.media_ids(),
                    categories: None,
                };
                let of_an_episode = [&asked.season, &asked.episode]
                    .into_iter()
                    .flatten()
                    .any(|v| !matches!(v.as_str(), "" | "0"));
                let owner = match asked.kind {
                    Kind::Series => Owner::Own,
                    Kind::Movie if of_an_episode => Owner::Nobody,
                    Kind::Movie => Owner::Title(&asked.movie),
                };
                enriched(conn, asked.kind, items, owner, &page_ctx).or_else(|| why("title_item"))?
            };
            Body::new(asked.page(), &total, items, ctx.is_portal)
        })
        .await
    }

    /// shared.ts keptDetail.
    async fn keep(&self, key: String, asked: &Asked, profile: &Profile, body: &Body) {
        let origin = json_str(&self.ctx.origin);
        let whole = if asked.has_season() {
            ""
        } else {
            "\"whole\":true,"
        };
        let stored = format!(r#"{{"origin":{origin},{whole}"response":{}}}"#, body.json());
        let (titles, profile) = (self.titles.clone(), profile.clone());
        let work = tokio::task::spawn_blocking(move || titles.keep(&key, &profile, &stored));
        let _ = tokio::time::timeout(KEPT_WAIT, work).await;
    }

    /// series.ts withEpisodeVideo: what a series' answer gets on its way out.
    async fn with_episodes(
        &self,
        asked: &Asked,
        profile: &Profile,
        mut body: Body,
    ) -> Result<Got, Left> {
        if asked.kind == Kind::Movie {
            return Ok(Got::Body(body));
        }
        if !asked.has_season() {
            self.titles.memory().seasons(&body.data);
            return Ok(Got::Body(body));
        }
        if body.data.is_empty() {
            return Ok(Got::Body(body));
        }
        let items = std::mem::take(&mut body.data);
        let (of, id) = (asked.clone(), profile.id());
        let episodes = self
            .with_database(move |run, conn| run.named(conn, &of, id, items))
            .await?;
        let (items, season) = match episodes {
            Episodes::Done(items) => (items, None),
            Episodes::Ask {
                items,
                tmdb,
                season,
            } => {
                let args = json!({ "tmdbId": tmdb, "season": season });
                let answer = self.ask(Op::TmdbSeason, args).await;
                let season = match &*answer {
                    Answer::Ok(text) => Some(read_season(text)),
                    _ => None, // TMDB does not answer: the portal's own
                };
                (items, season)
            }
        };
        body.data = self
            .with_database(move |run, conn| {
                let mut items = items;
                if let Some(Season::Episodes(episodes)) = season {
                    apply_tmdb_episodes(&mut items, &episodes, &run.ctx.images())?;
                }
                with_episode_video(conn, &mut items, id)?;
                Some(items)
            })
            .await?;
        Ok(Got::Body(body))
    }

    /// tmdbEpisodes.ts withTmdbEpisodes, up to where TMDB is asked.
    fn named(
        &self,
        conn: &Connection,
        asked: &Asked,
        profile: i64,
        mut items: Vec<JsObject>,
    ) -> Option<Episodes> {
        plain_episode_names(&mut items).or_else(|| why("episode_name"))?;
        let number = match asked.number {
            Some(n) => Some(n),
            None => self.season_number(conn, asked, profile)?,
        };
        let Some(season) = number else {
            return Some(Episodes::Done(items));
        };
        let Some(tmdb) = tmdb_id_of(conn, &asked.movie)? else {
            return Some(Episodes::Done(items));
        };
        match stored_season(conn, tmdb, season)? {
            Season::Episodes(episodes) => {
                apply_tmdb_episodes(&mut items, &episodes, &self.ctx.images())?;
            }
            Season::None => {}
            Season::Missing => {
                return Some(Episodes::Ask {
                    items,
                    tmdb,
                    season,
                });
            }
        }
        Some(Episodes::Done(items))
    }

    /// The number of the season asked for: remembered, or in the kept list of the show's seasons.
    /// Without either the episodes stay as the portal names them: asking for the list again would
    /// be a request Node does not make.
    fn season_number(&self, conn: &Connection, asked: &Asked, profile: i64) -> Option<Option<i64>> {
        let season = asked.season.as_deref().unwrap_or("");
        if let Some(n) = self.titles.memory().seasons.get(season) {
            return Some(Some(n));
        }
        let key = format!("series-detail-v2:{}:0:1", asked.movie);
        let Some((stored, _)) = kept_row(conn, &key, profile)? else {
            return Some(None);
        };
        for item in unpacked(&stored, "")?.data {
            if truthy(item.get("is_episode")) {
                continue;
            }
            if js_string(item.get("id")).as_deref() == Some(season) {
                return Some(Some(season_number_of(&item)?).filter(|n| *n != 0));
            }
        }
        Some(None)
    }

    // ── seasons in parts (seasonMerge.ts) ──

    /// Asks for each of these, at most `limit` at once, and gives the answers in their order.
    async fn each(&self, asks: Vec<Asked>, limit: usize) -> Result<Vec<Got>, Left> {
        let turns = Arc::new(Semaphore::new(limit));
        let mut works = Vec::with_capacity(asks.len());
        for asked in asks {
            let (run, turns) = (self.clone(), turns.clone());
            works.push(tokio::spawn(async move {
                let _turn = turns.acquire().await;
                run.plain(&asked).await
            }));
        }
        let mut answers = Vec::with_capacity(works.len());
        for work in works {
            answers.push(work.await.map_err(|_| "failed")?);
        }
        answers.into_iter().collect()
    }

    /// A show's seasons: those of all its parts when it is listed in parts.
    async fn seasons(&self, asked: &Asked) -> Result<Got, Left> {
        let movie = asked.movie.clone();
        let parts = self
            .with_database(move |run, conn| {
                let slot = Profile::now(conn)?.slot;
                if of_other_profile(&movie, slot) {
                    return Some(None);
                }
                find_parts(conn, &run.rules, &movie, slot)
            })
            .await?;
        let Some(parts) = parts else {
            return self.plain(asked).await;
        };
        let asks = parts.iter().map(|part| Asked {
            movie: part.id.clone(),
            page: Some(1),
            ..asked.clone()
        });
        let answers = self.each(asks.collect(), PARTS_AT_ONCE).await?;
        let tmdb = parts.iter().find_map(|p| p.tmdb);
        let lists: Vec<PartSeasons> = parts
            .into_iter()
            .zip(&answers)
            .map(|(part, got)| {
                let seasons = got.data().iter();
                let seasons = seasons.filter(|s| !truthy(s.get("is_episode")));
                PartSeasons {
                    part,
                    seasons: seasons.cloned().collect(),
                }
            })
            .collect();
        let merge = |count| merge_seasons(&self.rules, &lists, count).ok_or("odd_value");
        let (mut merged, undecided) = merge(None)?;
        if undecided && let Some(show) = tmdb {
            // Asked for only where it could change the numbers. Unknown, they stay as they are.
            let answer = self
                .ask(Op::TmdbSeasonCount, json!({ "tmdbId": show }))
                .await;
            if let Answer::Ok(given) = &*answer
                && let Ok(count) = given.json.parse::<i64>()
            {
                merged = merge(Some(count))?.0;
            }
        }
        if merged.is_empty() {
            // Node asks for the opened title once more, and gets the same.
            return match answers.into_iter().next() {
                Some(own) if asked.page() == 1 => Ok(own),
                _ => self.plain(asked).await,
            };
        }
        self.titles.memory().seasons(&merged);
        let total = merged.len().to_string();
        let body = Body::new(1, &total, merged, self.ctx.is_portal).ok_or("odd_value")?;
        Ok(Got::Body(body))
    }

    /// Every episode of one part's season, page by page.
    async fn all_episodes(&self, asked: &Asked) -> Result<Vec<JsObject>, Left> {
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let asked = Asked {
                page: Some(page),
                ..asked.clone()
            };
            let Got::Body(body) = self.plain(&asked).await? else {
                break;
            };
            if body.data.is_empty() {
                break;
            }
            let count = body.data.len();
            all.extend(body.data);
            let total = total_of(body.head.get("total_items")).ok_or("odd_total")?;
            let total = if total.is_nan() { 0.0 } else { total };
            if all.len() as f64 >= total || count < PER_PAGE {
                break;
            }
        }
        Ok(all)
    }

    /// The episodes of a merged season.
    async fn merged_episodes(
        &self,
        asked: &Asked,
        n: i64,
        sources: Vec<Source>,
    ) -> Result<Got, Left> {
        let id = json_str(asked.season.as_deref().unwrap_or(""));
        let tag = |items: &mut [JsObject]| {
            for item in items {
                item.set("season_id", Some(id.clone()));
            }
        };
        let of = |source: &Source| Asked {
            number: Some(n).filter(|n| *n > 0),
            ..asked.of(source)
        };
        if let [source] = &sources[..] {
            let mut got = self.plain(&of(source)).await?;
            self.titles.memory().episodes(got.data(), source);
            if let Got::Body(body) = &mut got {
                tag(&mut body.data);
            }
            return Ok(got);
        }
        let turns = Arc::new(Semaphore::new(COPIES_AT_ONCE));
        let mut works = Vec::with_capacity(sources.len());
        for source in &sources {
            let (run, turns, asked) = (self.clone(), turns.clone(), of(source));
            works.push(tokio::spawn(async move {
                let _turn = turns.acquire().await;
                run.all_episodes(&asked).await
            }));
        }
        let mut lists = Vec::with_capacity(works.len());
        for work in works {
            lists.push(work.await.map_err(|_| "failed")?);
        }
        let lists: Vec<Vec<JsObject>> = lists.into_iter().collect::<Result<_, _>>()?;
        for (items, source) in lists.iter().zip(&sources) {
            self.titles.memory().episodes(items, source);
        }
        let qualities = self
            .with_database(move |run, conn| qualities(conn, &run.rules, &sources))
            .await?;
        let copies = qualities.into_iter().zip(lists).collect();
        let all = merge_episodes(&self.rules, copies).ok_or("odd_value")?;
        let (page, total) = (asked.page(), all.len().to_string());
        let shown = all.into_iter().skip((page - 1) * PER_PAGE).take(PER_PAGE);
        let mut shown: Vec<JsObject> = shown.collect();
        tag(&mut shown);
        let body = Body::new(page, &total, shown, self.ctx.is_portal).ok_or("odd_value")?;
        Ok(Got::Body(body))
    }

    /// An episode's file: from the part the episode came from, else from each in turn.
    async fn episode_file(&self, asked: &Asked, sources: Vec<Source>) -> Result<Got, Left> {
        let episode = asked.episode.clone().unwrap_or_default();
        // Episode ids are not the provider's own across shows: only a part of this season counts.
        let known = self.titles.memory().episodes.get(&episode);
        let known = match known.filter(|source| sources.contains(source)) {
            Some(source) => Some(source),
            None => self.source_in_kept(episode, sources.clone()).await?,
        };
        let others = sources.into_iter().filter(|s| Some(s) != known.as_ref());
        let order: Vec<Source> = known.iter().cloned().chain(others).collect();
        let mut last = Got::Failed;
        for source in &order {
            last = self.plain(&asked.of(source)).await?;
            if !last.data().is_empty() {
                break;
            }
        }
        Ok(last)
    }

    /// The part whose kept episodes include this one.
    async fn source_in_kept(
        &self,
        episode: String,
        sources: Vec<Source>,
    ) -> Result<Option<Source>, Left> {
        self.with_database(move |_, conn| {
            let profile = Profile::now(conn)?.id();
            for source in sources {
                let prefix = format!("series-detail-v2:{}:{}:", source.part, source.season);
                let lists = kept_lists(conn, &prefix, profile)?;
                let is_it = |e: &JsObject| js_string(e.get("id")).as_ref() == Some(&episode);
                if lists.iter().flatten().any(is_it) {
                    return Some(Some(source));
                }
            }
            Some(None)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::{difference, fill};
    use crate::provider_door::Given;
    use crate::sealed_cmd::unseal;
    use regex::Regex;
    use std::path::Path;

    fn read(path: &str, query: &str) -> Option<Asked> {
        Asked::read(path, Some(query))
    }

    #[test]
    fn requests_that_open_a_title_are_read() {
        let series = |q: &str| read("/api/v2/series", q);
        let movies = |q: &str| read("/api/v2/movies", q);
        let key = |a: Option<Asked>| a.and_then(|a| a.kept_key());
        assert_eq!(
            key(movies("category=*&movieId=5&pageAtaTime=1")).as_deref(),
            Some("movie-detail-v2:5:0:1")
        );
        for q in [
            "movieId=5",
            "movieId=5&seasonId=&page=1",
            "movieId=5&search=",
            "movieId=5&category=Kr%C3%ADmi+%26+Drama",
        ] {
            assert_eq!(key(series(q)).as_deref(), Some("series-detail-v2:5:0:1"));
        }
        // The specials are a season, not the season list.
        assert_eq!(key(series("movieId=5&seasonId=0")), None);
        let merged = series("movieId=5&seasonId=m%3A2%3A5.1%7E7.2&page=3");
        assert_eq!(
            key(merged).as_deref(),
            Some("series-detail-v2:5:m:2:5.1~7.2:3")
        );
        assert_eq!(key(movies("movieId=5&seasonId=1&episodeId=9")), None);
        assert_eq!(series("movieId=5&seasonNumber=0").unwrap().number, None);
        for q in [
            "category=10",
            "movieId=0",
            "movieId=L5",
            "movieId=05",
            "movieId=9007199254740993",
            "movieId=5&search=a",
            "movieId=5&page=0",
            "movieId=5&page=1&page=2",
            "movieId=5&seasonId=m:2:5",
            "movieId=5&episodeId=LF7",
            "movieId=5&seasonNumber=x",
            "movieId=5&token=a",
            "movieId=5&",
        ] {
            assert_eq!(series(q), None, "{q}");
        }
    }

    #[test]
    fn a_title_is_found_in_a_list_by_its_id_alone() {
        let list = r#"[{"num":12,"name":"\"stream_id\":7,","stream_id":"5"},{"stream_id":123,"a":1},{"stream_id":9}]"#;
        for (id, want) in [
            ("5", true),
            ("123", true),
            ("9", true),
            ("12", false),
            ("7", false),
        ] {
            assert_eq!(holds(list, "stream_id", id), want, "{id}");
        }
    }

    #[test]
    fn lists_are_taken_apart() {
        let list = r#"[{"a":"},{\"","b":[1,{"c":2}]},{}]"#;
        let items = objects(list).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(list_json(&items), list);
        assert_eq!(objects("[]").unwrap().len(), 0);
        assert!(objects("[1]").is_none() && objects("[{},]").is_none());
    }

    #[test]
    fn a_missing_picture_keeps_its_place() {
        let mut item =
            JsObject::from_js(r#"{"id":1,"cmd":"","time":0,"series":[{"cmd":""}]}"#).unwrap();
        place_picture(&mut item);
        item.set("screenshot_uri", Some("\"x\"".into()));
        let want = r#"{"id":1,"cmd":"","screenshot_uri":"x","time":0,"series":[{"cmd":""}]}"#;
        assert_eq!(item.to_json(), want);
    }

    // ── the recorded answers ──

    /// The provider as it was recorded, and what is asked of it.
    struct Recorded {
        /// op, arguments, answer (as `Answer`'s text), in the order Node got them.
        answers: Vec<(String, Value, Value)>,
        asked: Mutex<Vec<(String, Value)>>,
        path: PathBuf,
        slow: bool,
        is_portal: bool,
        /// The id range its answers are from.
        slot: i64,
        /// Questions Node did not ask.
        strange: Mutex<Vec<String>>,
    }

    /// Link questions hold the id as a number or its text; only a portal reads the category.
    fn same(op: &str, a: &Value, b: &Value, is_portal: bool) -> bool {
        if !op.ends_with("_link") {
            let mut a = a.clone();
            if !is_portal && !op.starts_with("tmdb_") {
                a["category"] = b["category"].clone();
            }
            return a == *b;
        }
        let id = |v: &Value| js_string(Some(&v["id"].to_string()));
        id(a) == id(b) && a["series"] == b["series"] && a["download"] == b["download"]
    }

    impl ProviderDoor for Recorded {
        async fn ask_provider(&self, op: Op, args: Value) -> Answer {
            let op = op.as_str().to_string();
            if self.slow {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            self.asked.lock().unwrap().push((op.clone(), args.clone()));
            let found = self
                .answers
                .iter()
                .find(|(o, a, _)| *o == op && same(&op, a, &args, self.is_portal));
            let Some((_, _, answer)) = found else {
                self.strange.lock().unwrap().push(format!("{op} {args}"));
                return Answer::Failed(None);
            };
            if op == "tmdb_season" {
                // Node keeps what TMDB said (providerDoor.ts).
                let text = answer["ok"].as_str().unwrap();
                let stored = if text == "null" {
                    r#"{"_none":true}"#
                } else {
                    text
                };
                let key = format!("tmdb_tv_season_{}_{}", args["tmdbId"], args["season"]);
                let conn = crate::db::for_tests(&self.path);
                conn.execute(
                    "INSERT OR REPLACE INTO xtream_cache (key, value) VALUES (?1, ?2)",
                    [&key, stored],
                )
                .unwrap();
            }
            match answer {
                Value::String(down) if down == "down" => Answer::Down,
                answer => match answer["ok"].as_str() {
                    Some(text) => Answer::Ok(Given {
                        json: text.into(),
                        slot: Some(self.slot),
                    }),
                    None => Answer::Failed(None),
                },
            }
        }
    }

    #[derive(Clone, Default)]
    struct Told(Arc<Mutex<Vec<Value>>>);

    impl PortalCalls for Told {
        async fn ask_node(
            &self,
            path: &'static str,
            message: Value,
            _limit: Duration,
        ) -> Result<Value, String> {
            assert_eq!(path, "/__front/title-gone");
            self.0.lock().unwrap().push(message);
            Ok(json!({ "ok": true }))
        }
    }

    /// Seals opened and signatures blanked, as the recording has them: neither is ever the same.
    fn plain(text: &str, secret: &Secret) -> String {
        let seal = Regex::new(r"sealed:[A-Za-z0-9+/=]+").unwrap();
        let text = seal.replace_all(text, |c: &regex::Captures| {
            format!("SEALED {}", unseal(&c[0], secret).unwrap())
        });
        let signature = Regex::new(r"&s=[A-Za-z0-9_-]{22}").unwrap();
        signature.replace_all(&text, "&s=SIGNED").into_owned()
    }

    fn ctx(step: &Value, secret: &Secret, is_portal: bool) -> Ctx {
        Ctx {
            origin: step["origin"].as_str().unwrap().into(),
            secret: secret.clone(),
            image_cache: true,
            title_words: None,
            is_portal,
        }
    }

    fn database(folder: &Path, tables: &[&Value]) -> PathBuf {
        let _ = std::fs::remove_dir_all(folder);
        std::fs::create_dir_all(folder).unwrap();
        let path = folder.join("database.db");
        let conn = crate::db::for_tests(&path);
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        for tables in tables {
            let mut tables = (*tables).clone();
            // The recording calls xtream_cache's `key` a name, for the secrets scan's sake.
            for row in tables
                .get_mut("xtream_cache")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                let row = row.as_object_mut().unwrap();
                let key = row.remove("name").unwrap();
                row.insert("key".into(), key);
            }
            fill(&conn, &tables);
        }
        path
    }

    fn recorded(kind: &str) -> Value {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join(format!("title-open-{kind}.json"))).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Every step of a recording, in order: the answers, what was asked of the provider, the
    /// titles that are gone and the answers that are kept.
    /// Every mismatch is told together at the end.
    async fn replay(kind: &str, at_least: usize) {
        let data = recorded(kind);
        let secret = Secret::from_value("the secret of this replay");
        let is_portal = data["isPortal"].as_bool().unwrap();
        let (mut answered, mut left) = (0, 0);
        let mut wrong: Vec<String> = Vec::new();
        for (i, scenario) in data["scenarios"].as_array().unwrap().iter().enumerate() {
            let folder = crate::db::test_folder()
                .join(format!("pc-title-open-{kind}-{i}-{}", std::process::id()));
            let own = &scenario["tables"];
            let path = database(&folder, &[&data["tables"], own]);
            let catalog = Arc::new(Catalog::new(path.clone()));
            let mut titles = Titles::new(path.clone(), catalog.clone());
            for step in scenario["steps"].as_array().unwrap() {
                let url = step["url"].as_str().unwrap();
                let label = format!("{kind}: {}: {url}", scenario["name"].as_str().unwrap());
                if step["restart"] == true {
                    titles = Titles::new(path.clone(), catalog.clone());
                }
                if let Some(sql) = step["sql"].as_str() {
                    crate::db::for_tests(&path).execute_batch(sql).unwrap();
                }
                let answers = step["asked"].as_array().unwrap().iter();
                let door = Arc::new(Recorded {
                    answers: answers
                        .map(|a| (a[0].as_str().unwrap().into(), a[1].clone(), a[2].clone()))
                        .collect(),
                    asked: Mutex::default(),
                    path: path.clone(),
                    slow: false,
                    is_portal,
                    slot: scenario["slot"].as_i64().unwrap(),
                    strange: Mutex::default(),
                });
                let node = Told::default();
                let (route, query) = url.split_once('?').unwrap();
                let got = match Asked::read(route, Some(query)) {
                    None => Err("shape"),
                    Some(asked) => {
                        let ctx = ctx(step, &secret, is_portal);
                        titles.answer(asked, ctx, door.clone(), node.clone()).await
                    }
                };
                let asked = std::mem::take(&mut *door.asked.lock().unwrap());
                if asked.len() > door.answers.len() {
                    wrong.push(format!("{label}: asked too often, {asked:?}"));
                }
                for question in door.strange.lock().unwrap().iter() {
                    wrong.push(format!("{label}: Node did not ask {question}"));
                }
                if let Some(reason) = step["node"].as_str() {
                    match got.err() {
                        Some(why) if why == reason => {}
                        why => wrong.push(format!("{label}: left for {why:?}, not {reason}")),
                    }
                    left += 1;
                    // Node goes on from here: its rows are in the next step's `sql`.
                    continue;
                }
                let got = match got {
                    Ok(got) => got,
                    Err(reason) => {
                        wrong.push(format!("{label}: left to Node, {reason}"));
                        continue;
                    }
                };
                answered += 1;
                let want = step["body"].as_str().unwrap();
                let json = plain(&got.json, &secret);
                if json != want {
                    wrong.push(format!("{label}: {}", difference(&json, want)));
                }
                if step["status"] != got.status.as_u16() {
                    wrong.push(format!("{label}: status {}", got.status));
                }

                // Told beside the answer.
                let mut gone = Vec::new();
                for _ in 0..100 {
                    gone = node.0.lock().unwrap().clone();
                    gone.sort_by_key(|g| g["id"].to_string());
                    if json!(gone) == step["gone"] {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                if json!(gone) != step["gone"] {
                    wrong.push(format!("{label}: gone {gone:?}, Node {}", step["gone"]));
                }
                let kept = kept(&path, &secret);
                if kept != step["kept"] {
                    wrong.push(format!("{label}: kept {kept}, Node {}", step["kept"]));
                }
            }
            drop(titles);
            catalog.close();
            let _ = std::fs::remove_dir_all(&folder);
        }
        assert!(
            wrong.is_empty(),
            "{} wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
        assert!(answered >= at_least, "{answered} answered, {left} left");
    }

    /// The kept answers that still count, by key, with a digest of each.
    fn kept(path: &Path, secret: &Secret) -> Value {
        let conn = crate::db::for_tests(path);
        let mut statement = conn
            .prepare("SELECT cacheKey, response, expiresAt FROM content_cache WHERE cacheKey LIKE '%-detail-v2:%' ORDER BY cacheKey")
            .unwrap();
        let rows = statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|row| -> (String, String, String) { row.unwrap() });
        let now = now_ms();
        let kept: serde_json::Map<String, Value> = rows
            .filter(|(_, _, until)| parse_sequelize_date(until).unwrap() > now)
            .map(|(key, response, _)| {
                let digest = crate::md5::hex(plain(&response, secret).as_bytes());
                (key, Value::from(digest))
            })
            .collect();
        kept.into()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn answers_match_nodes_routes_for_a_portal() {
        replay("stalker", 208).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn answers_match_nodes_routes_for_xtream() {
        replay("xtream", 52).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn answers_match_nodes_routes_for_a_playlist() {
        replay("m3u", 20).await;
    }

    /// The first scenario's first step of a recording, ready to be asked.
    fn first_step(name: &str, slot: i64) -> (Arc<Titles>, Arc<Recorded>, Value, PathBuf) {
        let data = recorded("stalker");
        let scenario = &data["scenarios"][0];
        let step = scenario["steps"][0].clone();
        let folder =
            crate::db::test_folder().join(format!("pc-title-open-{name}-{}", std::process::id()));
        let path = database(&folder, &[&data["tables"], &scenario["tables"]]);
        let titles = Titles::new(path.clone(), Arc::new(Catalog::new(path.clone())));
        let door = Arc::new(Recorded {
            answers: step["asked"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| (a[0].as_str().unwrap().into(), a[1].clone(), a[2].clone()))
                .collect(),
            asked: Mutex::default(),
            path,
            slow: true,
            is_portal: true,
            slot,
            strange: Mutex::default(),
        });
        (titles, door, step, folder)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn equal_requests_at_the_same_moment_are_one_question() {
        let (titles, door, step, folder) = first_step("shared", 0);
        let secret = Secret::from_value("the secret of this test");
        let (route, query) = step["url"].as_str().unwrap().split_once('?').unwrap();
        let one = || {
            let asked = Asked::read(route, Some(query)).unwrap();
            titles.answer(
                asked,
                ctx(&step, &secret, true),
                door.clone(),
                Told::default(),
            )
        };
        let (a, b, c) = tokio::join!(one(), one(), one());
        for got in [a, b, c] {
            let json = plain(&got.unwrap().json, &secret);
            assert_eq!(json, step["body"].as_str().unwrap());
        }
        assert_eq!(door.asked.lock().unwrap().len(), door.answers.len());
        assert!(titles.asking.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_the_portal_gave_is_kept_when_the_app_hangs_up() {
        let (titles, door, step, folder) = first_step("left", 0);
        let secret = Secret::from_value("the secret of this test");
        let (route, query) = step["url"].as_str().unwrap().split_once('?').unwrap();
        let asked = Asked::read(route, Some(query)).unwrap();
        let answer = titles.answer(
            asked,
            ctx(&step, &secret, true),
            door.clone(),
            Told::default(),
        );
        // The app is gone before the portal answers.
        let early = tokio::time::timeout(Duration::from_millis(20), answer).await;
        assert!(early.is_err());
        for _ in 0..100 {
            if kept(&door.path, &secret) == step["kept"] {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(kept(&door.path, &secret), step["kept"]);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_of_another_profiles_provider_is_not_kept() {
        let (titles, door, step, folder) = first_step("switched", 1);
        let secret = Secret::from_value("the secret of this test");
        let (route, query) = step["url"].as_str().unwrap().split_once('?').unwrap();
        let asked = Asked::read(route, Some(query)).unwrap();
        let node = Told::default();
        let got = titles
            .answer(asked, ctx(&step, &secret, true), door.clone(), node.clone())
            .await;
        assert_eq!(got.unwrap().status, StatusCode::OK);
        assert_eq!(kept(&door.path, &secret), json!({}));
        // An empty answer of it says nothing about the title either.
        let answers = door.answers.iter().map(|(op, args, _)| {
            let empty = json!({ "ok": r#"{"js":{"total_items":0,"data":[]}}"# });
            (op.clone(), args.clone(), empty)
        });
        let mut answers: Vec<(String, Value, Value)> = answers.collect();
        let mut everywhere = answers[0].clone();
        everywhere.1["category"] = json!("*");
        answers.push(everywhere);
        for (slot, told) in [(1, 0), (0, 1)] {
            let empty = Arc::new(Recorded {
                answers: answers.clone(),
                asked: Mutex::default(),
                path: door.path.clone(),
                slow: false,
                is_portal: true,
                slot,
                strange: Mutex::default(),
            });
            let asked = Asked::read(route, Some(query)).unwrap();
            let got = titles.answer(asked, ctx(&step, &secret, true), empty, node.clone());
            assert_eq!(got.await.unwrap().status, StatusCode::OK);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(node.0.lock().unwrap().len(), told, "slot {slot}");
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_that_is_no_list_is_a_failed_one() {
        let (titles, door, step, folder) = first_step("no-list", 0);
        let secret = Secret::from_value("the secret of this test");
        let (route, query) = step["url"].as_str().unwrap().split_once('?').unwrap();
        // The answer, and the `total_items` it gets; "" for a failed one, None: left to Node.
        for (answer, want) in [
            (r#"{"js":{"total_items":1,"data":false}}"#, Some("")),
            (r#"{"js":{"total_items":1,"data":[null]}}"#, Some("")),
            (r#"{"js":{"total_items":1,"data":[7]}}"#, None),
            (r#"{"js":{"total_items":"0x10","data":[{"id":"1"}]}}"#, None),
            (
                r#"{"js":{"total_items":{},"data":[{"id":"1"}]}}"#,
                Some("null"),
            ),
            (
                r#"{"js":{"total_items":"Infinity","data":[{"id":"1"}]}}"#,
                Some("null"),
            ),
            (
                r#"{"js":{"total_items":"many","data":[{"id":"1"}]}}"#,
                Some("null"),
            ),
            (
                r#"{"js":{"total_items":"1e3","data":[{"id":"1"}]}}"#,
                Some("1000"),
            ),
            (
                r#"{"js":{"total_items":[5],"data":[{"id":"1"}]}}"#,
                Some("5"),
            ),
        ] {
            let answers = door
                .answers
                .iter()
                .map(|(op, args, _)| (op.clone(), args.clone(), json!({ "ok": answer })));
            let odd = Arc::new(Recorded {
                answers: answers.collect(),
                asked: Mutex::default(),
                path: door.path.clone(),
                slow: false,
                is_portal: true,
                slot: 0,
                strange: Mutex::default(),
            });
            let node = Told::default();
            let asked = Asked::read(route, Some(query)).unwrap();
            let got = titles.answer(asked, ctx(&step, &secret, true), odd, node.clone());
            let got = got.await;
            assert!(node.0.lock().unwrap().is_empty(), "nothing is gone");
            match want {
                None => assert!(got.is_err(), "{answer}"),
                Some("") => {
                    let status = got.unwrap().status;
                    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
                }
                Some(total) => {
                    let got = got.unwrap();
                    assert_eq!(got.status, StatusCode::OK, "{answer}");
                    let total = format!(r#""total_items":{total},"#);
                    assert!(got.json.contains(&total), "{answer}: {}", got.json);
                    // A kept page would answer the next one.
                    let conn = crate::db::for_tests(&door.path);
                    conn.execute("DELETE FROM content_cache", []).unwrap();
                }
            }
            assert_eq!(kept(&door.path, &secret), json!({}), "{answer}");
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_episode_is_not_asked_of_another_shows_part() {
        let (titles, door, step, folder) = first_step("part", 0);
        let other = Source {
            part: "10".into(),
            season: "1".into(),
        };
        let list = objects(r#"[{"id":"1"}]"#).unwrap();
        titles.memory().episodes(&list, &other);
        let secret = Secret::from_value("the secret of this test");
        let query = "movieId=5&seasonId=m:1:20.1~21.1&episodeId=1";
        let asked = Asked::read("/api/v2/series", Some(query)).unwrap();
        let answer = titles.answer(
            asked,
            ctx(&step, &secret, true),
            door.clone(),
            Told::default(),
        );
        let _ = answer.await;
        let asked = door.asked.lock().unwrap();
        let parts: Vec<&str> = asked
            .iter()
            .filter_map(|(_, args)| args["movieId"].as_str())
            .collect();
        assert_eq!(parts.first(), Some(&"20"), "{parts:?}");
        assert!(!parts.contains(&"10"), "{parts:?}");
        drop(asked);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn node_is_told_the_number_of_a_season_it_did_not_list() {
        let path = crate::db::test_folder().join("pc-title-open-none/database.db");
        let titles = Titles::new(path.clone(), Arc::new(Catalog::new(path)));
        let list = r#"[{"id":"5600","name":"Season 4"},{"id":"7","name":"Specials"}]"#;
        titles.memory().seasons(&objects(list).unwrap());
        let query = "movieId=5&seasonId=5600&seasonNumber=0";
        let asked = |q: &str| Asked::read("/api/v2/series", Some(q)).unwrap();
        assert_eq!(
            titles.for_node(&asked(query), query).as_deref(),
            Some("movieId=5&seasonId=5600&seasonNumber=4")
        );
        for query in [
            "movieId=5&seasonId=7",
            "movieId=5",
            "movieId=5&seasonId=5600&seasonNumber=2",
        ] {
            assert_eq!(titles.for_node(&asked(query), query), None, "{query}");
        }
    }
}
