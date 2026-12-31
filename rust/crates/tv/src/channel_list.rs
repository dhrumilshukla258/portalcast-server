//! The Live TV channels (GET /api/v2/channels, src/routes/stalkerV2/channels.ts and mapChannel in
//! shared.ts): every channel of the active profile with the admin's changes, by name, each with a
//! link of the viewer's own. rust/tests/cases/channel-list.json is recorded from Node's route.
//!
//! What is kept
//! - One list for everyone (`List`): its JSON with holes where the server's address and the links
//!   go, and each channel's details, which all viewers' links share. It is made again only when the
//!   channels, the categories, the admin's changes or the settings it depends on have changed; a
//!   request looks at the tables only when something was written to the database at all.
//! - Per viewer and network, the links (`Links`): asked again within `KEEP_MS`, a viewer gets the same
//!   ones, and the packed answer as it was sent. After a change only channels that are new, renamed
//!   or moved get new links. Node keeps one set per viewer for all networks; a link then stops
//!   working where another network used it first (stream_tokens.rs), so here each network has its own.
//! - The list, the viewers' sets and the making of one viewer's links are locked apart: a list is
//!   built once while others wait for it, and one viewer's new links keep nobody else waiting.
//! - A link lives 6 hours without use, so one given out from here has at least 2 hours left, as in Node.
//!
//! The links are `mint`ed, not `mint_or_reuse`d: a reused one keeps its first details (an old name),
//! two channels with one address would share it, and the live route's own links to the same address
//! would be given out as the channel's.
//!
//! Left to Node (Err, with the reason): no channels yet (it redirects to the refresh), a name whose
//! place is not known (channel_order.rs), values Node writes another way, and everything while Node
//! does not take links made here.

use crate::api::{self, Stamp};
use crate::body::Body;
use crate::catalog_groups::{active_profile, strip_id, truthy};
use crate::catalog_page::{ImageCtx, json_str, proxied_image_url};
use crate::channel_order::{nearest_key, sort_key};
use crate::secret::Secret;
use crate::stream_tokens::{ItemType, Kind, Meta, Resolve, StreamTokens, Token, network_of};
use crate::time::is_within;
use crate::upstream::{Facts, Place, host_key};
use crate::web_app::{Encoding, compress};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
pub use portalcast_net::outcome::viewer_label;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub use portalcast_net::outcome::CHANNELS_PATH as PATH;
/// How long a viewer gets the same links (shared.ts CACHE_DURATION_MS).
const KEEP_MS: u64 = 4 * 60 * 60 * 1000;
/// Sets of links one viewer can have, and all viewers together. One more puts out the oldest, whose
/// links stay valid as long as they are used (stream_tokens.rs).
const NETWORKS_MAX: usize = 4;
const SETS_MAX: usize = 128;
/// Whole new sets one viewer gets in an hour. Past them (an address that keeps changing) they get
/// their newest set, as Node's one set for all networks.
const NEW_SETS_AN_HOUR: u32 = 8;
const HOUR_MS: u64 = 60 * 60 * 1000;
/// Packed answers kept, of all viewers together.
const SENT_MAX: usize = 24 * 1024 * 1024;
/// imageFetch.ts LONGEST_ADDRESS.
const LONGEST_ADDRESS: usize = 2900;
const MAX_SAFE: i64 = (1 << 53) - 1;

/// Why a request is left to Node.
type Left = &'static str;

/// Whether this is the route. Node looks at no part of the query (the TV adds `v`).
pub fn is_asked(method: &Method, path: &str) -> bool {
    *method == Method::GET && path == PATH
}

/// What an answer needs besides the database.
pub struct Ctx<'a> {
    /// `viewer_label` of the signed-in caller.
    pub viewer: &'a str,
    /// Their address (Security::client_ip).
    pub ip: &'a str,
    /// catalog_route::origin.
    pub origin: &'a str,
    pub secret: &'a Secret,
    /// Setting imageCacheGb > 0.
    pub image_cache: bool,
    /// The stamp's `is_portal`, `context_path`, `channel_groups` and `upstream`.
    pub is_portal: bool,
    pub context_path: &'a str,
    pub groups: &'a [Value],
    pub upstream: &'a Facts,
    /// Node takes part in the links: it plays what is made here.
    pub links_work: bool,
    pub now_ms: u64,
}

/// A table's rows, as far as a write changes them: how many, the latest change, which.
type Print = (i64, Sql, f64);

/// Everything the list is made from.
#[derive(Clone, PartialEq)]
struct Basis {
    profile: Option<i64>,
    image_cache: bool,
    is_portal: bool,
    context_path: String,
    groups: Vec<Value>,
    provider: Option<Place>,
    /// channels, genres, genre_overrides, content_overrides.
    tables: [Print; 4],
}

impl Basis {
    /// Whether this request asks for the same, the database aside.
    fn suits(&self, ctx: &Ctx) -> bool {
        self.image_cache == ctx.image_cache
            && self.is_portal == ctx.is_portal
            && self.context_path == ctx.context_path
            && self.groups == ctx.groups
            && self.provider == ctx.upstream.provider
    }
}

/// Each channel's details. Kept with a viewer's links, which must not keep the text of an old list.
type Details = Arc<[Arc<Meta>]>;

#[derive(Clone, Copy)]
enum Hole {
    Origin,
    Link,
}

/// The channels as sent, without what differs from one viewer to the next.
struct List {
    /// What each channel's link stands for, in the order of the `Link` holes.
    channels: Details,
    text: String,
    /// Where in `text` something goes, in order.
    holes: Vec<(usize, Hole)>,
}

impl List {
    fn hole(&mut self, what: Hole) {
        self.holes.push((self.text.len(), what));
    }

    fn json(&self, origin: &str, links: &[Token]) -> String {
        let origin = json_str(origin);
        let origin = origin.trim_matches('"');
        let room = self.text.len() + self.holes.len() * origin.len().max(32);
        let mut out = String::with_capacity(room);
        let (mut from, mut links) = (0, links.iter());
        for (at, what) in &self.holes {
            out.push_str(&self.text[from..*at]);
            from = *at;
            match what {
                Hole::Origin => out.push_str(origin),
                Hole::Link => out.push_str(&links.next().map(Token::hex).unwrap_or_default()),
            }
        }
        out.push_str(&self.text[from..]);
        out
    }
}

/// A viewer's links on one network.
#[derive(Clone)]
struct Links {
    channels: Details,
    /// One per channel.
    tokens: Arc<[Token]>,
    /// When the oldest of them was made.
    made_at: u64,
    /// The packed answer, per server address.
    sent: Vec<(String, Bytes)>,
}

type Viewer = (String, Option<Arc<str>>);

/// What a request is answered from.
struct Given {
    list: Arc<List>,
    tokens: Arc<[Token]>,
    /// The packed answer, when it was sent before.
    sent: Option<Bytes>,
}

/// Where the list comes from.
#[derive(Default)]
struct Source {
    conn: Option<Connection>,
    /// SQLite's count of others' writes when the tables were last looked at.
    looked_at: Option<i64>,
    from: Option<Basis>,
    list: Option<Result<Arc<List>, Left>>,
    /// The details of the last list there was: a refresh empties the table for a moment.
    last: Option<Details>,
}

