//! Admin › Content manager: which guide a channel shows (`/api/admin/channel-guides`, only here; guide_choice.rs has
//! the rules), and the rest as src/routes/contentmanager/genres.ts and items.ts answer it: the categories of a
//! list (GET /api/admin/genres), the titles of a category (GET /api/admin/items), a new own category, a new order,
//! a rename, hiding and move, a reset (rust/tests/cases/admin-content.json is recorded from Node; its `differs`
//! says where this does otherwise and why, its `left` where Node's answer is not given here).
//!
//! The rows are override_store.rs's. What is stored here and how:
//! - One transaction per change, a writer's from its start: it reads whether the caller still is an admin
//!   (admin.rs `must_be_admin`), checks what was sent and stores all of it or none. A new order is all of its rows
//!   in one transaction, 20,000 at most; Node stored row by row and failed half-way.
//! - A change names what it changes: a rename keeps the place in the list, a new order keeps names, hiding and
//!   moves, a move keeps the place. Reading is done in the same step, so a page never sees half a change.
//! - Every change that is stored is followed by `After::Overrides` (apps must not keep their lists: the catalog
//!   version moves) and an `After::Event` that names the thing, not its value.
//! - A request this cannot answer as Node does, because of a stored value Node would print otherwise, is `None`.
//!
//! Differences from Node, on purpose (all of them where Node fails with a 500 or stores what no page can show):
//! no body, or a body of the wrong kind, is a 400; names are 200 letters at most, ids 100; a place in a list is
//! a whole number; `hidden` is true or false; two new categories made in one millisecond get two ids (the next
//! free number) where Node's second fails; a request is refused as a whole before anything is stored.

use crate::admin::{Admin, After, Refused, Said, must_be_admin, part};
use crate::api::object;
use crate::catalog_groups::truthy;
use crate::guide::{Current, Guides};
use crate::guide_choice::{Choices, mark_due, row_prefix};
use crate::list_store;
use crate::override_store::{
    ContentRow, GenreKind, GenreRow, ID_MAX, NAME_MAX, NewGenre, NewItem, ORDER_MAX, choose_guide,
    content_key, content_rows, count_moved_into, drop_genres, drop_item, genre_key, genre_row_of,
    genre_rows, has_genre, hold_genre, holds, insert_genre, json_of, moved_into, name_genre,
    own_guide, place_genre, place_item, place_of, profile, release_titles, reset_order,
    title_genre, units, upsert_item,
};
use crate::security::Event;
use crate::settings::js_trim;
use hyper::Method;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

/// The kind of the security event of every change here.
const CHANGED: &str = "content_changed";
const LONG_NAME: &str = "Names are 200 letters at most";
const LONG_ID: &str = "Ids are 100 letters at most";
const BAD_ORDER: &str = "Invalid order";
const BAD_BODY: &str = "Invalid request body";
const BAD_NAME: &str = "Invalid name";
const BAD_CATEGORY: &str = "Invalid category";
const NO_CHANNEL: &str = "No such channel in this profile";
/// Channels one search gives.
const FOUND_MAX: usize = 50;
/// Programmes shown of a guide: the one that runs and the next.
const SHOWN_PROGRAMMES: usize = 2;
const BAD_HIDDEN: &str = "hidden must be true or false";
/// `Number.isSafeInteger`.
const SAFE: i64 = (1 << 53) - 1;

/// What the server around it knows.
pub struct Ctx<'a> {
    /// The time now, each time it is asked.
    pub now: &'a dyn Fn() -> u64,
    /// The TV guide held for the apps.
    pub guides: &'a Guides,
}

/// How many titles each provider category has of each type (discoverIndex.ts titlesPerCategory), for the
/// categories page.
#[derive(Default)]
pub struct Counts {
    by_key: HashMap<String, i64>,
}

impl Counts {
    /// From the database, as the index counts them.
    pub fn read(c: &Connection) -> rusqlite::Result<Counts> {
        let mut statement = c.prepare_cached(
            "SELECT type, portalCategoryId, COUNT(*) FROM content_meta \
             WHERE groupKey IS NOT NULL AND portalCategoryId IS NOT NULL AND portalCategoryId NOT IN ('', 'local') \
             GROUP BY type, portalCategoryId",
        )?;
        let rows = statement.query_map([], |r| {
            Ok((
                r.get::<_, Sql>(0)?,
                r.get::<_, Sql>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut by_key = HashMap::new();
        for row in rows {
            if let (Sql::Text(kind), Sql::Text(category), n) = row? {
                by_key.insert(format!("{kind}:{category}"), n);
            }
        }
        Ok(Counts { by_key })
    }

    /// Titles of this type ("movie" or "series") in the category.
    pub fn of(&self, kind: &str, category: &str) -> i64 {
        self.by_key
            .get(&format!("{kind}:{category}"))
            .copied()
            .unwrap_or(0)
    }
}

// ---- what is asked ----

/// A category changed: what it holds, or its name and hiding (an own category: its title).
#[derive(Debug, PartialEq)]
pub enum CategoryChange {
    /// "movie", "series" or "both"; None: back to what its titles say.
    Holds(Option<String>),
    Edit {
        display_name: Option<String>,
        hidden: bool,
        virtual_title: Option<String>,
    },
}

/// A title's name, hiding and move.
#[derive(Debug, PartialEq)]
pub struct ItemChange {
    pub display_name: Option<String>,
    pub hidden: bool,
    pub target_category_id: Option<String>,
    pub original_category_id: Option<String>,
}

/// Which guide a channel is to show.
#[derive(Debug, PartialEq)]
pub enum GuideChange {
    Own,
    Without,
    /// That of this channel.
    Of(String),
}

/// What a new order is for.
pub enum Target<'a> {
    /// The categories of a list, of the active profile.
    Categories(GenreKind),
    /// The titles of a category.
    Items(GenreKind, &'a str),
}

/// One request. `Refuse`: it cannot be understood; the caller is told once it is known to be an admin.
pub enum Asked {
    Categories(GenreKind),
    Items(GenreKind, Option<String>),
    NewCategory(GenreKind, String),
    OrderCategories(GenreKind, Vec<(String, i64)>),
    ChangeCategory(GenreKind, String, CategoryChange),
    ResetOrder(GenreKind),
    ResetCategory(GenreKind, String),
    ChangeItem(GenreKind, String, ItemChange),
    OrderItems(GenreKind, String, Vec<(String, i64)>),
    ResetItem(GenreKind, String),
    /// The profile's channels with these words in their name.
    FindChannels(String),
    Guide(String),
    ChooseGuide(String, GuideChange),
    Refuse(Refused),
}

/// Text or nothing: absent and null are nothing.
fn text_in(v: Option<&Value>, what: &str) -> Result<Option<String>, Refused> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(Refused::bad(what)),
    }
}

/// A category's id as text. Some providers' lists have it as a number, and the app sends back what a list says.
fn id_in(v: Option<&Value>) -> Result<Option<String>, Refused> {
    match v.filter(|v| v.is_number()).and_then(whole) {
        Some(number) => Ok(Some(number.to_string())),
        None => text_in(v, BAD_CATEGORY),
    }
}

/// `x ?? false`, for a truth. The lists say 0 or 1 once there is a row, and the app sends back what a list says.
fn flag_in(v: Option<&Value>) -> Result<bool, Refused> {
    match v {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(v) => match whole(v) {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => Err(Refused::bad(BAD_HIDDEN)),
        },
    }
}

/// A whole number JavaScript can hold exactly.
fn whole(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return (-SAFE..=SAFE).contains(&n).then_some(n);
    }
    let f = v.as_f64()?;
    (f.fract() == 0.0 && f.abs() <= SAFE as f64).then_some(f as i64)
}

fn order_in(body: &Value) -> Result<Vec<(String, i64)>, Refused> {
    let Some(map) = body.as_object() else {
        return Err(Refused::bad(BAD_BODY));
    };
    let list = map.get("order").and_then(Value::as_array);
    let list = list.ok_or_else(|| Refused::bad(BAD_ORDER))?;
    let mut out = Vec::with_capacity(list.len());
    for entry in list {
        let id = entry.get("id").and_then(Value::as_str);
        let place = entry.get("sort_order").and_then(whole);
        let (Some(id), Some(place)) = (id, place) else {
            return Err(Refused::bad(BAD_ORDER));
        };
        out.push((id.to_string(), place));
    }
    Ok(out)
}

impl CategoryChange {
    fn read(kind: GenreKind, body: &Value) -> Result<CategoryChange, Refused> {
        let empty = Map::new();
        let map = match body {
            Value::Object(map) => map,
            Value::Null => &empty,
            _ => return Err(Refused::bad(BAD_BODY)),
        };
        if let Some(holds) = map.get("holds") {
            if kind == GenreKind::Channel {
                return Err(Refused::bad("Channel groups have no type"));
            }
            return match holds {
                Value::Null => Ok(CategoryChange::Holds(None)),
                Value::String(h) if h == "auto" => Ok(CategoryChange::Holds(None)),
                Value::String(h) if matches!(h.as_str(), "movie" | "series" | "both") => {
                    Ok(CategoryChange::Holds(Some(h.clone())))
                }
                _ => Err(Refused::bad("holds: movie, series, both or auto")),
            };
        }
        Ok(CategoryChange::Edit {
            display_name: text_in(map.get("display_name"), BAD_NAME)?,
            hidden: flag_in(map.get("hidden"))?,
            virtual_title: text_in(map.get("virtual_title"), BAD_NAME)?,
        })
    }
}

impl ItemChange {
    fn read(body: &Value) -> Result<ItemChange, Refused> {
        let Some(map) = body.as_object() else {
            return Err(Refused::bad(BAD_BODY));
        };
        Ok(ItemChange {
            display_name: text_in(map.get("display_name"), BAD_NAME)?,
            hidden: flag_in(map.get("hidden"))?,
            target_category_id: id_in(map.get("target_category_id"))?,
            original_category_id: id_in(map.get("original_category_id"))?,
        })
    }
}

impl GuideChange {
    fn read(body: &Value) -> Result<GuideChange, Refused> {
        let channel = body.get("channel").and_then(Value::as_str);
        match (body.get("guide").and_then(Value::as_str), channel) {
            (Some("own"), _) => Ok(GuideChange::Own),
            (Some("none"), _) => Ok(GuideChange::Without),
            (Some("channel"), Some(id)) if !id.is_empty() => Ok(GuideChange::Of(id.to_string())),
            (Some("channel"), _) => Err(Refused::bad("Choose a channel")),
            _ => Err(Refused::bad("guide: own, none or channel")),
        }
    }
}

/// The value of the one query field of that name. Err: it was sent twice, which hapi reads as a list.
fn field(query: Option<&str>, name: &str) -> Result<Option<String>, ()> {
    let mut found = None;
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
        if key == name {
            if found.is_some() {
                return Err(());
            }
            found = Some(value.into_owned());
        }
    }
    Ok(found)
}

