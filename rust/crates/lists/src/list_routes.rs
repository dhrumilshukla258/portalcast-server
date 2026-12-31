//! The routes an admin or an app calls to fetch the provider's lists again (src/routes/stalkerV2/channels.ts,
//! movies.ts, series.ts): `refresh-groups`, `refresh-channels`, `refresh-movie-groups`,
//! `refresh-series-groups`; and what a profile's edit forgets (`forget_profile`).
//! rust/tests/cases/list-routes.json is recorded from Node's own routes (gen-list-routes.ts).
//!
//! The answer comes first: a route stores what the provider said, answers, and the warm-up it starts
//! (`Said::then`, run by `follow`) comes after. The caller asks with `ProviderLists::for_a_person` (somebody
//! waits for the answer); `follow` takes a `Ctx` whose source is `ProviderLists::in_background`.
//!
//! Differences from Node, on purpose:
//! - **An empty answer, or one that is none, changes no row.** Node's `writeGenres` and `writeChannels` delete
//!   everything of the kind first, so an empty answer empties the table; here it is an error (500, as Node's own
//!   failure) and the rows stay. The same for an answer that is no list (but for series, below), and for a list
//!   all of whose entries are censored: nothing is stored from it.
//! - `refresh-series-groups` stores the mode "vod" (the series are among the films) only after an answer that is
//!   a list without a single entry. A failed question, a paused sign-in and a list of which every entry is
//!   censored store nothing; Node stores "vod" for the last. An answer that is no list stores nothing in Node
//!   either: both answer with the categories there are.
//! - `refresh-channels` answers `302 /api/v2/channels` (Rust's own list with the viewer's links,
//!   channel_list.rs) where Node answers the unsorted list it made, with links. The Admin page ignores the
//!   answer; the list is the same list a viewer gets.
//! - Where `censored != 1` or `String(censored) !== "1"` would need JavaScript's reading of an array, an
//!   object or a number in another base (`"0x1"`), the answer is refused as a whole, nothing stored.
//! - A row with a number past 2^53, text holding a NUL or its own times is refused as a whole (list_store.rs).
//! - A second run of the same route while one is under way is answered `409`, not run beside it.

#![allow(dead_code)] // wired by the lead

use crate::catalog_build_json::number_of;
use crate::list_source::{ListSource, NO_SLOT, Pace, Reply};
use crate::list_store::{
    Empty, Genre, add_genres, genres, native_series_source, profile_key, remove, replace_channels,
    replace_genres,
};
use crate::list_warm::{Ctx, Missed, Ran, broken, log_missed, on_db, warm_films, warm_series};
use crate::provider_json::{entries, is_list, member, plain_text};
use crate::provider_values::{Js, of, template};
use crate::time::sequelize_date;
use hyper::Method;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};

pub const GROUPS: &str = "/api/v2/refresh-groups";
pub const CHANNELS: &str = "/api/v2/refresh-channels";
pub const FILM_GROUPS: &str = "/api/v2/refresh-movie-groups";
pub const SERIES_GROUPS: &str = "/api/v2/refresh-series-groups";
/// Where `refresh-channels` sends: the channel list with links (channel_list.rs PATH).
pub const CHANNEL_LIST: &str = crate::outcome::CHANNELS_PATH;

/// channels.ts / series.ts: how long the portal's way of keeping series is trusted (30 days).
const SOURCE_KEPT_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Genres of films and series, as list_warm.rs names them.
const FILMS: &str = "movie";
const SHOWS: &str = "series";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Groups,
    Channels,
    FilmGroups,
    SeriesGroups,
}

impl Asked {
    fn name(self) -> &'static str {
        match self {
            Asked::Groups => "groups",
            Asked::Channels => "channels",
            Asked::FilmGroups => "film_groups",
            Asked::SeriesGroups => "series_groups",
        }
    }

    /// What Node says when it fails.
    fn failure(self) -> &'static str {
        match self {
            Asked::Groups => "Failed to refresh groups.",
            Asked::Channels => "Failed to refresh channels.",
            Asked::FilmGroups => "Failed to refresh movie groups.",
            Asked::SeriesGroups => "Failed to refresh series groups.",
        }
    }
}