#[derive(Default)]
struct Viewers {
    sets: HashMap<Viewer, Links>,
    /// Held by the request that makes a viewer's links; the same viewer's others wait for them.
    turns: HashMap<Viewer, Arc<Mutex<()>>>,
    /// By viewer label: since when, and how many whole sets were made for them.
    new_sets: HashMap<String, (u64, u32)>,
}

/// Locked in this order: a viewer's turn, then `source` or `viewers`, never both of those.
pub struct Channels {
    database: PathBuf,
    source: Mutex<Source>,
    viewers: Mutex<Viewers>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What is held, for a log line.
pub struct Counts {
    pub channels: usize,
    pub list_bytes: usize,
    pub sets: usize,
    pub sent_bytes: usize,
}

impl Channels {
    pub fn new(database: PathBuf) -> Channels {
        Channels {
            database,
            source: Mutex::default(),
            viewers: Mutex::default(),
        }
    }

    pub fn counts(&self) -> Counts {
        let (channels, list_bytes) = match &lock(&self.source).list {
            Some(Ok(list)) => (list.channels.len(), list.text.len()),
            _ => (0, 0),
        };
        let viewers = lock(&self.viewers);
        Counts {
            channels,
            list_bytes,
            sets: viewers.sets.len(),
            sent_bytes: viewers.sets.values().map(sent_bytes).sum(),
        }
    }

    /// Forgets the sets of viewers who did not come back; with `StreamTokens::sweep`.
    pub fn sweep(&self, now_ms: u64) {
        let mut viewers = lock(&self.viewers);
        viewers.sets.retain(|_, links| links.is_fresh(now_ms));
        viewers.turns.retain(|_, turn| Arc::strong_count(turn) > 1);
        viewers
            .new_sets
            .retain(|_, (since, _)| is_within(now_ms, *since, HOUR_MS));
    }

    fn current(&self, ctx: &Ctx) -> Result<Arc<List>, Left> {
        lock(&self.source).current(&self.database, ctx)
    }

    /// The answer; reads the database and may pack megabytes, so on a blocking thread.
    pub fn answer(
        &self,
        http: &api::Asked,
        stamp: Option<&Stamp>,
        ctx: &Ctx,
        tokens: &StreamTokens,
    ) -> Result<Response<Body>, Left> {
        if !ctx.links_work {
            return Err("links_in_node");
        }
        // hapi cuts ranges itself.
        if http.headers.contains_key(header::RANGE) || http.headers.contains_key(header::IF_RANGE) {
            return Err("range");
        }
        let gzip = accepts_gzip(http.headers).ok_or("odd_header")?;
        let viewer: Viewer = (ctx.viewer.to_string(), network_of(ctx.ip));
        let Given {
            list,
            tokens: links,
            sent,
        } = self.links(&viewer, ctx, tokens)?;
        if !gzip {
            // hapi packs it itself for a client that takes only deflate.
            let json = list.json(ctx.origin, &links);
            return Ok(api::answer(http, stamp, StatusCode::OK, json));
        }
        let packed = match sent {
            Some(packed) => packed,
            None => {
                let json = list.json(ctx.origin, &links);
                let packed = compress(json.as_bytes(), Encoding::Gzip);
                self.keep_sent(&viewer, &links, ctx.origin, &packed);
                packed
            }
        };
        Ok(gzip_answer(http, stamp, packed))
    }

    /// The list now and this viewer's links for it, made where they have none.
    fn links(&self, viewer: &Viewer, ctx: &Ctx, tokens: &StreamTokens) -> Result<Given, Left> {
        let list = self.current(ctx)?;
        // An admin ended this viewer's links since (stream_tokens.rs `end_viewer`): all of them at once.
        lock(&self.viewers).sets.retain(|(whose, _), links| {
            *whose != viewer.0 || links.tokens.first().is_none_or(|t| tokens.is_held(t))
        });
        if let Some(given) = lock(&self.viewers).given(viewer, &list, ctx) {
            return Ok(given);
        }
        let turn = lock(&self.viewers)
            .turns
            .entry(viewer.clone())
            .or_default()
            .clone();
        let made = {
            let _turn = lock(&turn);
            self.make_links(viewer, ctx, tokens)
        };
        let mut viewers = lock(&self.viewers);
        // Nobody else waits for it: the map's and this one.
        if viewers
            .turns
            .get(viewer)
            .is_some_and(|held| Arc::ptr_eq(held, &turn) && Arc::strong_count(held) == 2)
        {
            viewers.turns.remove(viewer);
        }
        drop(turn); // before another counts
        made
    }

    /// Makes the links this viewer does not have, in their turn.
    fn make_links(&self, viewer: &Viewer, ctx: &Ctx, tokens: &StreamTokens) -> Result<Given, Left> {
        // Both may be others after the wait.
        let list = self.current(ctx)?;
        let before = {
            let mut viewers = lock(&self.viewers);
            if let Some(given) = viewers.given(viewer, &list, ctx) {
                return Ok(given);
            }
            let links = viewers.sets.get(viewer);
            let links = links.filter(|l| l.is_fresh(ctx.now_ms)).cloned();
            if links.is_none()
                && !viewers.may_have_new(&viewer.0, ctx.now_ms)
                && let Some(newest) = viewers.newest_of(&viewer.0)
                && let Some(given) = viewers.given(&newest, &list, ctx)
            {
                return Ok(given);
            }
            links
        };
        // Unchanged channels keep their details from one list to the next (`make`), and so their link.
        let known: HashMap<*const Meta, Token> = before
            .iter()
            .flat_map(|l| {
                l.channels
                    .iter()
                    .map(Arc::as_ptr)
                    .zip(l.tokens.iter().copied())
            })
            .collect();
        let link_of = |meta: &Arc<Meta>| known.get(&Arc::as_ptr(meta)).copied();
        let new: Vec<&Arc<Meta>> = list
            .channels
            .iter()
            .filter(|meta| link_of(meta).is_none())
            .collect();
        let mut new = tokens
            .mint_channels(ctx.viewer, &new, ctx.now_ms)
            .into_iter();
        let made: Arc<[Token]> = list
            .channels
            .iter()
            .filter_map(|meta| link_of(meta).or_else(|| new.next()))
            .collect();
        let links = Links {
            channels: list.channels.clone(),
            tokens: made.clone(),
            made_at: before.map_or(ctx.now_ms, |l| l.made_at),
            sent: Vec::new(),
        };
        lock(&self.viewers).insert(viewer, links, ctx.now_ms);
        Ok(Given {
            list,
            tokens: made,
            sent: None,
        })
    }