fn query_kind(query: Option<&str>) -> Result<GenreKind, Refused> {
    let kind = field(query, "type").ok().flatten();
    kind.and_then(|k| GenreKind::read(&k))
        .ok_or_else(|| Refused::bad("Invalid type"))
}

impl Asked {
    /// A route of the area `content` (admin.rs): its method, path, query (after the `?`) and JSON body, `Null`
    /// when it has none.
    pub fn read(method: &Method, path: &str, query: Option<&str>, body: &Value) -> Asked {
        Asked::understood(method, path, query, body).unwrap_or_else(Asked::Refuse)
    }

    fn understood(
        method: &Method,
        path: &str,
        query: Option<&str>,
        body: &Value,
    ) -> Result<Asked, Refused> {
        let area = part(path, 2).unwrap_or_default();
        let depth = path.trim_start_matches('/').split('/').count();
        let at = |n: usize| part(path, n).ok_or_else(|| Refused::bad("Invalid path"));
        let kind_at = |n: usize| {
            let text = at(n)?;
            GenreKind::read(&text).ok_or_else(|| Refused::bad("Invalid type"))
        };
        match (method.as_str(), area.as_str(), depth) {
            ("GET", "genres", 3) => Ok(Asked::Categories(query_kind(query)?)),
            ("POST", "genres", 4) => {
                let kind = at(3).ok().and_then(|t| GenreKind::read(&t));
                let kind = kind.filter(GenreKind::is_vod).ok_or_else(|| {
                    Refused::bad("Virtual categories only supported for movie and series")
                })?;
                let Some(map) = body.as_object() else {
                    return Err(Refused::bad(BAD_BODY));
                };
                let title = map.get("title").and_then(Value::as_str).map(js_trim);
                let title = title.filter(|t| !t.is_empty());
                let title = title.ok_or_else(|| Refused::bad("Title required"))?;
                Ok(Asked::NewCategory(kind, title.to_string()))
            }
            ("PUT", "genres", 5) => {
                let kind = kind_at(3)?;
                let id = at(4)?;
                if id == "reorder" {
                    Ok(Asked::OrderCategories(kind, order_in(body)?))
                } else {
                    let change = CategoryChange::read(kind, body)?;
                    Ok(Asked::ChangeCategory(kind, id, change))
                }
            }
            ("DELETE", "genres", 5) => {
                let kind = kind_at(3)?;
                let id = at(4)?;
                if id == "order" {
                    Ok(Asked::ResetOrder(kind))
                } else {
                    Ok(Asked::ResetCategory(kind, id))
                }
            }
            ("GET", "items", 3) => {
                let kind = query_kind(query)?;
                let category = field(query, "category_id")
                    .map_err(|()| Refused::bad(BAD_CATEGORY))?
                    .filter(|c| !c.is_empty());
                Ok(Asked::Items(kind, category))
            }
            ("PUT", "items", 6) if at(5)? == "reorder" => {
                let kind = kind_at(3)?;
                Ok(Asked::OrderItems(kind, at(4)?, order_in(body)?))
            }
            ("PUT", "items", 5) => {
                let kind = kind_at(3)?;
                Ok(Asked::ChangeItem(kind, at(4)?, ItemChange::read(body)?))
            }
            ("DELETE", "items", 5) => Ok(Asked::ResetItem(kind_at(3)?, at(4)?)),
            ("GET", "channel-guides", 3) => {
                let words = field(query, "search").map_err(|()| Refused::bad("Invalid search"))?;
                Ok(Asked::FindChannels(words.unwrap_or_default()))
            }
            ("GET", "channel-guides", 4) => Ok(Asked::Guide(at(3)?)),
            ("PUT", "channel-guides", 4) => {
                Ok(Asked::ChooseGuide(at(3)?, GuideChange::read(body)?))
            }
            _ => Err(Refused::bad("Unknown request")),
        }
    }
}

// ---- reading ----