/// Whether this is one of the routes. Node looks at no part of the query.
pub fn read(method: &Method, path: &str, _query: Option<&str>) -> Option<Asked> {
    if *method != Method::GET {
        return None;
    }
    match path {
        GROUPS => Some(Asked::Groups),
        CHANNELS => Some(Asked::Channels),
        FILM_GROUPS => Some(Asked::FilmGroups),
        SERIES_GROUPS => Some(Asked::SeriesGroups),
        _ => None,
    }
}

/// What the answer needs of the active profile.
#[derive(Clone, Copy, Debug)]
pub struct ProfileFacts {
    /// `getActiveProfileId()`: None when no profile is active.
    pub profile: Option<i64>,
    /// `initialConfig.playCensored`.
    pub play_censored: bool,
}

/// The warm-up that follows an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Nothing,
    Films,
    Series,
}

/// What others hold of what was written, to be told (and dropped) before they read it again: the cache keys
/// of lists, whether categories or channels were written (Node's `channelsResponseCache` is the channels').
#[derive(Debug, Default, PartialEq)]
pub struct Changed {
    pub keys: Vec<String>,
    pub genres: bool,
    pub channels: bool,
}

#[derive(Debug, PartialEq)]
pub struct Said {
    pub status: u16,
    /// The body; for a 302 the place to go (a `Location`).
    pub body: String,
    pub then: Then,
    pub changed: Changed,
}

impl Said {
    fn failed(asked: Asked) -> Said {
        let error = format!(r#"{{"success":false,"error":"{}"}}"#, asked.failure());
        Said::plain(500, error)
    }

    fn plain(status: u16, body: String) -> Said {
        Said {
            status,
            body,
            then: Then::Nothing,
            changed: Changed::default(),
        }
    }
}

/// The answer to a route. Never two runs of one route at once.
pub async fn answer<S: ListSource, P: Pace>(
    asked: Asked,
    x: &Ctx<'_, S, P>,
    p: &ProfileFacts,
) -> Said {
    let name = format!("route_{}", asked.name());
    let Some(_turn) = x.turns.take(&name) else {
        let busy = r#"{"success":false,"error":"A refresh is under way."}"#;
        return Said::plain(409, busy.to_string());
    };
    let done = match asked {
        Asked::Groups => groups(x, p).await,
        Asked::Channels => channels(x, p).await,
        Asked::FilmGroups => film_groups(x, p).await,
        Asked::SeriesGroups => series_groups(x, p).await,
    };
    done.unwrap_or_else(|missed| {
        log_missed(&name, None, &missed);
        Said::failed(asked)
    })
}

/// The warm-up after an answer; `x.source` in the background.
pub async fn follow<S: ListSource, P: Pace>(then: Then, x: &Ctx<'_, S, P>) -> Ran {
    match then {
        Then::Nothing => Ran::default(),
        Then::Films => warm_films(x).await,
        Then::Series => warm_series(x).await,
    }
}

// ---- the routes ----

/// refresh-groups.
async fn groups<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    p: &ProfileFacts,
) -> Result<Said, Missed> {
    let slot = x.source.slot();
    let json = ask_for(x, "channel_groups").await?;
    let list = list_of(&json)?;
    let kept = nonempty(visible(list, p.play_censored, loosely_one)?)?;
    let rows = rows_of(&kept)?;
    let (profile, now) = (p.profile, x.pace.now_ms());
    still(x, slot)?;
    let stored = on_db(x.db, move |c| {
        replace_genres(c, "channel", profile, &rows, now).map_err(missed_of)
    });
    stored.await?;
    Ok(Said {
        status: 200,
        body: format!("[{}]", kept.join(",")),
        then: Then::Nothing,
        changed: Changed {
            keys: Vec::new(),
            genres: true,
            channels: true,
        },
    })
}