    fn keep_sent(&self, viewer: &Viewer, tokens: &Arc<[Token]>, origin: &str, packed: &Bytes) {
        let mut viewers = lock(&self.viewers);
        let all: usize = viewers.sets.values().map(sent_bytes).sum();
        if all + packed.len() > SENT_MAX {
            for links in viewers.sets.values_mut() {
                links.sent.clear();
            }
        }
        // The links may be others by now.
        if let Some(links) = viewers.sets.get_mut(viewer)
            && Arc::ptr_eq(&links.tokens, tokens)
            && links.sent.iter().all(|(o, _)| o != origin)
        {
            // The home address and the public one.
            links.sent.truncate(1);
            links.sent.insert(0, (origin.to_string(), packed.clone()));
        }
    }
}

fn sent_bytes(links: &Links) -> usize {
    links.sent.iter().map(|(_, packed)| packed.len()).sum()
}

impl Links {
    fn is_fresh(&self, now_ms: u64) -> bool {
        is_within(now_ms, self.made_at, KEEP_MS)
    }
}

impl Viewers {
    /// Counts a whole new set for this viewer; false when they had theirs for the hour.
    fn may_have_new(&mut self, label: &str, now_ms: u64) -> bool {
        let (since, made) = self
            .new_sets
            .entry(label.to_string())
            .or_insert((now_ms, 0));
        if !is_within(now_ms, *since, HOUR_MS) {
            (*since, *made) = (now_ms, 0);
        }
        *made = made.saturating_add(1);
        *made <= NEW_SETS_AN_HOUR
    }

    fn newest_of(&self, label: &str) -> Option<Viewer> {
        let theirs = self.sets.iter().filter(|((whose, _), _)| *whose == label);
        let newest = theirs.max_by_key(|(_, links)| links.made_at);
        newest.map(|(viewer, _)| viewer.clone())
    }

    /// The viewer's links when they are for this very list.
    fn given(&self, viewer: &Viewer, list: &Arc<List>, ctx: &Ctx) -> Option<Given> {
        let links = self.sets.get(viewer)?;
        if !links.is_fresh(ctx.now_ms) || !Arc::ptr_eq(&links.channels, &list.channels) {
            return None;
        }
        let sent = links.sent.iter().find(|(o, _)| o == ctx.origin);
        Some(Given {
            list: list.clone(),
            tokens: links.tokens.clone(),
            sent: sent.map(|(_, packed)| packed.clone()),
        })
    }

    fn insert(&mut self, viewer: &Viewer, links: Links, now_ms: u64) {
        self.sets.remove(viewer);
        self.sets.retain(|_, l| l.is_fresh(now_ms));
        self.make_room(NETWORKS_MAX, |(whose, _)| *whose == viewer.0);
        self.make_room(SETS_MAX, |_| true);
        self.sets.insert(viewer.clone(), links);
    }

    /// Room for one more among these: the oldest go.
    fn make_room(&mut self, most: usize, among: impl Fn(&Viewer) -> bool) {
        while self.sets.keys().filter(|v| among(v)).count() >= most {
            let sets = self.sets.iter().filter(|(v, _)| among(v));
            let oldest = sets.min_by_key(|(_, l)| l.made_at).map(|(v, _)| v.clone());
            let Some(oldest) = oldest else { return };
            self.sets.remove(&oldest);
        }
    }
}

impl Source {
    /// The list as the database is now.
    fn current(&mut self, database: &Path, ctx: &Ctx) -> Result<Arc<List>, Left> {
        let list = self.look(database, ctx);
        if matches!(list, Err("database")) {
            self.conn = None; // opened again the next time
        }
        list
    }

    fn look(&mut self, database: &Path, ctx: &Ctx) -> Result<Arc<List>, Left> {
        if self.conn.is_none() {
            let conn = crate::db::open(database).map_err(|_| "database")?;
            // A few MB of rows, read rarely.
            conn.execute_batch("PRAGMA cache_size=-2048")
                .map_err(|_| "database")?;
            self.conn = Some(conn);
            self.looked_at = None;
        }
        let conn = self.conn.as_ref().ok_or("database")?;
        // Read first: a write after it is seen the next time.
        let version: i64 = conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .map_err(|_| "database")?;
        if self.looked_at == Some(version)
            && let (Some(from), Some(list)) = (&self.from, &self.list)
            && from.suits(ctx)
        {
            return list.clone();
        }
        // One read transaction: everything is from the same moment.
        let tx = conn.unchecked_transaction().map_err(|_| "database")?;
        let profile = active_profile(&tx).ok_or("database")?;
        let from = Basis {
            profile,
            image_cache: ctx.image_cache,
            is_portal: ctx.is_portal,
            context_path: ctx.context_path.to_string(),
            groups: ctx.groups.to_vec(),
            provider: ctx.upstream.provider.clone(),
            tables: prints(&tx, profile).map_err(|_| "database")?,
        };
        if self.from.as_ref() != Some(&from) || self.list.is_none() {
            let before = match &self.list {
                Some(Ok(list)) => Some(list.channels.clone()),
                _ => self.last.clone(),
            };
            let made = make(&tx, &from, ctx.secret, before.as_deref().unwrap_or(&[]));
            drop(tx);
            self.keep(from, before, made)?;
        }
        self.looked_at = Some(version);
        self.list.clone().ok_or("database")?
    }