/// Why a question has no answer: not Node's to be given here (`Left`), or the database failed.
enum Stop {
    Left,
    Refuse(Refused),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for Stop {
    /// A stored value of a kind Node reads otherwise is Node's to answer.
    fn from(error: rusqlite::Error) -> Stop {
        match error {
            rusqlite::Error::FromSqlConversionFailure(..) => Stop::Left,
            other => Stop::Db(other),
        }
    }
}

fn settled(done: Result<String, Stop>) -> Result<Option<String>, Refused> {
    match done {
        Ok(json) => Ok(Some(json)),
        Err(Stop::Left) => Ok(None),
        Err(Stop::Refuse(refused)) => Err(refused),
        Err(Stop::Db(error)) => Err(Refused::from(error)),
    }
}

/// The stored value as it is shown: null stays `none`.
fn shown(v: &Sql, none: Value) -> Result<Value, Stop> {
    match json_of(v).ok_or(Stop::Left)? {
        Value::Null => Ok(none),
        value => Ok(value),
    }
}

/// JavaScript's `String(value)` of a value of a stored list; Left for what is no plain text or whole number.
fn js_text(v: Option<&Value>) -> Result<String, Stop> {
    match v {
        None => Ok("undefined".into()),
        Some(Value::Null) => Ok("null".into()),
        Some(Value::Bool(b)) => Ok(b.to_string()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(number @ Value::Number(_)) => Ok(whole(number).ok_or(Stop::Left)?.to_string()),
        Some(_) => Err(Stop::Left),
    }
}

/// Text, nothing (a missing key or null), or a whole number, passed on as it is; Left for the rest.
fn passed(v: Option<&Value>) -> Result<Option<Value>, Stop> {
    match v {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(Value::Null)),
        Some(Value::String(s)) => Ok(Some(Value::String(s.clone()))),
        Some(number @ Value::Number(_)) if number.is_i64() && whole(number).is_some() => {
            Ok(Some(number.clone()))
        }
        Some(_) => Err(Stop::Left),
    }
}

/// How many entries a stored list has, as `cached?.length ?? 0` counts: an array its items, a text its
/// letters, anything else none.
fn length_of(json: &str) -> i64 {
    let json = json.trim_start();
    let n = match json.as_bytes().first() {
        Some(b'[') => serde_json::from_str::<Vec<serde::de::IgnoredAny>>(json).map(|l| l.len()),
        Some(b'"') => serde_json::from_str::<String>(json).map(|s| units(&s)),
        _ => Ok(0),
    };
    i64::try_from(n.unwrap_or(0)).unwrap_or(i64::MAX)
}

/// The cache key of a provider category's list.
fn list_key(kind: GenreKind, category: &str) -> String {
    if kind == GenreKind::Movie {
        format!("vod_streams_{category}")
    } else {
        format!("series_list_{category}")
    }
}

/// shared.ts getItemCount.
fn item_count(c: &Connection, kind: GenreKind, id: &str) -> Result<i64, Stop> {
    if id.starts_with("vcat_") {
        return Ok(count_moved_into(c, kind, id)?);
    }
    if kind == GenreKind::Channel {
        let n = c.query_row(
            "SELECT COUNT(*) FROM channels WHERE typeof(tv_genre_id) = 'text' AND tv_genre_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        return Ok(n);
    }
    let held = list_store::read_at(c, &list_key(kind, id), 0)?;
    Ok(held.map_or(0, |h| length_of(&h.json)))
}

/// The categories of a list: the provider's, renamed, hidden and ordered as the admin said for this profile,
/// then the admin's own. None: not answered here.
pub fn categories(
    c: &Connection,
    kind: GenreKind,
    profile: Option<i64>,
    counts: &Counts,
) -> rusqlite::Result<Option<String>> {
    match listed(c, kind, profile, counts) {
        Ok(json) => Ok(Some(json)),
        Err(Stop::Db(error)) => Err(error),
        Err(_) => Ok(None),
    }
}

/// An own category: its id, title, place and whether it is the profile's own.
struct OwnCategory {
    id: String,
    title: Value,
    place: Sql,
    is_own: bool,
}

fn listed(
    c: &Connection,
    kind: GenreKind,
    profile: Option<i64>,
    counts: &Counts,
) -> Result<String, Stop> {
    let genres = list_store::genres(c, kind.name(), profile)?;
    let rows = genre_rows(c)?;
    let by_key: HashMap<&str, &GenreRow> = rows.iter().map(|r| (r.key.as_str(), r)).collect();
    let own_prefix = profile.map(|p| format!("p{p}:"));
    let is_vod = kind.is_vod();
    let holding = if is_vod {
        holds(c, profile)?.ok_or(Stop::Left)?
    } else {
        HashMap::new()
    };

    let mut list: Vec<(Option<i64>, String)> = Vec::new();
    for g in &genres {
        let key = format!("{}_{}", kind.name(), g.id);
        let own = own_prefix
            .as_ref()
            .and_then(|p| by_key.get(format!("{p}{key}").as_str()));
        let ov = own.or_else(|| by_key.get(key.as_str())).copied();
        let title = match &g.title {
            Value::Null | Value::String(_) => g.title.clone(),
            _ => return Err(Stop::Left),
        };
        let (name, hidden, place) = match ov {
            Some(o) => (
                shown(&o.display_name, Value::Null)?,
                shown(&o.hidden, false.into())?,
                place_of(&o.sort_order).ok_or(Stop::Left)?,
            ),
            None => (Value::Null, false.into(), None),
        };
        let mut fields = vec![
            ("id", Some(Value::String(g.id.clone()))),
            ("title", Some(title)),
            ("display_name", Some(name)),
            ("hidden", Some(hidden)),
            ("sort_order", Some(place.map_or(Value::Null, Value::from))),
            ("count", Some(item_count(c, kind, &g.id)?.into())),
        ];
        if is_vod && g.id != "*" {
            let held = holding.get(&g.id);
            let listed = held.is_none_or(|h| h == "both" || h == kind.name());
            let titles = format!(
                "{{\"movie\":{},\"series\":{}}}",
                counts.of("movie", &g.id),
                counts.of("series", &g.id)
            );
            fields.push((
                "holds",
                Some(held.map_or(Value::Null, |h| h.clone().into())),
            ));
            fields.push((
                "titles",
                Some(serde_json::from_str(&titles).map_err(|_| Stop::Left)?),
            ));
            fields.push(("listed", Some(listed.into())));
        }
        list.push((place, object(&fields)));
    }

    // The admin's own categories (overrides.ts loadVirtualGenres): the profile's, and older ones for every
    // profile where it has none of its own, in the order stored.
    let own_virtual = own_prefix.as_ref().map(|p| format!("{p}{}_", kind.name()));
    let old_virtual = format!("{}_", kind.name());
    let mut virtuals: Vec<OwnCategory> = Vec::new();
    for row in rows
        .iter()
        .filter(|r| matches!(r.is_virtual, Sql::Integer(1)))
    {
        let (id, is_own) = match own_virtual.as_deref().and_then(|p| row.key.strip_prefix(p)) {
            Some(id) => (id, true),
            None => match row.key.strip_prefix(old_virtual.as_str()) {
                Some(id) => (id, false),
                None => continue,
            },
        };
        let title = match json_of(&row.virtual_title).ok_or(Stop::Left)? {
            Value::Null => Value::String(row.key.clone()),
            title => title,
        };
        let made = OwnCategory {
            id: id.to_string(),
            title,
            place: row.sort_order.clone(),
            is_own,
        };
        match virtuals.iter_mut().find(|v| v.id == id) {
            Some(known) if known.is_own => {}
            Some(known) => *known = made,
            None => virtuals.push(made),
        }
    }
    for v in &virtuals {
        let place = place_of(&v.place).ok_or(Stop::Left)?;
        let fields = [
            ("id", Some(Value::String(v.id.clone()))),
            ("title", Some(v.title.clone())),
            ("display_name", Some(Value::Null)),
            ("hidden", Some(false.into())),
            ("sort_order", Some(place.map_or(Value::Null, Value::from))),
            ("count", Some(item_count(c, kind, &v.id)?.into())),
            ("virtual", Some(true.into())),
        ];
        list.push((place, object(&fields)));
    }

    // Stable: a place first, those without last.
    list.sort_by(|a, b| match (a.0, b.0) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    });
    let texts: Vec<String> = list.into_iter().map(|(_, text)| text).collect();
    Ok(format!("[{}]", texts.join(",")))
}

/// A title of a list as the page shows it.
struct Item {
    id: String,
    /// None: the key is left out, as JSON.stringify leaves out what is undefined.
    name: Option<Value>,
    original: Option<Value>,
    display_name: Value,
    hidden: Value,
    target: Value,
    place: Option<i64>,
    /// A channel that does not show its own guide: "channel", "gone" or "none".
    guide: Option<&'static str>,
}

impl Item {
    fn json(&self) -> String {
        object(&[
            ("id", Some(Value::String(self.id.clone()))),
            ("name", self.name.clone()),
            ("original_category_id", self.original.clone()),
            ("display_name", Some(self.display_name.clone())),
            ("hidden", Some(self.hidden.clone())),
            ("target_category_id", Some(self.target.clone())),
            (
                "sort_order",
                Some(self.place.map_or(Value::Null, Into::into)),
            ),
            ("guide", self.guide.map(Value::from)),
        ])
    }
}

/// The lists of the cache table, each read once.
struct Sources<'a> {
    c: &'a Connection,
    lists: HashMap<String, Vec<Value>>,
}