/// refresh-channels.
async fn channels<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    p: &ProfileFacts,
) -> Result<Said, Missed> {
    let slot = x.source.slot();
    let json = ask_for(x, "channels").await?;
    let data = member(&json, "js")
        .and_then(|js| member(js, "data"))
        .filter(|data| is_list(data))
        .ok_or_else(|| broken("the answer is no list of channels"))?;
    let kept = nonempty(visible(data, p.play_censored, text_is_one)?)?;
    let rows = rows_of(&kept)?;
    let (profile, now) = (p.profile, x.pace.now_ms());
    still(x, slot)?;
    let stored = on_db(x.db, move |c| {
        replace_channels(c, profile, &rows, now).map_err(missed_of)
    });
    stored.await?;
    Ok(Said {
        status: 302,
        body: CHANNEL_LIST.to_string(),
        then: Then::Nothing,
        changed: Changed {
            keys: Vec::new(),
            genres: false,
            channels: true,
        },
    })
}

/// refresh-movie-groups.
async fn film_groups<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    p: &ProfileFacts,
) -> Result<Said, Missed> {
    let slot = x.source.slot();
    let json = ask_for(x, "movie_groups").await?;
    let list = list_of(&json)?;
    let kept = nonempty(visible(list, p.play_censored, loosely_one)?)?;
    let rows = rows_of(&kept)?;
    let (profile, now) = (p.profile, x.pace.now_ms());
    still(x, slot)?;
    let stored = on_db(x.db, move |c| {
        add_genres(c, FILMS, profile, &rows, now)?;
        remove(c, "vod_cats")?;
        Ok(())
    });
    stored.await?;
    Ok(Said {
        status: 200,
        body: format!("[{}]", kept.join(",")),
        then: Then::Films,
        changed: Changed {
            keys: vec!["vod_cats".to_string()],
            genres: true,
            channels: false,
        },
    })
}

/// refresh-series-groups: the portal's series are its own, or are among its films. Only an answer decides.
async fn series_groups<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    p: &ProfileFacts,
) -> Result<Said, Missed> {
    let slot = x.source.slot();
    let json = ask_for(x, "series_groups").await?;
    let Ok(list) = list_of(&json) else {
        return series_in_doubt(x, p, slot).await;
    };
    let all = entries(list, 0).into_iter().flatten().count();
    let kept = visible(list, p.play_censored, loosely_one)?;
    if kept.is_empty() && all > 0 {
        return Err(broken("every category of series is censored"));
    }
    let rows = rows_of(&kept)?;
    let (profile, now) = (p.profile, x.pace.now_ms());
    let is_native = !kept.is_empty();
    still(x, slot)?;
    let stored = on_db(x.db, move |c| {
        if is_native {
            add_genres(c, SHOWS, profile, &rows, now)?;
        }
        keep_source(c, slot, if is_native { "native" } else { "vod" }, now)?;
        remove(c, "series_cats")?;
        if is_native {
            return Ok(None);
        }
        Ok(Some(genres(c, SHOWS, profile)?))
    });
    let own = stored.await?;
    let changed = Changed {
        keys: vec![
            "series_cats".to_string(),
            profile_key("portal_series_source", slot),
        ],
        genres: is_native,
        channels: false,
    };
    Ok(match own {
        None => Said {
            status: 200,
            body: format!("[{}]", kept.join(",")),
            then: Then::Series,
            changed,
        },
        Some(own) => Said {
            status: 200,
            body: genres_json(&own),
            then: Then::Films,
            changed,
        },
    })
}

/// The portal gave a page, nothing or `false`: some do so always, others only now and then. No row is changed:
/// what is known of its series stays, and with nothing known they are looked for among the films (list_store.rs
/// native_series_source), as with "vod".
async fn series_in_doubt<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    p: &ProfileFacts,
    slot: u64,
) -> Result<Said, Missed> {
    crate::log(json!({ "event": "series_groups_no_list" }));
    still(x, slot)?;
    let profile = p.profile;
    let read = on_db(x.db, move |c| {
        let is_native = native_series_source(c, slot)?;
        Ok((is_native, genres(c, SHOWS, profile)?))
    });
    let (is_native, own) = read.await?;
    Ok(Said {
        status: 200,
        body: genres_json(&own),
        then: match is_native {
            Some(false) => Then::Films,
            _ => Then::Nothing,
        },
        changed: Changed::default(),
    })
}