    /// Keeps what was made, also that Node has to answer. A failed read says nothing about the
    /// channels: it is not kept, and the next request tries again.
    fn keep(
        &mut self,
        from: Basis,
        before: Option<Details>,
        made: Result<List, Left>,
    ) -> Result<(), Left> {
        if matches!(made, Err("database")) {
            return Err("database");
        }
        self.last = if made.is_ok() { None } else { before };
        self.list = Some(made.map(Arc::new));
        self.from = Some(from);
        Ok(())
    }
}

/// Why rows were not read: SQLite failed, for now; or a value is of a form not read here.
fn failed(error: rusqlite::Error) -> Left {
    match error {
        rusqlite::Error::SqliteFailure(..) => "database",
        _ => "odd_value",
    }
}

/// Keys of `kind` rows in the override tables: `prefix_` up to the next character.
fn keys_of(prefix: &str) -> [String; 2] {
    [format!("{prefix}_"), format!("{prefix}`")]
}

fn prints(conn: &Connection, profile: Option<i64>) -> rusqlite::Result<[Print; 4]> {
    const WHAT: &str = "SELECT COUNT(*), MAX(updatedAt), TOTAL(rowid) FROM";
    let read =
        |r: &rusqlite::Row| -> rusqlite::Result<Print> { Ok((r.get(0)?, r.get(1)?, r.get(2)?)) };
    let [from, to] = keys_of("channel");
    Ok([
        match profile {
            Some(p) => {
                conn.query_row(&format!("{WHAT} channels WHERE profileId = ?1"), [p], read)?
            }
            None => conn.query_row(&format!("{WHAT} channels"), [], read)?,
        },
        conn.query_row(&format!("{WHAT} genres WHERE type = 'channel'"), [], read)?,
        conn.query_row(&format!("{WHAT} genre_overrides"), [], read)?,
        conn.query_row(
            &format!("{WHAT} content_overrides WHERE item_key >= ?1 AND item_key < ?2"),
            [from, to],
            read,
        )?,
    ])
}

/// A stored value as Node's raw row gives it to JSON.stringify.
fn json(value: &Sql) -> Result<String, Left> {
    match value {
        Sql::Null => Ok("null".into()),
        Sql::Integer(n) if (-MAX_SAFE..=MAX_SAFE).contains(n) => Ok(n.to_string()),
        Sql::Text(text) => Ok(json_str(text)),
        _ => Err("odd_value"),
    }
}

/// Text or nothing; anything else is Node's.
fn text(value: Sql) -> Result<Option<String>, Left> {
    match value {
        Sql::Null => Ok(None),
        Sql::Text(text) => Ok(Some(text)),
        _ => Err("odd_value"),
    }
}

/// storage.ts readChannels: `id.replace(/^\d+_/, "")`.
fn own_id(id: &str) -> &str {
    let digits = id.bytes().take_while(u8::is_ascii_digit).count();
    id[digits..]
        .strip_prefix('_')
        .filter(|_| digits > 0)
        .unwrap_or(id)
}

/// The categories a channel can be in: its title as the provider has it (what the config's groups
/// name, also when the admin renamed it), and which are shown.
struct Categories {
    titles: HashMap<String, Option<Arc<str>>>,
    visible: HashSet<String>,
}

/// readGenres and applyGenreOverrides, as far as channels need them.
fn categories(conn: &Connection, profile: Option<i64>) -> Result<Categories, Left> {
    let mut titles = HashMap::new();
    let mut statement = conn
        .prepare("SELECT id, title FROM genres WHERE type = 'channel' AND (?1 IS NULL OR profileId = ?1) ORDER BY rowid")
        .map_err(failed)?;
    let rows = statement
        .query_map(params![profile], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Sql>(1)?))
        })
        .map_err(failed)?;
    for row in rows {
        let (id, title) = row.map_err(failed)?;
        let title = text(title)?.map(Arc::from);
        titles.insert(strip_id(&id, "channel").to_string(), title);
    }

    // Per category the profile's own row, else the older one for every profile; the admin's own
    // categories are shown whatever else is said about their id.
    let mut hidden: HashMap<String, (bool, bool)> = HashMap::new();
    let mut virtuals = Vec::new();
    let own = profile.map(|p| format!("p{p}:channel_"));
    let mut statement = conn
        .prepare("SELECT genre_key, hidden, virtual FROM genre_overrides ORDER BY rowid")
        .map_err(failed)?;
    let rows = statement
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Sql>(1)?,
                r.get::<_, Sql>(2)?,
            ))
        })
        .map_err(failed)?;
    for row in rows {
        let (key, is_hidden, is_virtual) = row.map_err(failed)?;
        let (id, is_own) = match own.as_deref().and_then(|p| key.strip_prefix(p)) {
            Some(id) => (id, true),
            None => match key.strip_prefix("channel_") {
                Some(id) => (id, false),
                None => continue,
            },
        };
        if is_virtual == Sql::Integer(1) {
            virtuals.push(id.to_string());
        }
        let row = (is_own, truthy(&is_hidden));
        let decided = hidden.entry(id.to_string()).or_insert(row);
        if is_own {
            *decided = row;
        }
    }
    let mut visible: HashSet<String> = titles
        .keys()
        .filter(|id| !hidden.get(*id).is_some_and(|(_, hidden)| *hidden))
        .cloned()
        .collect();
    visible.extend(virtuals);
    Ok(Categories { titles, visible })
}

struct Change {
    name: Option<String>,
    hidden: bool,
    category: Option<String>,
}

/// The admin's changes to channels (overrides.ts loadContentOverrides), by channel id.
fn changes(conn: &Connection) -> Result<HashMap<String, Change>, Left> {
    let mut statement = conn
        .prepare("SELECT item_key, display_name, hidden, target_category_id FROM content_overrides WHERE item_key >= ?1 AND item_key < ?2")
        .map_err(failed)?;
    let rows = statement
        .query_map(keys_of("channel"), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Sql>(1)?,
                r.get::<_, Sql>(2)?,
                r.get::<_, Sql>(3)?,
            ))
        })
        .map_err(failed)?;
    let mut all = HashMap::new();
    for row in rows {
        let (key, name, hidden, category) = row.map_err(failed)?;
        let id = key.strip_prefix("channel_").unwrap_or(&key).to_string();
        let change = Change {
            name: text(name)?,
            hidden: truthy(&hidden),
            category: text(category)?,
        };
        all.insert(id, change);
    }
    Ok(all)
}

/// A channel's logo as sent: its text, and whether the server's address goes before it.
type Logo = (String, bool);

/// mapChannel's logo: what the image relay would refuse is left out, any other address of someone
/// else's becomes one of the relay's.
fn logo(raw: &str, from: &Basis, secret: &Secret) -> Result<Logo, Left> {
    let none = Ok((String::new(), false));
    if raw.is_empty() {
        return none;
    }
    // portalAssets.ts channelLogoPath.
    let image = if !from.is_portal || raw.starts_with("http") {
        raw.to_string()
    } else {
        let root = match from.context_path.as_str() {
            "" => String::new(),
            path => format!("/{path}"),
        };
        if raw.contains('/') {
            format!("{root}/{}", raw.strip_prefix('/').unwrap_or(raw))
        } else {
            format!("{root}/misc/logos/320/{raw}")
        }
    };
    // imageFetch.ts isUnservable.
    if image.encode_utf16().count() > LONGEST_ADDRESS {
        return none;
    }
    if image.starts_with('/') {
        let odd = (image.contains("..") || image.contains('%'))
            && crate::hygiene::suspicious_reason(&format!("/api/images{image}"), None).is_some();
        return if odd { none } else { Ok((image, false)) };
    }
    if !image.starts_with("http") {
        return none;
    }
    let plain = image.is_ascii();
    if !plain {
        // Only the path's text differs then; a host's would be read another way.
        let odd = image.find(|c: char| !c.is_ascii()).unwrap_or(0);
        let path = image
            .find("://")
            .and_then(|i| Some(i + 3 + image[i + 3..].find(['/', '?', '#'])?));
        if path.is_none_or(|path| odd < path) || image.chars().any(char::is_control) {
            return Err("odd_logo");
        }
    }
    let Ok(url) = url::Url::parse(&image) else {
        return none;
    };
    let host = host_key(url.host_str().unwrap_or(""));
    if let Ok(address) = host.parse::<IpAddr>()
        && crate::private_address::is_not_public(address)
        && !is_provider_image(&url, &host, from.provider.as_ref())
    {
        return none;
    }
    if !plain {
        if url.path().starts_with("/api/images/") || !matches!(url.scheme(), "http" | "https") {
            return Err("odd_logo");
        }
        if url.host_str() == Some("image.tmdb.org") {
            return Ok((image, false)); // not one of the names the image cache takes
        }
        let u = crate::secret::b64url(image.as_bytes());
        let s = secret.image_proxy_signature(&u);
        return Ok((format!("/api/images/proxy?u={u}&s={s}"), true));
    }
    let ctx = ImageCtx {
        origin: "",
        secret,
        image_cache: from.image_cache,
    };
    let link = proxied_image_url(&image, &ctx).ok_or("odd_logo")?;
    // An address of this server's, without its beginning; else the image's own.
    let ours = link.starts_with('/');
    Ok((link, ours))
}

/// imageFetch.ts isProviderImage: an image file on the provider's own host and port.
fn is_provider_image(url: &url::Url, host: &str, provider: Option<&Place>) -> bool {
    let path = url.path().to_ascii_lowercase();
    provider.is_some_and(|p| p.host == host && Some(p.port) == url.port_or_known_default())
        && url.query().is_none_or(str::is_empty)
        && [
            ".png", ".jpg", ".jpeg", ".webp", ".gif", ".svg", ".bmp", ".ico",
        ]
        .iter()
        .any(|end| path.ends_with(end))
}