impl<'a> Sources<'a> {
    fn new(c: &'a Connection) -> Sources<'a> {
        Sources {
            c,
            lists: HashMap::new(),
        }
    }

    /// A list of the cache: none there, or one that is null or not JSON, is empty.
    fn list(&mut self, key: &str) -> Result<&Vec<Value>, Stop> {
        if !self.lists.contains_key(key) {
            let held = list_store::read_at(self.c, key, 0)?;
            let parsed = match held.map(|h| serde_json::from_str::<Value>(&h.json)) {
                None | Some(Err(_)) | Some(Ok(Value::Null)) => Vec::new(),
                Some(Ok(Value::Array(items))) => items,
                // `.find` or `.map` of what is no list fails in Node.
                Some(Ok(_)) => return Err(Stop::Left),
            };
            self.lists.insert(key.to_string(), parsed);
        }
        Ok(&self.lists[key])
    }

    /// A title moved into `target`, with its name from the list it came from.
    fn moved(&mut self, kind: GenreKind, ov: &ContentRow, target: &str) -> Result<Item, Stop> {
        let id = ov.key.replacen(&format!("{}_", kind.name()), "", 1);
        let name = match &ov.display_name {
            Sql::Null => {
                let from = match &ov.original {
                    Sql::Text(t) => t.clone(),
                    Sql::Null => "null".to_string(),
                    Sql::Integer(n) => n.to_string(),
                    _ => return Err(Stop::Left),
                };
                let id_field = if kind == GenreKind::Movie {
                    "stream_id"
                } else {
                    "series_id"
                };
                let found = self.find(&list_key(kind, &from), id_field, &id)?;
                found.unwrap_or_else(|| id.clone())
            }
            Sql::Text(t) => t.clone(),
            _ => return Err(Stop::Left),
        };
        Ok(Item {
            id,
            name: Some(Value::String(name)),
            original: Some(shown(&ov.original, Value::Null)?),
            display_name: shown(&ov.display_name, Value::Null)?,
            hidden: shown(&ov.hidden, false.into())?,
            target: Value::String(target.to_string()),
            place: place_of(&ov.sort_order).ok_or(Stop::Left)?,
            guide: None,
        })
    }

    /// The name of the first title of a list whose `field` is `id`; None: none, or it has no name.
    fn find(&mut self, key: &str, field: &str, id: &str) -> Result<Option<String>, Stop> {
        for item in self.list(key)? {
            let Some(map) = item.as_object() else {
                // `null.stream_id` fails in Node; another plain value has none.
                if item.is_null() {
                    return Err(Stop::Left);
                }
                if id == "undefined" {
                    return Ok(None);
                }
                continue;
            };
            if js_text(map.get(field))? != id {
                continue;
            }
            return match map.get("name") {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(name)) => Ok(Some(name.clone())),
                Some(_) => Err(Stop::Left),
            };
        }
        Ok(None)
    }
}

/// Stable: a place first, those without last.
fn by_place(items: &mut [Item]) {
    items.sort_by(|a, b| match (a.place, b.place) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    });
}

fn items_json(mut items: Vec<Item>) -> String {
    by_place(&mut items);
    let texts: Vec<String> = items.iter().map(Item::json).collect();
    format!("[{}]", texts.join(","))
}

/// A title of the provider's list, before the admin's say.
struct Raw {
    id: String,
    name: Option<Value>,
    original: Option<Value>,
}

/// The titles of a category (items.ts GET): the provider's, with the admin's overrides, and those moved into it.
/// None: not answered here.
pub fn items(
    c: &Connection,
    kind: GenreKind,
    category: Option<&str>,
) -> Result<Option<String>, Refused> {
    settled(listed_items(c, kind, category.filter(|c| !c.is_empty())))
}

fn listed_items(c: &Connection, kind: GenreKind, category: Option<&str>) -> Result<String, Stop> {
    let mut sources = Sources::new(c);
    if let Some(cat) = category.filter(|cat| cat.starts_with("vcat_")) {
        let mut items = Vec::new();
        for ov in moved_into(c, kind, cat)? {
            items.push(sources.moved(kind, &ov, cat)?);
        }
        return Ok(items_json(items));
    }

    let mut raw: Vec<Raw> = Vec::new();
    if kind == GenreKind::Channel {
        let mut statement = c.prepare(
            "SELECT id, name, tv_genre_id FROM channels WHERE ?1 IS NULL OR (typeof(tv_genre_id) = 'text' AND tv_genre_id = ?1) ORDER BY rowid",
        )?;
        let rows = statement.query_map([category], |r| {
            Ok((
                r.get::<_, Sql>(0)?,
                r.get::<_, Sql>(1)?,
                r.get::<_, Sql>(2)?,
            ))
        })?;
        for row in rows {
            let (id, name, original) = row?;
            let Sql::Text(id) = id else {
                return Err(Stop::Left);
            };
            // storage.ts readChannels: `id.replace(/^\d+_/, "")`.
            let digits = id.bytes().take_while(u8::is_ascii_digit).count();
            let id = match id[digits..].strip_prefix('_').map(str::to_string) {
                Some(rest) if digits > 0 => rest,
                _ => id,
            };
            raw.push(Raw {
                id,
                name: Some(json_of(&name).ok_or(Stop::Left)?),
                original: Some(json_of(&original).ok_or(Stop::Left)?),
            });
        }
    } else {
        let Some(cat) = category else {
            return Err(Stop::Refuse(Refused::bad("category_id required")));
        };
        let id_field = if kind == GenreKind::Movie {
            "stream_id"
        } else {
            "series_id"
        };
        for item in sources.list(&list_key(kind, cat))? {
            let Some(map) = item.as_object() else {
                return Err(Stop::Left);
            };
            raw.push(Raw {
                id: js_text(map.get(id_field))?,
                name: passed(map.get("name"))?,
                original: passed(map.get("category_id"))?,
            });
        }
    }

    let keys: Vec<String> = raw.iter().map(|r| content_key(kind, &r.id)).collect();
    let overrides = content_rows(c, &keys)?;
    let guides = if kind == GenreKind::Channel {
        Choices::read(c, profile(c)?)?
    } else {
        Choices::default()
    };
    let mut items = Vec::with_capacity(raw.len());
    for r in &raw {
        let ov = overrides.get(&content_key(kind, &r.id));
        let (display_name, hidden, target, place) = match ov {
            Some(o) => (
                shown(&o.display_name, Value::Null)?,
                shown(&o.hidden, false.into())?,
                shown(&o.target, Value::Null)?,
                place_of(&o.sort_order).ok_or(Stop::Left)?,
            ),
            None => (Value::Null, false.into(), Value::Null, None),
        };
        items.push(Item {
            id: r.id.clone(),
            name: r.name.clone(),
            original: r.original.clone(),
            display_name,
            hidden,
            target,
            place,
            guide: guides.of(&r.id).map(|choice| choice.word()),
        });
    }

    // Also the titles moved into this category from elsewhere.
    if let Some(cat) = category.filter(|_| kind.is_vod()) {
        let known: HashSet<&str> = raw.iter().map(|r| r.id.as_str()).collect();
        for ov in moved_into(c, kind, cat)? {
            let id = ov.key.replacen(&format!("{}_", kind.name()), "", 1);
            if known.contains(id.as_str()) {
                continue;
            }
            items.push(sources.moved(kind, &ov, cat)?);
        }
    }
    Ok(items_json(items))
}

/// The name the apps show for a channel of the profile; None: it is not in the list.
fn channel_name(
    c: &Connection,
    profile: Option<i64>,
    id: &str,
) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT COALESCE(NULLIF(o.display_name, ''), ch.name, '') FROM channels ch \
         LEFT JOIN content_overrides o ON o.item_key = 'channel_' || ?2 WHERE ch.id = ?1 || ?2",
        [row_prefix(profile).as_str(), id],
        |r| r.get(0),
    )
    .optional()
}

/// The first channels of the profile whose name has all these words, each with its category:
/// `{items: [{id, name, group}], more}`.
fn find_channels(c: &Connection, words: &str) -> Result<String, Refused> {
    check_name(Some(words))?;
    let words = words.to_lowercase();
    let words: Vec<&str> = words.split_whitespace().collect();
    let mut found: Vec<Value> = Vec::new();
    if words.is_empty() {
        return Ok(json!({ "items": found, "more": false }).to_string());
    }
    let profile = profile(c)?;
    let prefix = row_prefix(profile);
    let mut statement = c.prepare_cached(
        "SELECT substr(ch.id, length(?1) + 1), COALESCE(NULLIF(o.display_name, ''), ch.name, ''), g.title FROM channels ch \
         LEFT JOIN content_overrides o ON o.item_key = 'channel_' || substr(ch.id, length(?1) + 1) \
         LEFT JOIN genres g ON g.id = ?1 || 'channel_' || ch.tv_genre_id \
         WHERE ch.profileId IS ?2 OR ?2 IS NULL ORDER BY ch.rowid",
    )?;
    let mut rows = statement.query((prefix, profile))?;
    let mut has_more = false;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        let lower = name.to_lowercase();
        if !words.iter().all(|word| lower.contains(word)) {
            continue;
        }
        if found.len() == FOUND_MAX {
            has_more = true;
            break;
        }
        let (id, group): (String, Option<String>) = (row.get(0)?, row.get(2)?);
        found.push(json!({ "id": id, "name": name, "group": group }));
    }
    Ok(json!({ "items": found, "more": has_more }).to_string())
}