// ---- what a profile's edit forgets ----

/// What Node's profile edit, delete and cache clear drop for a profile (profiles.ts, providerConfig.ts,
/// profileSlots.ts): its channels, categories and stored guide, in one transaction. The lists of titles stay.
pub fn forget_profile(c: &mut Connection, profile: i64) -> rusqlite::Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for table in ["channels", "genres", "epg_cache"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE profileId = ?1"),
            [profile],
        )?;
    }
    tx.commit()
}

/// What a profile that takes a new id range also drops (profileSlots.ts `slotFor`): the note that its guide
/// came empty. Whether there was one.
pub fn forget_empty_mark(c: &Connection, profile: i64) -> rusqlite::Result<bool> {
    let key = format!("epg_empty_{profile}");
    Ok(c.execute("DELETE FROM system_config WHERE key = ?1", [key])? > 0)
}

// ---- asking, reading, writing ----

/// The text of the provider's answer to `op`. Anything but an answer is an error, and no row is changed.
async fn ask_for<S: ListSource, P: Pace>(
    x: &Ctx<'_, S, P>,
    op: &'static str,
) -> Result<String, Missed> {
    let slot = x.source.slot();
    if slot == NO_SLOT {
        return Err(broken("no profile is asked now"));
    }
    match x.source.ask(op, json!({})).await {
        Reply::Ok(given) => {
            let other = given
                .slot
                .is_some_and(|s| u64::try_from(s).ok() != Some(slot));
            if other {
                return Err(Missed::Switched);
            }
            Ok(given.json)
        }
        Reply::Down => Err(Missed::Down),
        Reply::Failed(status) => Err(Missed::Failed(status)),
        Reply::Paused => Err(Missed::Paused),
    }
}

/// The profile was not switched while the answer was thought over.
fn still<S: ListSource, P: Pace>(x: &Ctx<'_, S, P>, slot: u64) -> Result<(), Missed> {
    if x.source.slot() == slot {
        Ok(())
    } else {
        Err(Missed::Switched)
    }
}

/// `answer.js`, which must be a list.
fn list_of(json: &str) -> Result<&str, Missed> {
    member(json, "js")
        .filter(|js| is_list(js))
        .ok_or_else(|| broken("the answer is no list"))
}

/// How a flag reads: Ok(true) drops the entry. An error: JavaScript's reading is not Rust's.
type Censored = fn(Js<'_>) -> Result<bool, &'static str>;

/// The entries that stay: all with `playCensored`, else those whose flag does not say censored. An entry that
/// is null is where Node's `ch.censored` throws.
fn visible(list: &str, play_censored: bool, is_censored: Censored) -> Result<Vec<&str>, Missed> {
    let mut kept = Vec::new();
    for at in entries(list, 0).into_iter().flatten() {
        let entry = &list[at];
        if !play_censored {
            let flag = of(Some(entry), "censored")?;
            if is_censored(flag).map_err(broken)? {
                continue;
            }
        }
        kept.push(entry);
    }
    Ok(kept)
}

/// An answer with nothing to store is none: Node would delete what is stored and store nothing.
fn nonempty(kept: Vec<&str>) -> Result<Vec<&str>, Missed> {
    if kept.is_empty() {
        return Err(broken("no entries to store"));
    }
    Ok(kept)
}

/// `value != 1` is false.
fn loosely_one(flag: Js<'_>) -> Result<bool, &'static str> {
    let Some(flag) = flag else {
        return Ok(false);
    };
    match flag.as_bytes().first() {
        Some(b'[' | b'{') => Err("a flag that is a list or an object"),
        Some(b'n' | b'f') => Ok(false),
        Some(b't') => Ok(true),
        _ => Ok(number(flag)? == 1.0),
    }
}

/// `String(value) === "1"`.
fn text_is_one(flag: Js<'_>) -> Result<bool, &'static str> {
    let Some(flag) = flag else {
        return Ok(false);
    };
    match flag.as_bytes().first() {
        Some(b'[' | b'{') => Err("a flag that is a list or an object"),
        Some(b'"') => Ok(plain_text(flag).as_deref() == Some("1")),
        Some(b't' | b'f' | b'n') => Ok(false),
        _ => Ok(number(flag)? == 1.0),
    }
}

/// `Number(value)` of a number or a text.
fn number(flag: &str) -> Result<f64, &'static str> {
    let text = template(Some(flag)).map_err(|_| "a flag that cannot be read")?;
    number_of(&text).map_err(|_| "a flag written in another base")
}

/// The entries as rows to store.
fn rows_of(kept: &[&str]) -> Result<Vec<Value>, Missed> {
    kept.iter()
        .map(|entry| serde_json::from_str(entry).map_err(|_| broken("an entry that is no JSON")))
        .collect()
}

fn missed_of(empty: Empty) -> Missed {
    match empty {
        Empty::Nothing => broken("an empty list"),
        Empty::Odd(odd) => broken(odd.0),
        Empty::Db(error) => error.into(),
    }
}

/// `XtreamCache.upsert` of `portal_series_source`: the mode as JSON, kept 30 days. No packing, and no
/// column the catalog's log watches.
fn keep_source(c: &Connection, slot: u64, mode: &str, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?1, ?2, ?3) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, expiresAt = excluded.expiresAt",
        params![
            profile_key("portal_series_source", slot),
            format!("\"{mode}\""),
            sequelize_date(now + SOURCE_KEPT_MS)
        ],
    )?;
    Ok(())
}