/// The columns in the order Node reads them, with what is sent for each.
const COLUMNS: [&str; 10] = [
    "id",
    "name",
    "cmd",
    "logo",
    "tv_genre_id",
    "censored",
    "number",
    "profileId",
    "createdAt",
    "updatedAt",
];

/// A channel that is shown.
struct Shown {
    key: Box<[u8]>,
    meta: Arc<Meta>,
    id: String,
    name: String,
    category: String,
    logo: Option<String>,
    /// censored to updatedAt.
    rest: [Sql; 5],
}

/// The whole list. `before`: the details of the one it replaces, kept where nothing changed.
fn make(
    conn: &Connection,
    from: &Basis,
    secret: &Secret,
    before: &[Arc<Meta>],
) -> Result<List, Left> {
    if from.tables[0].0 == 0 {
        return Err("no_channels");
    }
    let categories = categories(conn, from.profile)?;
    let changes = changes(conn)?;
    // Without Node nobody else makes the list: one odd channel must not take all the others with it.
    let is_alone = crate::rust_switch::is_on();
    let known: HashMap<&str, &Arc<Meta>> = before
        .iter()
        .filter_map(|meta| Some((meta.item_id.as_deref()?, meta)))
        .collect();
    let columns = COLUMNS.map(|c| format!("`{c}`")).join(", ");
    // As SQLite gives them to Node: by the profile's index, or the whole table.
    let mut statement = conn
        .prepare(&match from.profile {
            Some(p) => {
                format!("SELECT {columns} FROM channels WHERE profileId = {p} ORDER BY rowid")
            }
            None => format!("SELECT {columns} FROM channels ORDER BY rowid"),
        })
        .map_err(failed)?;
    let mut rows = statement.query([]).map_err(failed)?;
    let mut shown: Vec<Shown> = Vec::new();
    while let Some(row) = rows.next().map_err(failed)? {
        let value = |i: usize| row.get::<_, Sql>(i).map_err(failed);
        let id = text(value(0)?)?.ok_or("odd_value")?;
        let id = own_id(&id).to_string();
        let (new_name, new_category) = match changes.get(&id) {
            Some(change) if change.hidden => continue,
            Some(change) => (change.name.clone(), change.category.clone()),
            None => (None, None),
        };
        let category = match new_category {
            Some(category) => category,
            None => match text(value(4)?)? {
                Some(category) => category,
                None => continue, // in no category
            },
        };
        if !categories.visible.contains(&category) {
            continue;
        }
        let title = categories.titles.get(&category).cloned().flatten();
        if !from.groups.is_empty() {
            let title = title.as_deref().unwrap_or("");
            if !from.groups.iter().any(|g| g.as_str() == Some(title)) {
                continue;
            }
        }
        // Node sorts by it, which fails without one.
        let name = match new_name {
            Some(name) => name,
            None => match text(value(1)?)? {
                Some(name) => name,
                None if is_alone => continue,
                None => return Err("no_name"),
            },
        };
        let cmd = match text(value(2)?)? {
            Some(cmd) => cmd,
            None if is_alone => continue,
            None => return Err("no_address"),
        };
        let same = known.get(id.as_str()).filter(|meta| {
            meta.label.as_deref() == Some(name.as_str())
                && meta.category == title
                && meta.resolve.as_ref().and_then(|r| r.cmd.as_deref()) == Some(cmd.as_str())
        });
        let meta = match same {
            Some(meta) => Arc::clone(meta),
            None => Arc::new(Meta {
                kind: Some(Kind::Live),
                label: Some(name.as_str().into()),
                category: title,
                item_type: Some(ItemType::Live),
                item_id: Some(id.as_str().into()),
                resolve: Some(Box::new(Resolve {
                    id: None,
                    series: None,
                    cmd: Some(cmd.into()),
                })),
                ..Meta::default()
            }),
        };
        shown.push(Shown {
            key: match sort_key(&name) {
                Some(key) => key,
                None if is_alone => nearest_key(&name),
                None => return Err("odd_name"),
            },
            meta,
            id,
            name,
            category,
            logo: text(value(3)?)?,
            rest: [value(5)?, value(6)?, value(7)?, value(8)?, value(9)?],
        });
    }
    // Stable, as Array.prototype.sort is.
    shown.sort_by(|a, b| a.key.cmp(&b.key));

    let mut list = List {
        channels: shown.iter().map(|c| c.meta.clone()).collect(),
        text: String::with_capacity(320 * shown.len() + 2),
        holes: Vec::with_capacity(4 * shown.len()),
    };
    list.text.push('[');
    for (i, channel) in shown.into_iter().enumerate() {
        if i > 0 {
            list.text.push(',');
        }
        put(&mut list, channel, from, secret)?;
    }
    list.text.push(']');
    list.text.shrink_to_fit();
    list.holes.shrink_to_fit();
    Ok(list)
}

/// One channel's JSON (mapChannel).
fn put(list: &mut List, channel: Shown, from: &Basis, secret: &Secret) -> Result<(), Left> {
    let raw = channel.logo.as_deref().unwrap_or("");
    let (image, ours) = match logo(raw, from, secret) {
        Ok(logo) => logo,
        // Without Node such a channel is shown without its logo.
        Err(_) if crate::rust_switch::is_on() => (String::new(), false),
        Err(why) => return Err(why),
    };
    let image = json_str(&image);
    let put_logo = |list: &mut List| {
        list.text.push('"');
        if ours {
            list.hole(Hole::Origin);
        }
        list.text.push_str(&image[1..]);
    };
    let id = json_str(&channel.id);
    list.text.push_str("{\"id\":");
    list.text.push_str(&id);
    list.text.push_str(",\"name\":");
    list.text.push_str(&json_str(&channel.name));
    list.text.push_str(",\"cmd\":\"");
    list.hole(Hole::Origin);
    list.text.push_str("/live.m3u8?t=");
    list.hole(Hole::Link);
    list.text.push_str("&id=");
    list.text.push_str(&id[1..id.len() - 1]);
    list.text.push_str("&proxy=1\",\"logo\":");
    if raw.is_empty() {
        let empty = channel.logo.as_ref().map_or("null", |_| "\"\"");
        list.text.push_str(empty);
    } else {
        put_logo(list);
    }
    list.text.push_str(",\"tv_genre_id\":");
    list.text.push_str(&json_str(&channel.category));
    for (name, value) in COLUMNS[5..].iter().zip(&channel.rest) {
        list.text.push_str(",\"");
        list.text.push_str(name);
        list.text.push_str("\":");
        list.text.push_str(&json(value)?);
    }
    list.text.push_str(",\"screenshot_uri\":");
    put_logo(list);
    list.text.push_str(",\"isPortal\":");
    list.text
        .push_str(if from.is_portal { "true}" } else { "false}" });
    Ok(())
}

/// channels.ts sendCachedChannels: `/\bgzip\b/i` in Accept-Encoding, whatever else it says. None: a
/// header sent twice or unreadable.
fn accepts_gzip(headers: &HeaderMap) -> Option<bool> {
    let mut values = headers.get_all(header::ACCEPT_ENCODING).iter();
    let Some(first) = values.next() else {
        return Some(false);
    };
    if values.next().is_some() {
        return None;
    }
    let lower = first.to_str().ok()?.to_ascii_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    Some(lower.match_indices("gzip").any(|(at, found)| {
        !word(lower[..at].chars().next_back()) && !word(lower[at + found.len()..].chars().next())
    }))
}