/// What is chosen for a channel, and what the provider's own guide has for it now, whatever is chosen (so that the
/// guide of a channel can be looked at before it is chosen): `{id, name, guide, channel, programmes}`, `guide` "own",
/// "none", "channel" or "gone" (that channel is not in the list any more).
fn guide_of(c: &Connection, id: &str, guides: &Guides, now: u64) -> Result<String, Refused> {
    check_id(Some(id))?;
    let profile = profile(c)?;
    let no_channel = || Refused::new(404, NO_CHANNEL);
    let name = channel_name(c, profile, id)?.ok_or_else(no_channel)?;
    let choices = Choices::read(c, profile)?;
    let choice = choices.of(id);
    let other = match choice.and_then(|choice| choice.other.as_deref()) {
        Some(other) => {
            json!({ "id": other, "name": channel_name(c, profile, other)? })
        }
        None => Value::Null,
    };
    let programmes = match guides.current(c, now) {
        Current::Ready(guide) => guide.own_programmes(id, now / 1000, SHOWN_PROGRAMMES),
        Current::Absent | Current::Left => Vec::new(),
    };
    let programmes: Vec<Value> = programmes
        .iter()
        .map(|p| json!({ "name": p.name, "start": p.start, "stop": p.stop }))
        .collect();
    let said = json!({
        "id": id,
        "name": name,
        "guide": choice.map_or("own", |choice| choice.word()),
        "channel": other,
        "programmes": programmes,
    });
    Ok(said.to_string())
}

// ---- changing ----

/// A writer's transaction from its start, for somebody who is an admin in it.
fn begin<'c>(c: &'c mut Connection, who: &Admin) -> Result<Transaction<'c>, Refused> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    must_be_admin(&tx, who)?;
    Ok(tx)
}

fn check_name(name: Option<&str>) -> Result<(), Refused> {
    match name {
        Some(n) if units(n) > NAME_MAX => Err(Refused::bad(LONG_NAME)),
        _ => Ok(()),
    }
}

fn check_id(id: Option<&str>) -> Result<(), Refused> {
    match id {
        Some(i) if units(i) > ID_MAX => Err(Refused::bad(LONG_ID)),
        _ => Ok(()),
    }
}

/// The id of a thing as the security log may name it: plain letters, digits, `_` and `-`.
fn named(id: &str) -> &str {
    let plain = id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if plain && !id.is_empty() && id.len() <= 40 {
        id
    } else {
        "(odd id)"
    }
}

/// What follows a change that is stored: apps must not keep their lists, and the log names what was done.
fn done(json: &str, who: &Admin, path: &str, detail: String) -> Said {
    Said::ok(json.into())
        .then(After::Overrides)
        .then(noted(who, path, detail))
}

/// The line of a change in the security log.
fn noted(who: &Admin, path: &str, detail: String) -> After {
    After::Event(Event {
        kind: CHANGED.into(),
        ip: who.ip.clone(),
        user_id: who.user,
        path: Some(path.into()),
        detail: Some(detail),
        user_agent: who.agent.clone(),
    })
}

const SUCCESS: &str = r#"{"success":true}"#;
const GENRES: &str = "/api/admin/genres";
const ITEMS: &str = "/api/admin/items";
const CHANNEL_GUIDES: &str = "/api/admin/channel-guides";

/// A new own category (genres.ts POST): its id and key. The id is `vcat_` and the time in milliseconds, the next
/// free one if that is taken.
pub fn create_category(
    c: &mut Connection,
    kind: GenreKind,
    title: &str,
    who: &Admin,
    now: u64,
) -> Result<(String, String), Refused> {
    let tx = begin(c, who)?;
    if !kind.is_vod() {
        return Err(Refused::bad(
            "Virtual categories only supported for movie and series",
        ));
    }
    let title = js_trim(title);
    if title.is_empty() {
        return Err(Refused::bad("Title required"));
    }
    check_name(Some(title))?;
    let profile = profile(&tx)?;
    let mut stamp = now;
    loop {
        let id = format!("vcat_{stamp}");
        let key = genre_key(kind.name(), &id, profile);
        if !has_genre(&tx, &key)? {
            let row = NewGenre {
                key: &key,
                display_name: None,
                hidden: false,
                sort_order: None,
                is_virtual: true,
                virtual_title: Some(title),
                holds: None,
            };
            insert_genre(&tx, &row, now)?;
            tx.commit()?;
            return Ok((id, key));
        }
        stamp += 1;
    }
}