fn genres_json(genres: &[Genre]) -> String {
    let rows: Vec<String> = genres.iter().map(genre_json).collect();
    format!("[{}]", rows.join(","))
}

/// A category as `readGenres` gives it to JSON.stringify: the table's columns in their order.
fn genre_json(g: &Genre) -> String {
    let time = |t: &Option<String>| t.as_deref().map_or(Value::Null, Value::from);
    let profile = g.profile_id.map_or(Value::Null, Value::from);
    format!(
        r#"{{"id":{},"title":{},"number":{},"alias":{},"censored":{},"type":{},"profileId":{},"createdAt":{},"updatedAt":{}}}"#,
        Value::from(g.id.as_str()),
        g.title,
        g.number,
        g.alias,
        g.censored,
        Value::from(g.kind.as_str()),
        profile,
        time(&g.created_at),
        time(&g.updated_at)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list_store::{read as stored_read, write};
    use crate::list_warm::tests::{START, Say, World};

    fn recorded() -> Value {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("list-routes.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn table(c: &Connection, sql: &str) -> Value {
        let mut statement = c.prepare(sql).unwrap();
        let names: Vec<String> = statement.column_names().map(|n| n.to_string()).collect();
        let mut rows = statement.query([]).unwrap();
        let mut out = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let mut fields = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                let value = match row.get(i).unwrap() {
                    rusqlite::types::Value::Null => Value::Null,
                    rusqlite::types::Value::Integer(n) => n.into(),
                    rusqlite::types::Value::Real(n) => n.into(),
                    rusqlite::types::Value::Text(text) => text.into(),
                    rusqlite::types::Value::Blob(_) => "bytes".into(),
                };
                fields.insert(name.clone(), value);
            }
            out.push(Value::Object(fields));
        }
        out.into()
    }

    fn rows(world: &World) -> Value {
        let c = world.conn();
        let keys = table(&c, "SELECT key, expiresAt FROM xtream_cache ORDER BY key");
        let lists = keys.as_array().unwrap().iter().map(|row| {
            let text = world.text(row["key"].as_str().unwrap());
            json!([row["key"], text, row["expiresAt"]])
        });
        json!({
            "genres": table(&c, "SELECT * FROM genres ORDER BY id"),
            "channels": table(&c, "SELECT * FROM channels ORDER BY id"),
            "lists": lists.collect::<Vec<Value>>(),
        })
    }

    /// Replaces what the tables hold with `state`.
    fn fill(world: &World, state: &Value) {
        let c = world.conn();
        for table in ["genres", "channels", "xtream_cache"] {
            c.execute(&format!("DELETE FROM {table}"), []).unwrap();
        }
        for (table, rows) in [
            ("genres", &state["genres"]),
            ("channels", &state["channels"]),
        ] {
            for row in rows.as_array().unwrap() {
                let fields = row.as_object().unwrap();
                let names: Vec<&String> = fields.keys().collect();
                let marks: Vec<String> = (1..=names.len()).map(|i| format!("?{i}")).collect();
                let sql = format!(
                    "INSERT INTO {table} ({}) VALUES ({})",
                    names
                        .iter()
                        .map(|n| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    marks.join(", ")
                );
                let values: Vec<rusqlite::types::Value> = fields
                    .values()
                    .map(|v| match v {
                        Value::Null => rusqlite::types::Value::Null,
                        Value::Number(n) if n.is_i64() => n.as_i64().unwrap().into(),
                        Value::Number(n) => n.as_f64().unwrap().into(),
                        Value::String(s) => s.clone().into(),
                        _ => panic!("a value of another kind"),
                    })
                    .collect();
                c.execute(&sql, rusqlite::params_from_iter(values)).unwrap();
            }
        }
        for list in state["lists"].as_array().unwrap() {
            let text = |i: usize| list[i].as_str().unwrap();
            write(&c, text(0), text(1), START).unwrap();
            c.execute(
                "UPDATE xtream_cache SET expiresAt = ?2 WHERE key = ?1",
                [text(0), text(2)],
            )
            .unwrap();
        }
    }

    fn asked_of(route: &str) -> Asked {
        read(&Method::GET, &format!("/api/v2/{route}"), None).unwrap()
    }

    fn then_of(name: &str) -> Then {
        match name {
            "films" => Then::Films,
            "series" => Then::Series,
            _ => Then::Nothing,
        }
    }

    fn reply_of(reply: &Value) -> Say {
        if let Some(text) = reply["ok"].as_str() {
            Say::Ok(text.to_string())
        } else if reply["down"] == true {
            Say::Down
        } else {
            Say::Failed(reply["failed"].as_u64().map(|n| n as u16))
        }
    }

    async fn run(world: &World, route: &str, reply: &Value, p: &ProfileFacts) -> Said {
        let say = reply_of(reply);
        world.answer(move |_, _, _| say.clone());
        answer(asked_of(route), &world.ctx(), p).await
    }

    #[test]
    fn only_the_four_routes_are_read() {
        for (path, want) in [
            (GROUPS, Some(Asked::Groups)),
            (CHANNELS, Some(Asked::Channels)),
            (FILM_GROUPS, Some(Asked::FilmGroups)),
            (SERIES_GROUPS, Some(Asked::SeriesGroups)),
            ("/api/v2/refresh-series", None),
            ("/api/v2/refresh-groups/", None),
            ("/api/v2/groups", None),
        ] {
            assert_eq!(read(&Method::GET, path, None), want, "{path}");
            // Node looks at no part of the query.
            assert_eq!(read(&Method::GET, path, Some("a=1")), want, "{path}?");
            assert_eq!(read(&Method::POST, path, None), None, "{path} posted");
        }
    }

    #[tokio::test]
    async fn answers_match_nodes_routes() {
        let all = recorded();
        let mut steps = 0;
        for case in all["cases"].as_array().unwrap() {
            let world = World::new();
            world.slot.store(
                case["slot"].as_u64().unwrap(),
                std::sync::atomic::Ordering::SeqCst,
            );
            let p = ProfileFacts {
                profile: case["profile"].as_i64(),
                play_censored: case["playCensored"] == true,
            };
            for step in case["steps"].as_array().unwrap() {
                let name = format!("{} / {}", case["name"], step["route"]);
                // Node's rows after a step that Rust does otherwise are not Rust's.
                fill(&world, &step["start"]);
                let at = step["at"].as_u64().unwrap();
                world.now.store(at, std::sync::atomic::Ordering::SeqCst);
                let said = run(&world, step["route"].as_str().unwrap(), &step["reply"], &p).await;
                let rust = &step["rust"];
                let (status, then) = if rust.is_null() {
                    (
                        step["status"].as_u64().unwrap(),
                        step["then"].as_str().unwrap(),
                    )
                } else {
                    let then = rust["then"]
                        .as_str()
                        .unwrap_or(step["then"].as_str().unwrap());
                    (rust["status"].as_u64().unwrap(), then)
                };
                assert_eq!(u64::from(said.status), status, "{name}: status");
                assert_eq!(said.then, then_of(then), "{name}: warm-up");
                let body = if rust.is_null() {
                    &step["body"]
                } else {
                    &rust["body"]
                };
                if let Some(body) = body.as_str() {
                    assert_eq!(said.body, body, "{name}: body");
                }
                let want = if rust["same"] == true {
                    &step["start"]
                } else {
                    &step["after"]
                };
                assert_eq!(&rows(&world), want, "{name}: rows");
                steps += 1;
            }
        }
        assert_eq!(steps, 55);
    }

    fn seeded() -> World {
        let world = World::new();
        let state = json!({
            "genres": [{"id": "1_channel_1", "title": "Old", "number": 1, "alias": "old", "censored": 0,
                "type": "channel", "profileId": 1, "createdAt": "2026-12-22 09:00:00.000 +00:00", "updatedAt": "2026-12-22 09:00:00.000 +00:00"}],
            "channels": [{"id": "1_10", "name": "Old", "cmd": "c", "logo": "", "tv_genre_id": "1", "censored": "0",
                "number": 1, "profileId": 1, "createdAt": "2026-12-22 09:00:00.000 +00:00", "updatedAt": "2026-12-22 09:00:00.000 +00:00"}],
            "lists": [["portal_series_source", "\"native\"", "2027-01-01 00:00:00.000 +00:00"]],
        });
        fill(&world, &state);
        world
    }

    /// Every way a question can end without a list: nothing may change, and the mode is not stored.
    #[tokio::test]
    async fn an_answer_that_is_none_changes_no_row() {
        let p = ProfileFacts {
            profile: Some(1),
            play_censored: false,
        };
        for route in [
            "refresh-groups",
            "refresh-channels",
            "refresh-movie-groups",
            "refresh-series-groups",
        ] {
            for reply in [
                json!({ "down": true }),
                json!({ "failed": 500 }),
                json!({ "failed": null }),
                json!({ "ok": "null" }),
                json!({ "ok": "{\"js\":null}" }),
                json!({ "ok": "{\"js\":[]}" }),
                json!({ "ok": "{\"js\":{\"data\":[]}}" }),
            ] {
                let world = seeded();
                let before = rows(&world);
                let said = run(&world, route, &reply, &p).await;
                let is_vod = route == "refresh-series-groups" && reply["ok"] == "{\"js\":[]}";
                if is_vod {
                    // An answer that is a list without entries is the one that says "not native".
                    assert_eq!(said.status, 200, "{route} {reply}");
                    assert_eq!(
                        world.text("portal_series_source").as_deref(),
                        Some("\"vod\"")
                    );
                    continue;
                }
                // No list of series: what is known stays, and whoever asked sees no error.
                let is_in_doubt = route == "refresh-series-groups" && reply["ok"].is_string();
                let status = if is_in_doubt { 200 } else { 500 };
                assert_eq!(said.status, status, "{route} {reply}");
                assert_eq!(said.then, Then::Nothing, "{route} {reply}");
                assert_eq!(rows(&world), before, "{route} {reply}");
            }
        }
    }

    /// A portal that never gives a list of series: they are looked for among the films, whether that is stored or not.
    #[tokio::test]
    async fn no_list_of_series_decides_nothing() {
        let p = ProfileFacts {
            profile: Some(1),
            play_censored: false,
        };
        for source in [None, Some("\"vod\"")] {
            let world = World::new();
            if let Some(source) = source {
                write(&world.conn(), "portal_series_source", source, START).unwrap();
            }
            let before = rows(&world);
            let reply = json!({ "ok": "{\"js\":null}" });
            let said = run(&world, "refresh-series-groups", &reply, &p).await;
            assert_eq!((said.status, said.then), (200, Then::Films), "{source:?}");
            assert_eq!(said.body, "[]");
            assert_eq!(said.changed, Changed::default());
            assert_eq!(rows(&world), before, "{source:?}");
        }
    }

    #[tokio::test]
    async fn a_paused_sign_in_and_a_switched_profile_store_nothing() {
        let p = ProfileFacts {
            profile: Some(1),
            play_censored: false,
        };
        let world = seeded();
        let before = rows(&world);
        world.answer(|_, _, _| Say::Paused);
        let said = answer(Asked::SeriesGroups, &world.ctx(), &p).await;
        assert_eq!(said.status, 500);
        assert_eq!(rows(&world), before);
        let one = r#"{"js":[{"id":"1","title":"A","censored":"0"}]}"#.to_string();
        world.answer(move |_, _, _| Say::Ok(one.clone()));
        // A question asked with no profile to ask for is none.
        world
            .slot
            .store(NO_SLOT, std::sync::atomic::Ordering::SeqCst);
        let said = answer(Asked::Groups, &world.ctx(), &p).await;
        assert_eq!(said.status, 500);
        assert_eq!(rows(&world), before);
    }

    #[tokio::test]
    async fn a_route_that_is_running_is_not_run_again() {
        let p = ProfileFacts {
            profile: Some(1),
            play_censored: false,
        };
        let world = seeded();
        let ctx = world.ctx();
        let _turn = ctx.turns.take("route_groups").unwrap();
        let said = answer(Asked::Groups, &ctx, &p).await;
        assert_eq!(said.status, 409);
        assert!(world.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_profile_edit_forgets_its_channels_categories_and_guide_only() {
        let world = seeded();
        let mut c = world.conn();
        let at = "2026-12-22 09:00:00.000 +00:00";
        c.execute(
            "INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?1, '[]', 1, ?1, ?1), (?1, '[]', 2, ?1, ?1)",
            [at],
        )
        .unwrap();
        c.execute(
            "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('epg_empty_1', '1', ?1, ?1)",
            [at],
        )
        .unwrap();
        write(&c, "vod_streams_1", "[]", START).unwrap();
        forget_profile(&mut c, 1).unwrap();
        let count = |table: &str, profile: i64| -> i64 {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE profileId = ?1");
            c.query_row(&sql, [profile], |r| r.get(0)).unwrap()
        };
        assert_eq!(
            (
                count("channels", 1),
                count("genres", 1),
                count("epg_cache", 1)
            ),
            (0, 0, 0)
        );
        assert_eq!(count("epg_cache", 2), 1);
        assert!(stored_read(&c, "vod_streams_1").unwrap().is_some());
        assert!(forget_empty_mark(&c, 1).unwrap());
        assert!(!forget_empty_mark(&c, 1).unwrap());
    }

    #[test]
    fn flags_are_read_as_javascript_reads_them() {
        for (flag, loose, text) in [
            (None, Ok(false), Ok(false)),
            (Some("1"), Ok(true), Ok(true)),
            (Some("0"), Ok(false), Ok(false)),
            (Some("\"1\""), Ok(true), Ok(true)),
            (Some("\"01\""), Ok(true), Ok(false)),
            (Some("\" 1 \""), Ok(true), Ok(false)),
            (Some("\"\""), Ok(false), Ok(false)),
            (Some("true"), Ok(true), Ok(false)),
            (Some("false"), Ok(false), Ok(false)),
            (Some("null"), Ok(false), Ok(false)),
            (Some("1.5"), Ok(false), Ok(false)),
            (Some("\"yes\""), Ok(false), Ok(false)),
            (Some("\"0x1\""), Err(()), Ok(false)),
            (Some("[1]"), Err(()), Err(())),
            (Some("{}"), Err(()), Err(())),
        ] {
            assert_eq!(loosely_one(flag).map_err(|_| ()), loose, "{flag:?} loosely");
            assert_eq!(text_is_one(flag).map_err(|_| ()), text, "{flag:?} as text");
        }
    }
}