/// The packed list as hapi sends it (`.compressed("gzip")`).
fn gzip_answer(http: &api::Asked, stamp: Option<&Stamp>, packed: Bytes) -> Response<Body> {
    let mut response = api::answer(http, stamp, StatusCode::OK, String::new());
    let mut set = |name: HeaderName, value: &str| {
        if let Ok(value) = HeaderValue::from_str(value) {
            response.headers_mut().insert(name, value);
        }
    };
    set(header::VARY, "accept-encoding,origin");
    set(header::CONTENT_ENCODING, "gzip");
    set(header::CONTENT_LENGTH, &packed.len().to_string());
    *response.body_mut() = Full::new(packed)
        .map_err(|never| match never {})
        .boxed_unsync();
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use std::io::Read;

    const HOME: &str = "192.168.1.20";
    const NOW: u64 = 1_797_937_667_576;

    fn recorded() -> Value {
        serde_json::from_str(include_str!("../../../tests/cases/channel-list.json")).unwrap()
    }

    struct Case {
        folder: PathBuf,
        conn: Connection,
        channels: Channels,
        tokens: StreamTokens,
        secret: Secret,
        facts: Facts,
        state: Value,
    }

    impl Case {
        fn new(name: &str, state: &Value) -> Case {
            let folder = crate::db::test_folder()
                .join(format!("pc-channel-list-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("database.db");
            let conn = crate::db::for_tests(&path);
            conn.execute_batch(include_str!("../../../schema/schema.sql"))
                .unwrap();
            fill(&conn, &state["tables"]);
            Case {
                folder,
                conn,
                channels: Channels::new(path),
                tokens: StreamTokens::default(),
                secret: Secret::from_value(recorded()["secret"].as_str().unwrap()),
                facts: Facts::from_json(&state["upstream"]).unwrap(),
                state: state.clone(),
            }
        }

        fn ctx<'a>(&'a self, viewer: &'a str, ip: &'a str, origin: &'a str) -> Ctx<'a> {
            Ctx {
                viewer,
                ip,
                origin,
                secret: &self.secret,
                image_cache: self.state["imageCacheGb"].as_f64().unwrap() > 0.0,
                is_portal: self.state["isPortal"].as_bool().unwrap(),
                context_path: self.state["contextPath"].as_str().unwrap(),
                groups: self.state["groups"].as_array().unwrap(),
                upstream: &self.facts,
                links_work: true,
                now_ms: NOW,
            }
        }

        fn at<'a>(&'a self, ip: &'a str, now_ms: u64) -> Ctx<'a> {
            Ctx {
                now_ms,
                ..self.ctx("a@example.invalid", ip, "http://tv.example.invalid")
            }
        }

        fn ask(&self, headers: &HeaderMap, ctx: &Ctx) -> Result<Response<Body>, Left> {
            let http = api::Asked {
                method: &Method::GET,
                headers,
                secure: false,
            };
            self.channels.answer(&http, None, ctx, &self.tokens)
        }

        /// The links of an unpacked answer, by channel id.
        fn links(&self, ctx: &Ctx) -> HashMap<String, String> {
            let (_, text) = read(self.ask(&HeaderMap::new(), ctx).unwrap());
            let list: Value = serde_json::from_str(&text).unwrap();
            list.as_array()
                .unwrap()
                .iter()
                .map(|c| {
                    let link = c["cmd"].as_str().unwrap();
                    let at = link.find("?t=").unwrap() + 3;
                    (
                        c["id"].as_str().unwrap().to_string(),
                        link[at..at + 32].to_string(),
                    )
                })
                .collect()
        }
    }

    impl Drop for Case {
        fn drop(&mut self) {
            lock(&self.channels.source).conn = None;
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    /// The headers and the unpacked body.
    fn read(response: Response<Body>) -> (HeaderMap, String) {
        let (parts, body) = response.into_parts();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let bytes = runtime.block_on(body.collect()).unwrap().to_bytes();
        assert_eq!(
            parts.headers["content-length"].to_str().unwrap(),
            bytes.len().to_string()
        );
        let mut text = String::new();
        match parts
            .headers
            .get("content-encoding")
            .map(|v| v.to_str().unwrap())
        {
            None => text = String::from_utf8(bytes.to_vec()).unwrap(),
            Some("gzip") => {
                flate2::read::GzDecoder::new(&bytes[..])
                    .read_to_string(&mut text)
                    .unwrap();
            }
            Some("deflate") => {
                flate2::read::ZlibDecoder::new(&bytes[..])
                    .read_to_string(&mut text)
                    .unwrap();
            }
            Some(other) => panic!("{other}"),
        }
        (parts.headers, text)
    }

    #[test]
    fn answers_match_nodes_route() {
        let (mut answered, mut left) = (0, 0);
        for (n, state) in recorded()["states"].as_array().unwrap().iter().enumerate() {
            let case = Case::new(&format!("case-{n}"), state);
            // Node's numbered links, and what Rust gave in their place: per viewer and network.
            let tokens = state["tokens"].as_array().unwrap();
            let mut given: HashMap<(String, String, usize), String> = HashMap::new();
            let mut seen: HashMap<String, (String, String, usize)> = HashMap::new();
            for ask in state["asks"].as_array().unwrap() {
                let label = format!(
                    "{}: {}",
                    state["name"].as_str().unwrap(),
                    ask["name"].as_str().unwrap()
                );
                let url = ask["url"].as_str().unwrap();
                assert!(is_asked(&Method::GET, url.split('?').next().unwrap()));
                let mut headers = HeaderMap::new();
                for (name, value) in ask["headers"].as_object().unwrap() {
                    headers.insert(
                        HeaderName::from_bytes(name.as_bytes()).unwrap(),
                        HeaderValue::from_str(value.as_str().unwrap()).unwrap(),
                    );
                }
                let base = ask["publicBaseUrl"].as_str().unwrap();
                let origin = crate::catalog_route::origin(base, &headers).unwrap();
                let viewer = viewer_label(&ask["viewer"]).unwrap();
                let ip = ask["ip"].as_str().unwrap();
                let got = case.ask(&headers, &case.ctx(&viewer, ip, &origin));
                if let Some(reason) = ask.get("left") {
                    assert_eq!(got.err(), reason.as_str(), "{label}");
                    left += 1;
                    continue;
                }
                let got = got.unwrap_or_else(|why| panic!("{label}: left to Node, {why}"));
                assert_eq!(got.status(), StatusCode::OK);
                let (got_headers, body) = read(got);
                for (name, value) in ask["answer"]["headers"].as_object().unwrap() {
                    if !matches!(name.as_str(), "connection" | "transfer-encoding") {
                        let got = got_headers.get(name).map(|v| v.to_str().unwrap());
                        assert_eq!(got, value.as_str(), "{label}: {name}");
                    }
                }
                let network = network_of(ip).unwrap().to_string();
                // Node's text, with each numbered link replaced by the one at its place here.
                let want = ask["answer"]["body"].as_str().unwrap();
                let mut made = String::new();
                for (i, piece) in want.split("live.m3u8?t=T").enumerate() {
                    if i == 0 {
                        made.push_str(piece);
                        continue;
                    }
                    let (number, rest) = piece.split_once('&').unwrap();
                    made.push_str("live.m3u8?t=");
                    let token = body.get(made.len()..made.len() + 32).unwrap_or("");
                    // Node makes other links for another server address: the same one here.
                    let stands_for = &tokens[number.parse::<usize>().unwrap()];
                    let number = tokens.iter().position(|t| t == stands_for).unwrap();
                    let key = (viewer.clone(), network.clone(), number);
                    let first = given.entry(key.clone()).or_insert_with(|| token.into());
                    assert_eq!(first, token, "{label}: the same link again");
                    let whose = seen.entry(token.to_string()).or_insert_with(|| key.clone());
                    assert_eq!(*whose, key, "{label}: a link of one channel and viewer");
                    made.push_str(token);
                    made.push('&');
                    made.push_str(rest);
                }
                assert_eq!(body, made, "{label}");
                answered += 1;
            }
            // What each link stands for, as Node would read it.
            for (token, (_, network, number)) in &seen {
                let ip = if network == "home" { HOME } else { network };
                let message = serde_json::json!({ "token": token, "ip": ip });
                let verdict = case.tokens.answer_resolve(&message, NOW).unwrap();
                assert_eq!(verdict["is"], "found");
                let entry = &verdict["entry"];
                let want = &tokens[*number];
                for (name, value) in want.as_object().unwrap() {
                    assert_eq!(&entry[name], value, "{number}: {name}");
                }
                if want["itemId"] != "" {
                    assert_eq!(entry["attemptId"], token.as_str());
                }
            }
        }
        assert!(
            answered >= 90 && left >= 10,
            "{answered} answered, {left} left"
        );
    }

    #[test]
    fn a_change_gives_new_links_only_where_it_is() {
        let all = recorded();
        let case = Case::new("change", &all["states"][0]);
        let ctx = case.ctx("a@example.invalid", HOME, "http://tv.example.invalid");
        let first = case.links(&ctx);
        assert_eq!(case.links(&ctx), first);

        // Something else is written: the same list.
        let before = case.channels.current(&ctx);
        case.conn
            .execute("UPDATE config_profiles SET name = 'other' WHERE id = 2", [])
            .unwrap();
        let after = case.channels.current(&ctx);
        assert!(Arc::ptr_eq(&before.unwrap(), &after.unwrap()));

        case.conn
            .execute(
                "INSERT INTO content_overrides (item_key, item_type, display_name, hidden, createdAt, updatedAt) VALUES ('channel_10', 'channel', 'New name', 0, 'x', 'x'), ('channel_11', 'channel', NULL, 1, 'x', 'x')",
                [],
            )
            .unwrap();
        let second = case.links(&ctx);
        assert_eq!(second.len(), first.len() - 1);
        assert!(!second.contains_key("11"));
        for (id, link) in &second {
            assert_eq!(first[id] == *link, id != "10", "{id}");
        }

        // A refresh takes the channels away and puts them back: a request in between is Node's.
        case.conn
            .execute_batch(
                "CREATE TEMP TABLE kept AS SELECT * FROM channels; DELETE FROM channels;",
            )
            .unwrap();
        assert_eq!(case.ask(&HeaderMap::new(), &ctx).err(), Some("no_channels"));
        case.conn
            .execute_batch(
                "INSERT INTO channels SELECT * FROM kept; UPDATE channels SET updatedAt = 'y';",
            )
            .unwrap();
        assert_eq!(case.links(&ctx), second);
    }

    #[test]
    fn links_are_renewed_in_time_and_their_number_has_an_end() {
        let all = recorded();
        let case = Case::new("time", &all["states"][0]);
        let first = case.links(&case.at(HOME, NOW));
        assert_eq!(case.links(&case.at(HOME, NOW + KEEP_MS - 1)), first);
        let renewed = case.links(&case.at(HOME, NOW + KEEP_MS));
        assert!(first.iter().all(|(id, link)| renewed[id] != *link));

        let now = NOW + KEEP_MS;
        let mut last = renewed.clone();
        for i in 1..NETWORKS_MAX {
            let ip = format!("203.0.113.{i}");
            let more = case.links(&case.at(&ip, now + i as u64));
            assert!(last.iter().all(|(id, link)| more[id] != *link));
            last = more;
        }
        // One network more: links of its own, and the oldest set goes. Its links still play.
        let more = case.links(&case.at("203.0.113.99", now + 50));
        assert!(last.iter().all(|(id, link)| more[id] != *link));
        assert_eq!(case.channels.counts().sets, NETWORKS_MAX);
        assert_eq!(case.links(&case.at("203.0.113.99", now + 60)), more);
        let last_ip = format!("203.0.113.{}", NETWORKS_MAX - 1);
        assert_eq!(case.links(&case.at(&last_ip, now + 60)), last);
        let message = serde_json::json!({ "token": renewed["10"], "ip": HOME });
        let verdict = case.tokens.answer_resolve(&message, now + 60).unwrap();
        assert_eq!(verdict["is"], "found");
        let again = case.links(&case.at(HOME, now + 70));
        assert!(renewed.iter().all(|(id, link)| again[id] != *link));

        // An address that keeps changing: after so many new sets in an hour, the newest again.
        let mut sets: Vec<_> = (0..12)
            .map(|i| case.links(&case.at(&format!("198.51.100.{i}"), now + 80 + i)))
            .collect();
        assert_eq!(sets[10], sets[11]);
        sets.dedup();
        assert!(sets.len() <= NEW_SETS_AN_HOUR as usize);
        let next = case.links(&case.at("198.51.100.77", now + HOUR_MS + 80));
        assert!(sets.iter().all(|set| *set != next));

        // While Node does not take links from here, it answers.
        let ctx = Ctx {
            links_work: false,
            ..case.at(HOME, now)
        };
        assert_eq!(
            case.ask(&HeaderMap::new(), &ctx).err(),
            Some("links_in_node")
        );
    }

    #[test]
    fn one_viewer_at_once_gets_one_set_and_keeps_nobody_waiting() {
        let all = recorded();
        let case = Case::new("at-once", &all["states"][0]);
        let ctx = case.at(HOME, NOW);
        let viewer: Viewer = (ctx.viewer.to_string(), network_of(HOME));
        let (channels, tokens) = (&case.channels, &case.tokens);
        let start = std::sync::Barrier::new(8);
        let given: Vec<Arc<[Token]>> = std::thread::scope(|scope| {
            let asked: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        channels.links(&viewer, &ctx, tokens).unwrap().tokens
                    })
                })
                .collect();
            asked.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(given.iter().all(|links| Arc::ptr_eq(links, &given[0])));
        assert_eq!(case.tokens.counts().tokens, given[0].len());
        assert!(lock(&channels.viewers).turns.is_empty());

        // While one viewer's links are being made, another's are, and known ones are given.
        let turn = Arc::new(Mutex::new(()));
        let busy: Viewer = ("busy@example.invalid".into(), network_of(HOME));
        lock(&channels.viewers).turns.insert(busy, turn.clone());
        let _making = lock(&turn);
        let other = case.ctx("b@example.invalid", HOME, "http://tv.example.invalid");
        assert_eq!(case.links(&other).len(), given[0].len());
        assert!(channels.links(&viewer, &ctx, tokens).is_ok());
    }

    #[test]
    fn sets_are_swept_and_all_together_have_an_end() {
        let all = recorded();
        let case = Case::new("sweep", &all["states"][0]);
        let ask = |i: usize, now_ms| {
            let viewer = format!("v{i}@example.invalid");
            case.links(&Ctx {
                now_ms,
                ..case.ctx(&viewer, HOME, "http://tv.example.invalid")
            })
        };
        let first = ask(0, NOW);
        let second = ask(1, NOW + 1);
        for i in 2..=SETS_MAX {
            ask(i, NOW + 2);
        }
        assert_eq!(case.channels.counts().sets, SETS_MAX);
        assert_eq!(ask(1, NOW + 3), second);
        assert_ne!(ask(0, NOW + 3), first);
        assert_eq!(case.channels.counts().sets, SETS_MAX);

        case.channels.sweep(NOW + 2 + KEEP_MS);
        assert_eq!(case.channels.counts().sets, 1);
        case.channels.sweep(NOW + 3 + KEEP_MS);
        assert_eq!(case.channels.counts().sets, 0);
        assert!(case.channels.counts().channels > 0);
    }

    /// Each request reads the clock when it comes, and may get its turn after a later one.
    #[test]
    fn a_request_that_waited_takes_nobodys_links_away() {
        let all = recorded();
        let case = Case::new("waited", &all["states"][0]);
        let ask = |who: &str, now_ms| {
            case.links(&Ctx {
                now_ms,
                ..case.ctx(who, HOME, "http://tv.example.invalid")
            })
        };
        let first = ask("a@example.invalid", NOW + 5000);
        assert_eq!(ask("a@example.invalid", NOW), first);
        ask("b@example.invalid", NOW);
        assert_eq!(ask("a@example.invalid", NOW + 5000), first);
        assert_eq!(case.channels.counts().sets, 2);
    }

    #[test]
    fn a_failed_read_is_not_kept() {
        let all = recorded();
        let case = Case::new("failed", &all["states"][0]);
        let ctx = case.at(HOME, NOW);
        let list = case.channels.current(&ctx).unwrap();
        {
            let mut source = lock(&case.channels.source);
            let from = source.from.clone().unwrap();
            assert_eq!(
                source.keep(from.clone(), None, Err("database")),
                Err("database")
            );
            assert!(matches!(source.list, Some(Ok(_))));
            // What is wrong with the channels themselves is kept.
            assert_eq!(source.keep(from, None, Err("odd_name")), Ok(()));
            assert!(matches!(source.list, Some(Err("odd_name"))));
            source.list = Some(Ok(list.clone()));
        }
        // The database cannot be read for a moment: the next request has the list again.
        let source = || lock(&case.channels.source);
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        source().conn = Some(conn); // no tables
        source().looked_at = None;
        assert_eq!(case.channels.current(&ctx).err(), Some("database"));
        assert!(source().conn.is_none());
        assert!(Arc::ptr_eq(&case.channels.current(&ctx).unwrap(), &list));
        assert_eq!(
            failed(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                None
            )),
            "database"
        );
    }

    #[test]
    fn a_packed_answer_is_made_once() {
        let all = recorded();
        let case = Case::new("packed", &all["states"][0]);
        let mut headers = HeaderMap::new();
        headers.insert("accept-encoding", HeaderValue::from_static("gzip"));
        let home = case.ctx("a@example.invalid", HOME, "http://192.168.1.2:3000");
        let public = case.ctx("a@example.invalid", HOME, "https://tv.example.invalid");
        let (_, one) = read(case.ask(&headers, &home).unwrap());
        let held = case.channels.counts().sent_bytes;
        assert!(held > 0);
        assert_eq!(read(case.ask(&headers, &home).unwrap()).1, one);
        assert_eq!(case.channels.counts().sent_bytes, held);
        let (_, two) = read(case.ask(&headers, &public).unwrap());
        assert_eq!(
            two,
            one.replace("http://192.168.1.2:3000", "https://tv.example.invalid")
        );
        assert!(case.channels.counts().sent_bytes > held);
    }

    /// A new password ended the viewer's links: the next list has others, also the one that was kept packed.
    #[test]
    fn ended_links_are_not_given_again() {
        let all = recorded();
        let case = Case::new("ended", &all["states"][0]);
        let mut headers = HeaderMap::new();
        headers.insert("accept-encoding", HeaderValue::from_static("gzip"));
        let ctx = case.ctx("a@example.invalid", HOME, "http://192.168.1.2:3000");
        let (_, before) = read(case.ask(&headers, &ctx).unwrap());
        assert_eq!(read(case.ask(&headers, &ctx).unwrap()).1, before);
        let whose = ["a@example.invalid".to_string()];
        assert!(case.tokens.end_viewer(&whose, u64::MAX).0 > 0);
        let (_, after) = read(case.ask(&headers, &ctx).unwrap());
        assert_ne!(after, before);
        assert_eq!(read(case.ask(&headers, &ctx).unwrap()).1, after);
    }

    #[test]
    fn viewers_are_named_as_in_node() {
        let label = |user: Value| viewer_label(&user);
        assert_eq!(
            label(serde_json::json!({"userId": 4, "email": "a@b"})).as_deref(),
            Some("a@b")
        );
        for user in [
            serde_json::json!({"userId": 4}),
            serde_json::json!({"userId": 4, "email": ""}),
            serde_json::json!({"userId": 4, "email": null}),
        ] {
            assert_eq!(label(user).as_deref(), Some("user:4"));
        }
        assert_eq!(label(serde_json::json!({"userId": 4, "email": 5})), None);
    }

    /// The cost of a big list: `cargo test --release big_list -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn cost_of_a_big_list() {
        let all = recorded();
        let case = Case::new("big", &all["states"][4]);
        case.conn
            .execute_batch("DELETE FROM channels; BEGIN")
            .unwrap();
        for i in 0..12_000 {
            case.conn
                .execute(
                    "INSERT INTO channels (id, name, cmd, logo, tv_genre_id, censored, number, profileId, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, '1', '0', ?5, 1, 'x', 'x')",
                    params![
                        format!("1_{i}"),
                        format!("UK: Channel {} HD", (i * 7919) % 12_000),
                        format!("http://xt.example.invalid:8080/live/user/pass/{i}.m3u8"),
                        format!("http://img.example.invalid/{i}.png"),
                        i
                    ],
                )
                .unwrap();
        }
        case.conn.execute_batch("COMMIT").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("accept-encoding", HeaderValue::from_static("gzip"));
        for (what, viewer, headers) in [
            ("first of all", "a", &HeaderMap::new()),
            ("same viewer", "a", &HeaderMap::new()),
            ("next viewer", "b", &HeaderMap::new()),
            ("same, packed", "b", &headers),
            ("same, packed again", "b", &headers),
        ] {
            let ctx = case.ctx(viewer, HOME, "http://tv.example.invalid:3000");
            let started = std::time::Instant::now();
            let response = case.ask(headers, &ctx).unwrap();
            let took = started.elapsed();
            let size = &response.headers()["content-length"];
            println!("{what}: {took:?}, {size:?} bytes");
        }
        let counts = case.channels.counts();
        println!("{} channels, {} bytes", counts.channels, counts.list_bytes);
    }
}