/// A category's name and hiding, its title (an own one), or what it holds. Only that changes.
pub fn change_category(
    c: &mut Connection,
    kind: GenreKind,
    id: &str,
    b: &CategoryChange,
    who: &Admin,
    now: u64,
) -> Result<(), Refused> {
    let tx = begin(c, who)?;
    check_id(Some(id))?;
    let profile = profile(&tx)?;
    match b {
        CategoryChange::Holds(value) => {
            if kind == GenreKind::Channel {
                return Err(Refused::bad("Channel groups have no type"));
            }
            // One setting for both lists: they share the provider's ids.
            let key = genre_key("vod", id, profile);
            match value {
                None => {
                    drop_genres(&tx, &[key.as_str()])?;
                }
                Some(holds) => hold_genre(&tx, &key, holds, now)?,
            }
        }
        CategoryChange::Edit {
            display_name,
            hidden,
            virtual_title,
        } => {
            check_name(display_name.as_deref())?;
            check_name(virtual_title.as_deref())?;
            let mut key = genre_key(kind.name(), id, profile);
            // An own category from before categories were per profile has only the old row: that one is changed.
            if !has_genre(&tx, &key)? {
                let old = genre_key(kind.name(), id, None);
                if genre_row_of(&tx, &old)?.is_some_and(|row| truthy(&row.is_virtual)) {
                    key = old;
                }
            }
            match genre_row_of(&tx, &key)? {
                Some(row) if truthy(&row.is_virtual) => {
                    if let Some(title) = virtual_title {
                        title_genre(&tx, &key, title, now)?;
                    }
                }
                Some(_) => name_genre(&tx, &key, display_name.as_deref(), *hidden, now)?,
                None => {
                    let row = NewGenre {
                        key: &key,
                        display_name: display_name.as_deref(),
                        hidden: *hidden,
                        sort_order: None,
                        is_virtual: false,
                        virtual_title: None,
                        holds: None,
                    };
                    insert_genre(&tx, &row, now)?;
                }
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// A new order: all of it or none. The places of the categories of a list, or of the titles of a category;
/// names, hiding and moves stay.
pub fn order(
    c: &mut Connection,
    target: Target<'_>,
    order: &[(String, i64)],
    who: &Admin,
    now: u64,
) -> Result<(), Refused> {
    let tx = begin(c, who)?;
    if order.len() > ORDER_MAX {
        return Err(Refused::bad("At most 40000 rows in one order"));
    }
    if order.iter().any(|(id, _)| units(id) > ID_MAX) {
        return Err(Refused::bad(BAD_ORDER));
    }
    match target {
        Target::Categories(kind) => {
            let profile = profile(&tx)?;
            for (id, place) in order {
                place_genre(&tx, &genre_key(kind.name(), id, profile), *place, now)?;
            }
        }
        Target::Items(kind, category) => {
            check_id(Some(category))?;
            for (id, place) in order {
                place_item(&tx, kind, &content_key(kind, id), category, *place, now)?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// A title's name, hiding and move. Its place stays.
pub fn change_item(
    c: &mut Connection,
    kind: GenreKind,
    id: &str,
    b: &ItemChange,
    who: &Admin,
    now: u64,
) -> Result<(), Refused> {
    let tx = begin(c, who)?;
    check_id(Some(id))?;
    check_name(b.display_name.as_deref())?;
    check_id(b.target_category_id.as_deref())?;
    check_id(b.original_category_id.as_deref())?;
    let key = content_key(kind, id);
    let row = NewItem {
        key: &key,
        kind,
        display_name: b.display_name.as_deref(),
        hidden: b.hidden,
        target: b.target_category_id.as_deref(),
        original: b.original_category_id.as_deref(),
    };
    upsert_item(&tx, &row, now)?;
    tx.commit()?;
    Ok(())
}

/// The order of a list goes back to the provider's: names and hiding stay.
pub fn reset_categories_order(
    c: &mut Connection,
    kind: GenreKind,
    who: &Admin,
    now: u64,
) -> Result<(), Refused> {
    let tx = begin(c, who)?;
    let profile = profile(&tx)?;
    let prefixes = [
        genre_key(kind.name(), "", profile),
        genre_key(kind.name(), "", None),
    ];
    reset_order(&tx, &prefixes, now)?;
    tx.commit()?;
    Ok(())
}

/// A category is as the provider has it (an own one is gone, its titles go back where they came from).
pub fn reset_category(
    c: &mut Connection,
    kind: GenreKind,
    id: &str,
    who: &Admin,
    now: u64,
) -> Result<(), Refused> {
    let tx = begin(c, who)?;
    let profile = profile(&tx)?;
    let own = genre_key(kind.name(), id, profile);
    let old = genre_key(kind.name(), id, None);
    let row = match genre_row_of(&tx, &own)? {
        Some(row) => Some(row),
        None => genre_row_of(&tx, &old)?,
    };
    if row.is_some_and(|r| truthy(&r.is_virtual)) {
        release_titles(&tx, kind, id, now)?;
    }
    drop_genres(&tx, &[own.as_str(), old.as_str()])?;
    tx.commit()?;
    Ok(())
}

/// A title is as the provider has it. Whether it was a channel that shows its own guide again.
pub fn reset_item(
    c: &mut Connection,
    kind: GenreKind,
    id: &str,
    who: &Admin,
    now: u64,
) -> Result<bool, Refused> {
    let tx = begin(c, who)?;
    drop_item(&tx, &content_key(kind, id))?;
    let is_own_again = kind == GenreKind::Channel && own_guide(&tx, id)?;
    if is_own_again {
        mark_due(&tx, profile(&tx)?, id, now)?;
    }
    tx.commit()?;
    Ok(is_own_again)
}

/// Which guide a channel shows. Both channels must be in the profile's list.
pub fn change_guide(
    c: &mut Connection,
    id: &str,
    change: &GuideChange,
    who: &Admin,
    now: u64,
) -> Result<(), Refused> {
    let tx = begin(c, who)?;
    check_id(Some(id))?;
    let profile = profile(&tx)?;
    if channel_name(&tx, profile, id)?.is_none() {
        return Err(Refused::new(404, NO_CHANNEL));
    }
    match change {
        GuideChange::Own => {
            if own_guide(&tx, id)? {
                mark_due(&tx, profile, id, now)?;
            }
        }
        GuideChange::Without => choose_guide(&tx, id, None, now)?,
        GuideChange::Of(other) => {
            check_id(Some(other))?;
            if other == id {
                return Err(Refused::bad("Choose another channel"));
            }
            if channel_name(&tx, profile, other)?.is_none() {
                return Err(Refused::bad(NO_CHANNEL));
            }
            choose_guide(&tx, id, Some(other), now)?;
            mark_due(&tx, profile, other, now)?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn read_by(c: &Connection, who: &Admin) -> Result<(), Refused> {
    must_be_admin(c, who)
}

fn run(c: &mut Connection, asked: &Asked, who: &Admin, x: &Ctx) -> Result<Option<Said>, Refused> {
    let now = (x.now)();
    match asked {
        Asked::Refuse(refused) => {
            read_by(c, who)?;
            Err(Refused::new(refused.status, refused.message.clone()))
        }
        Asked::Categories(kind) => {
            read_by(c, who)?;
            let active = profile(c)?;
            let counts = if kind.is_vod() {
                Counts::read(c)?
            } else {
                Counts::default()
            };
            Ok(categories(c, *kind, active, &counts)?.map(Said::ok))
        }
        Asked::Items(kind, category) => {
            read_by(c, who)?;
            Ok(items(c, *kind, category.as_deref())?.map(Said::ok))
        }
        Asked::NewCategory(kind, title) => {
            let (id, key) = create_category(c, *kind, title, who, now)?;
            let json = object(&[("id", Some(id.clone().into())), ("key", Some(key.into()))]);
            let detail = format!("{} category {} added", kind.name(), named(&id));
            Ok(Some(done(&json, who, GENRES, detail)))
        }
        Asked::OrderCategories(kind, list) => {
            order(c, Target::Categories(*kind), list, who, now)?;
            let detail = format!("order of {} categories saved", kind.name());
            Ok(Some(done(SUCCESS, who, GENRES, detail)))
        }
        Asked::ChangeCategory(kind, id, change) => {
            change_category(c, *kind, id, change, who, now)?;
            let detail = format!("{} category {} changed", kind.name(), named(id));
            Ok(Some(done(SUCCESS, who, GENRES, detail)))
        }
        Asked::ResetOrder(kind) => {
            reset_categories_order(c, *kind, who, now)?;
            let detail = format!("order of {} categories reset", kind.name());
            Ok(Some(done(SUCCESS, who, GENRES, detail)))
        }
        Asked::ResetCategory(kind, id) => {
            reset_category(c, *kind, id, who, now)?;
            let detail = format!("{} category {} reset", kind.name(), named(id));
            Ok(Some(done(SUCCESS, who, GENRES, detail)))
        }
        Asked::ChangeItem(kind, id, change) => {
            change_item(c, *kind, id, change, who, now)?;
            let detail = format!("{} title {} changed", kind.name(), named(id));
            Ok(Some(done(SUCCESS, who, ITEMS, detail)))
        }
        Asked::OrderItems(kind, category, list) => {
            order(c, Target::Items(*kind, category), list, who, now)?;
            let detail = format!("order of {} titles saved", kind.name());
            Ok(Some(done(SUCCESS, who, ITEMS, detail)))
        }
        Asked::ResetItem(kind, id) => {
            let is_own_again = reset_item(c, *kind, id, who, now)?;
            let detail = format!("{} title {} reset", kind.name(), named(id));
            let said = done(SUCCESS, who, ITEMS, detail);
            Ok(Some(if is_own_again {
                said.then(After::Guide)
            } else {
                said
            }))
        }
        Asked::FindChannels(words) => {
            read_by(c, who)?;
            Ok(Some(Said::ok(find_channels(c, words)?)))
        }
        Asked::Guide(id) => {
            read_by(c, who)?;
            Ok(Some(Said::ok(guide_of(c, id, x.guides, now)?)))
        }
        Asked::ChooseGuide(id, change) => {
            change_guide(c, id, change, who, now)?;
            let shown = match change {
                GuideChange::Own => "its own".to_string(),
                GuideChange::Without => "none".to_string(),
                GuideChange::Of(other) => format!("that of channel {}", named(other)),
            };
            let detail = format!("guide of channel {}: {shown}", named(id));
            // The apps' lists stay: the guide has a tag of its own (guide.rs).
            let said = Said::ok(SUCCESS.into()).then(After::Guide);
            Ok(Some(said.then(noted(who, CHANNEL_GUIDES, detail))))
        }
    }
}

/// A connection of its own for what only reads: a big category's list takes a while, and the sign-in gate must not
/// wait for the shared one meanwhile. None: there is none to be had (a database in memory).
pub fn reader(db: &Mutex<Connection>) -> Option<Mutex<Connection>> {
    let path = {
        let shared = db.lock().unwrap_or_else(PoisonError::into_inner);
        shared.path().filter(|path| !path.is_empty())?.to_string()
    };
    let own = crate::db::open(std::path::Path::new(&path)).ok()?;
    own.pragma_update(None, "query_only", true).ok()?;
    Some(Mutex::new(own))
}

/// Answers it; None: not answered here, it is Node's. The caller carries out `Said::after`, also when nobody
/// waits for the answer any more.
pub fn answer(db: &Mutex<Connection>, asked: &Asked, who: &Admin, x: &Ctx) -> Option<Said> {
    let mut c = db.lock().unwrap_or_else(PoisonError::into_inner);
    match run(&mut c, asked, who, x) {
        Ok(said) => said,
        Err(refused) => Some(Said::from(refused)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portalcast_base::testing::fill;

    fn who(user: i64) -> Admin {
        Admin {
            user: Some(user),
            ip: "127.0.0.1".into(),
            agent: Some("an app".into()),
        }
    }

    /// The gate's connection is held elsewhere: reading goes on without it, and writes nothing.
    #[test]
    fn lists_are_read_on_a_connection_of_their_own() {
        let dir = crate::db::test_folder().join(format!("pc-content-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shared = crate::db::for_tests(dir.join("database.db"));
        shared
            .execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let shared = Mutex::new(shared);
        let own = reader(&shared).unwrap();
        let held = shared.lock().unwrap();
        let own = own.into_inner().unwrap();
        assert_eq!(
            items(&own, GenreKind::Movie, Some("10")).ok(),
            Some(Some("[]".into()))
        );
        assert!(own.execute("DELETE FROM users", []).is_err());
        drop((held, own));
        assert!(reader(&Mutex::new(Connection::open_in_memory().unwrap())).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A database made from a recorded world (gen-admin-content.ts): the accounts, profiles, categories, channels,
    /// the lists of the cache and the figures; `before` holds the override rows.
    fn database(world: &Value, before: &Value, now: u64) -> Mutex<Connection> {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let active = world["profile"].as_i64();
        let profiles: Vec<Value> = [1, 2]
            .iter()
            .map(|id| {
                json!({ "id": id, "name": format!("P{id}"), "isActive": i64::from(active == Some(*id)), "config": "{}" })
            })
            .collect();
        let meta: Vec<Value> = world["meta"]
            .as_array()
            .map(|all| {
                all.iter()
                    .enumerate()
                    .map(|(i, m)| json!({ "id": format!("m{i}"), "type": m[0], "portalCategoryId": m[1], "groupKey": m[2] }))
                    .collect()
            })
            .unwrap_or_default();
        let or_none = |key: &str| world.get(key).cloned().unwrap_or_else(|| json!([]));
        fill(
            &c,
            &json!({
                "users": [
                    { "id": 1, "email": "a@example.org", "role": "admin", "isActive": 1 },
                    { "id": 2, "email": "b@example.org", "role": "user", "isActive": 1 },
                ],
                "config_profiles": profiles,
                "genres": or_none("genres"),
                "channels": or_none("channels"),
                "content_meta": meta,
                "genre_overrides": before["genre_overrides"],
                "content_overrides": before["content_overrides"],
            }),
        );
        for (key, list) in world["cache"].as_object().into_iter().flatten() {
            list_store::write(&c, key, &list.to_string(), now).unwrap();
        }
        Mutex::new(c)
    }

    /// Every row of a table as the recording holds it.
    fn rows(db: &Mutex<Connection>, table: &str) -> Value {
        let c = db.lock().unwrap();
        let mut statement = c
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let names: Vec<String> = statement.column_names().map(String::from).collect();
        let all: Vec<Value> = statement
            .query_map([], |r| {
                let mut row = Map::new();
                for (at, name) in names.iter().enumerate() {
                    let value: Value = match r.get(at)? {
                        Sql::Null => Value::Null,
                        Sql::Integer(n) => n.into(),
                        Sql::Real(f) => f.into(),
                        Sql::Text(text) => text.into(),
                        Sql::Blob(_) => "bytes".into(),
                    };
                    row.insert(name.clone(), value);
                }
                Ok(Value::Object(row))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        all.into()
    }

    #[test]
    fn answers_and_rows_are_the_recorded_ones() {
        let data: Value =
            serde_json::from_str(include_str!("../../../tests/cases/admin-content.json")).unwrap();
        let recorded_at = data["now"].as_u64().unwrap();
        let now = || recorded_at;
        let guides = Guides::default();
        let x = Ctx {
            now: &now,
            guides: &guides,
        };
        let (mut answered, mut left) = (0, 0);
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let world = case.get("world").unwrap_or(&data["base"]);
            let db = database(world, &case["before"], recorded_at);
            let full = case["path"].as_str().unwrap();
            let (path, query) = match full.split_once('?') {
                Some((path, query)) => (path, Some(query)),
                None => (full, None),
            };
            let method: Method = case["method"].as_str().unwrap().parse().unwrap();
            let asked = Asked::read(&method, path, query, &case["body"]);
            let user = if case["who"] == "viewer" { 2 } else { 1 };
            let said = answer(&db, &asked, &who(user), &x);

            let want_rows = case.get("after").unwrap_or(&case["before"]);
            for table in ["genre_overrides", "content_overrides"] {
                assert_eq!(rows(&db, table), want_rows[table], "{name}: {table}");
            }
            if case.get("left").is_some() {
                assert!(said.is_none(), "{name}: Node's to answer");
                left += 1;
                continue;
            }
            let said = said.unwrap_or_else(|| panic!("{name}: no answer"));
            let want = &case["answer"];
            assert_eq!(want["status"], said.status, "{name}: {}", said.json);
            assert_eq!(want["json"], said.json, "{name}");
            let is_stored = said.status == 200 && method != Method::GET;
            let moves = said.after.iter().any(|a| matches!(a, After::Overrides));
            let logs = said.after.iter().any(|a| matches!(a, After::Event(_)));
            assert_eq!(
                (moves, logs),
                (is_stored, is_stored),
                "{name}: what follows"
            );
            assert_eq!(said.after.len(), if is_stored { 2 } else { 0 }, "{name}");
            answered += 1;
        }
        assert_eq!((answered, left), (CASES - LEFT, LEFT));
    }

    /// The cases recorded, and those Node answers that this leaves to it.
    const CASES: usize = 165;
    const LEFT: usize = 2;

    fn no_overrides() -> Value {
        json!({ "genre_overrides": [], "content_overrides": [] })
    }

    fn no_rows(db: &Mutex<Connection>) -> bool {
        rows(db, "genre_overrides") == json!([]) && rows(db, "content_overrides") == json!([])
    }

    #[test]
    fn half_an_order_is_never_saved() {
        let db = database(&json!({ "profile": 1 }), &no_overrides(), 5);
        let mut order_of: Vec<(String, i64)> =
            (0..ORDER_MAX as i64).map(|i| (format!("{i}"), i)).collect();
        let asked = |list: &[(String, i64)]| {
            let mut c = db.lock().unwrap();
            order(
                &mut c,
                Target::Categories(GenreKind::Movie),
                list,
                &who(1),
                5,
            )
        };
        assert_eq!(asked(&order_of), Ok(()));
        assert_eq!(
            rows(&db, "genre_overrides").as_array().unwrap().len(),
            ORDER_MAX
        );
        // One more row, and the whole order is refused.
        let db2 = database(&json!({ "profile": 1 }), &no_overrides(), 5);
        order_of.push(("more".into(), 1));
        let mut c = db2.lock().unwrap();
        let refused = order(
            &mut c,
            Target::Categories(GenreKind::Movie),
            &order_of,
            &who(1),
            5,
        );
        assert_eq!(refused.unwrap_err().status, 400);
        drop(c);
        assert!(no_rows(&db2));
        // The last id too long: the first rows are not stored either.
        let long = vec![
            ("1".to_string(), 1),
            ("2".to_string(), 2),
            ("i".repeat(101), 3),
        ];
        let mut c = db2.lock().unwrap();
        let refused = order(
            &mut c,
            Target::Items(GenreKind::Movie, "10"),
            &long,
            &who(1),
            5,
        );
        assert_eq!(refused.unwrap_err().message, BAD_ORDER);
        drop(c);
        assert!(no_rows(&db2));
    }

    #[test]
    fn a_channel_gets_another_guide_or_none() {
        let start: u64 = 1_800_000_000;
        let c = crate::guide_choice::tests::database(&["1", "2", "3"], &[]);
        c.execute_batch(
            "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.org', 'admin', 1, '', '');
             INSERT INTO genres (id, title, type, profileId, createdAt, updatedAt) VALUES ('1_channel_9', 'News', 'channel', 1, '', '');
             UPDATE channels SET tv_genre_id = '9' WHERE id = '1_2';
             INSERT INTO content_overrides (item_key, item_type, display_name, createdAt, updatedAt) VALUES ('channel_2', 'channel', 'Two Renamed', '', '');
             INSERT INTO channels (id, name, profileId, createdAt, updatedAt) VALUES ('2_8', 'Channel of another profile', 2, '', '');",
        )
        .unwrap();
        let show = |name: &str, from: u64| json!({ "name": name, "start_timestamp": start + from, "stop_timestamp": start + from + 1800 });
        let guide = json!({ "2": [show("Now", 0), show("Next", 1800), show("Later", 3600)] });
        c.execute(
            "INSERT INTO epg_cache (id, timestamp, data, profileId, createdAt, updatedAt) VALUES (1, ?1, ?2, 1, '', '')",
            [crate::time::sequelize_date(start * 1000), guide.to_string()],
        )
        .unwrap();
        let db = Mutex::new(c);
        let now = || (start + 60) * 1000;
        let guides = Guides::default();
        let x = Ctx {
            now: &now,
            guides: &guides,
        };
        let ask = |method: &str, path: &str, query: Option<&str>, body: Value| {
            let path = format!("/api/admin/{path}");
            let asked = Asked::read(&method.parse().unwrap(), &path, query, &body);
            let said = answer(&db, &asked, &who(1), &x).unwrap();
            let json: Value = serde_json::from_str(&said.json).unwrap();
            (said.status, json, said.after)
        };
        let get = |path: &str, query| ask("GET", path, query, Value::Null).1;
        let choose =
            |id: &str, body: Value| ask("PUT", &format!("channel-guides/{id}"), None, body);

        // Found by the name the apps show, in this profile only.
        let found = get("channel-guides", Some("search=renamed%20TWO"));
        let two = json!({ "id": "2", "name": "Two Renamed", "group": "News" });
        assert_eq!(found, json!({ "items": [two], "more": false }));
        let all = get("channel-guides", Some("search=channel"));
        assert_eq!(all["items"].as_array().unwrap().len(), 2, "{all}");
        assert_eq!(get("channel-guides", None)["items"], json!([]));

        // What runs in a guide is seen before it is chosen.
        let two = get("channel-guides/2", None);
        assert_eq!(two["guide"], "own");
        assert_eq!(two["programmes"][0]["name"], "Now");
        assert_eq!(two["programmes"].as_array().unwrap().len(), 2);

        let (status, _, after) = choose("1", json!({ "guide": "channel", "channel": "2" }));
        assert_eq!(status, 200);
        assert!(
            matches!(&after[0], After::Guide),
            "the apps' lists do not move"
        );
        let due = || crate::guide_choice::due(&db.lock().unwrap(), Some(1)).unwrap();
        assert_eq!(due(), ["2"]);
        assert!(
            matches!(&after[1], After::Event(e) if e.kind == CHANGED && e.detail.as_deref() == Some("guide of channel 1: that of channel 2"))
        );
        let one = get("channel-guides/1", None);
        assert_eq!(one["guide"], "channel");
        assert_eq!(one["channel"], json!({ "id": "2", "name": "Two Renamed" }));
        assert_eq!(one["programmes"], json!([]), "its own has nothing");
        assert_eq!(choose("3", json!({ "guide": "none" })).0, 200);
        let words = || {
            let items = get("items", Some("type=channel"));
            let words = items.as_array().unwrap().iter().map(|i| i["guide"].clone());
            words.collect::<Vec<_>>()
        };
        assert_eq!(words()[..3], [json!("channel"), Value::Null, json!("none")]);

        // The other channel leaves the list: Admin can say why there is no guide.
        db.lock()
            .unwrap()
            .execute("DELETE FROM channels WHERE id = '1_2'", [])
            .unwrap();
        let one = get("channel-guides/1", None);
        assert_eq!(one["guide"], "gone");
        assert_eq!(one["channel"], json!({ "id": "2", "name": null }));

        // Back to its own, and a channel that is reset shows its own, too.
        assert_eq!(choose("1", json!({ "guide": "own" })).0, 200);
        let (status, _, after) = ask("DELETE", "items/channel/3", None, Value::Null);
        assert_eq!(status, 200);
        assert!(matches!(after.last(), Some(After::Guide)));
        assert_eq!(due(), ["1", "2", "3"]);
        assert_eq!(words()[..2], [Value::Null, Value::Null]);

        // Not of this profile, itself, gone, too long, not understood: nothing is stored.
        let long = "1".repeat(101);
        for (id, body, status) in [
            ("8", json!({ "guide": "none" }), 404),
            ("1", json!({ "guide": "channel", "channel": "8" }), 400),
            ("1", json!({ "guide": "channel", "channel": "1" }), 400),
            ("1", json!({ "guide": "channel", "channel": "2" }), 400),
            ("1", json!({ "guide": "channel", "channel": long }), 400),
            ("1", json!({ "guide": "channel" }), 400),
            ("1", json!({ "guide": 5 }), 400),
            ("1", Value::Null, 400),
            (long.as_str(), json!({ "guide": "none" }), 400),
        ] {
            let (said, json, after) = choose(id, body.clone());
            assert_eq!(said, status, "{id} {body}: {json}");
            assert!(after.is_empty());
        }
        assert_eq!(words()[..2], [Value::Null, Value::Null]);
    }

    #[test]
    fn nobody_but_an_admin_changes_or_reads_anything() {
        let db = database(&json!({ "profile": 1 }), &no_overrides(), 5);
        let now = || 5;
        let guides = Guides::default();
        let x = Ctx {
            now: &now,
            guides: &guides,
        };
        let list = vec![("1".to_string(), 1)];
        let asks = [
            Asked::Categories(GenreKind::Movie),
            Asked::Items(GenreKind::Movie, Some("10".into())),
            Asked::NewCategory(GenreKind::Movie, "Picks".into()),
            Asked::OrderCategories(GenreKind::Movie, list.clone()),
            Asked::OrderItems(GenreKind::Movie, "10".into(), list),
            Asked::ResetOrder(GenreKind::Movie),
            Asked::ResetItem(GenreKind::Movie, "1".into()),
            Asked::FindChannels("one".into()),
            Asked::Guide("1".into()),
            Asked::ChooseGuide("1".into(), GuideChange::Without),
            Asked::Refuse(Refused::bad("x")),
        ];
        // Account 2 is no admin, 9 is none, and an admin who was switched off is none.
        db.lock()
            .unwrap()
            .execute("UPDATE users SET isActive = 0 WHERE id = 1", [])
            .unwrap();
        for user in [1, 2, 9] {
            for asked in &asks {
                let said = answer(&db, asked, &who(user), &x).unwrap();
                assert_eq!(said.status, 403, "account {user}");
                assert_eq!(said.json, r#"{"error":"Forbidden"}"#);
                assert!(said.after.is_empty());
            }
        }
        assert!(no_rows(&db));
    }

    #[test]
    fn a_request_is_read_as_the_routes_have_it() {
        let read = |method: &str, path: &str, query: Option<&str>, body: Value| {
            Asked::read(&method.parse().unwrap(), path, query, &body)
        };
        let refused = |asked: Asked| match asked {
            Asked::Refuse(r) => r.message,
            _ => "understood".into(),
        };
        // A place of 1.0 is a whole number; a name sent twice or a type twice is not understood.
        let order = json!({ "order": [{ "id": "a", "sort_order": 1.0 }] });
        let asked = read("PUT", "/api/admin/genres/movie/reorder", None, order);
        assert!(
            matches!(asked, Asked::OrderCategories(GenreKind::Movie, ref l) if l == &[("a".to_string(), 1)])
        );
        let twice = read(
            "GET",
            "/api/admin/genres",
            Some("type=movie&type=series"),
            Value::Null,
        );
        assert_eq!(refused(twice), "Invalid type");
        // The id "reorder" of a title is a title; one more part is its order.
        let item = read("PUT", "/api/admin/items/movie/reorder", None, json!({}));
        assert!(matches!(item, Asked::ChangeItem(GenreKind::Movie, ref id, _) if id == "reorder"));
        let holds = read(
            "PUT",
            "/api/admin/genres/channel/1",
            None,
            json!({ "holds": "movie" }),
        );
        assert_eq!(refused(holds), "Channel groups have no type");
        let blank = read(
            "POST",
            "/api/admin/genres/movie",
            None,
            json!({ "title": " \u{a0}" }),
        );
        assert_eq!(refused(blank), "Title required");
        let empty = read(
            "GET",
            "/api/admin/items",
            Some("type=channel&category_id="),
            Value::Null,
        );
        assert!(matches!(empty, Asked::Items(GenreKind::Channel, None)));
    }

    #[test]
    fn an_old_own_category_is_renamed_and_not_shadowed() {
        let old = json!({
            "genre_overrides": [{
                "genre_key": "movie_vcat_1000", "display_name": null, "hidden": 0, "sort_order": 3,
                "virtual": 1, "virtual_title": "Favorites", "holds": null, "createdAt": "", "updatedAt": "",
            }],
            "content_overrides": [],
        });
        let db = database(&json!({ "profile": 1 }), &old, 5);
        let change = CategoryChange::Edit {
            display_name: None,
            hidden: false,
            virtual_title: Some("Best".into()),
        };
        let mut c = db.lock().unwrap();
        change_category(&mut c, GenreKind::Movie, "vcat_1000", &change, &who(1), 5).unwrap();
        drop(c);
        let after = rows(&db, "genre_overrides");
        assert_eq!(after.as_array().unwrap().len(), 1, "{after}");
        assert_eq!(after[0]["genre_key"], "movie_vcat_1000");
        assert_eq!(after[0]["virtual_title"], "Best");
        assert_eq!(after[0]["sort_order"], 3);
    }
}
