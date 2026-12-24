//! GET /api/v2/movie-link and /api/v2/download-link for a signed-in viewer
//! (src/routes/stalkerV2/movies.ts, downloads.ts): the link an app plays a movie or an episode by, and
//! the one it downloads by. rust/tests/cases/play-link.json is recorded from Node's own routes.
//!
//! What must stay true:
//! - **One request here is at most one question to the provider** (provider_door.rs), the one Node's
//!   route would ask. All that can leave a request to Node is settled before it; after it, this
//!   answers, whatever came back. Nothing is kept: a link is for one play.
//! - **The link's address stays here.** The answer is the provider's own JSON with a stream token in
//!   place of `cmd` (other fields go on as they came, as in Node) (stream_tokens.rs). Who the viewer is, is known before anything is asked.
//! - The token is minted where it is resolved, so Node is told nothing. It belongs to no network until
//!   it is used, as Node's.
//! - A download link asks nobody: /api/v2/download (Node) does, when it is opened.
//!
//! Better than Node on purpose (`rust` in play-link.json): an answer that is no JSON object, or that
//! holds an address under `cmd` that cannot be replaced, is a failure instead of being passed on, and a second
//! `cmd` beside `js` gets the link too. Two who ask for the same at the same moment each get a link that
//! plays; in Node the second one's stood for the first one's link.
//!
//! A file of My Library is local_files.rs's (`Asked::local_file`): the provider has no part in it.
//!
//! Left to Node (Err, with the reason), before the provider is asked: files of My Library when they are
//! left to it (`RUST_LEAVE=library`), `download=1` (no released app sends it), a query hapi reads another way, a seal that
//! is not well formed, an item to be looked up that is not where its row says, an episode whose title
//! only the stored series knows (no released app leaves it out), and everything while Node does not
//! take links made here.

use crate::api::{self, Stamp};
use crate::body::Body;
use crate::catalog_all::prefix;
use crate::catalog_changed::cached_text;
use crate::catalog_groups::{active_profile, strip_id, truthy};
use crate::js_json::{JsObject, falsy};
pub use crate::local_files::LocalPlay;
use crate::provider_door::{Answer, Op, ProviderDoor};
use crate::sealed_cmd::unseal;
use crate::secret::Secret;
use crate::stream_tokens::{ItemType, Kind, Meta, Own, Resolve, StreamTokens};
use hyper::header;
use hyper::{Method, Response, StatusCode};
pub use portalcast_base::query::values;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

pub const PLAY: &str = "/api/v2/movie-link";
pub const DOWNLOAD: &str = "/api/v2/download-link";
const MAX_SAFE: u64 = (1 << 53) - 1;

/// streaming/providerDown.ts providerDownBody.
const DOWN: &str = r#"{"success":false,"error":"The IPTV provider is not answering right now. Try again in a minute.","code":"provider_unavailable"}"#;
const FAILED: &str = r#"{"success":false,"error":"Failed to retrieve movie link."}"#;

/// Why a request is left to Node.
type Left = &'static str;

/// Whether this is one of the routes.
pub fn is_asked(method: &Method, path: &str) -> bool {
    *method == Method::GET && matches!(path, PLAY | DOWNLOAD)
}

#[derive(Debug, PartialEq)]
pub enum Asked {
    Play(Play),
    Download(Download),
}

/// The query of /api/v2/movie-link; None is a name that was not given.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Play {
    id: String,
    series: String,
    title: Option<String>,
    category: Option<String>,
    cmd: String,
    item_id: Option<String>,
    item_type: Option<String>,
    /// Read for a file of My Library only.
    client: Option<String>,
}

/// The query of /api/v2/download-link.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Download {
    id: String,
    series: Option<String>,
    is_series: bool,
    cmd: String,
    title: Option<String>,
}

impl Asked {
    /// What a request `is_asked` knows asks for.
    pub fn read(path: &str, query: Option<&str>) -> Result<Asked, Left> {
        if path == DOWNLOAD {
            let names = ["id", "series", "isSeries", "cmd", "title"];
            let [id, series, is_series, cmd, title] = values(query, names)?;
            return Ok(Asked::Download(Download {
                id: id.unwrap_or_default(),
                series,
                is_series: matches!(is_series.as_deref(), Some("1" | "true")),
                cmd: cmd.unwrap_or_default(),
                title,
            }));
        }
        let names = [
            "id", "series", "title", "category", "cmd", "itemId", "itemType", "download",
        ];
        let [
            id,
            series,
            title,
            category,
            cmd,
            item_id,
            item_type,
            download,
        ] = values(query, names)?;
        if !matches!(download.as_deref(), None | Some("" | "0")) {
            return Err("download");
        }
        let client = match &id {
            Some(id) if is_local_file(id) => {
                let [client] = values(query, ["client"])?;
                client
            }
            _ => None,
        };
        Ok(Asked::Play(Play {
            id: id.unwrap_or_default(),
            series: series.unwrap_or_default(),
            title,
            category,
            cmd: cmd.unwrap_or_default(),
            item_id,
            item_type,
            client,
        }))
    }

    /// The file of My Library this asks for: `local_files::Library::play_link` answers it.
    pub fn local_file(&self) -> Option<LocalPlay<'_>> {
        match self {
            Asked::Play(play) if is_local_file(&play.id) => Some(LocalPlay {
                id: &play.id,
                title: play.title.as_deref(),
                client: play.client.as_deref(),
            }),
            _ => None,
        }
    }
}

/// content/library/catalog.ts isLocalFileId.
fn is_local_file(id: &str) -> bool {
    let digits = id.strip_prefix("LF").unwrap_or("");
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn given(text: Option<String>) -> Option<String> {
    text.filter(|t| !t.is_empty())
}

/// What an app sees of a listed movie, as far as a link needs it.
struct Listed {
    name: Option<String>,
    genres: Option<String>,
}

/// A question for the provider, and what the link will say about its stream.
struct Question {
    op: Op,
    args: Value,
    about: Meta,
}

impl Play {
    fn is_series(&self) -> bool {
        !matches!(self.series.as_str(), "" | "0" | "false")
    }

    fn question(self, conn: &Connection, secret: &Secret) -> Result<Question, Left> {
        let cmd = given(Some(unseal(&self.cmd, secret).ok_or("sealed")?));
        let profile = active_profile(conn).ok_or("database")?;
        let is_series = self.is_series();
        let item_type = match self.item_type.as_deref() {
            Some("movie") => ItemType::Movie,
            Some("episode") => ItemType::Episode,
            _ if is_series => ItemType::Episode,
            _ => ItemType::Movie,
        };
        let has_item = self.item_id.as_ref().is_some_and(|id| !id.is_empty());
        let is_missing = |text: &Option<String>| text.as_ref().is_none_or(String::is_empty);
        let lacks_label = is_missing(&self.title) || is_missing(&self.category);
        let labels_movie = lacks_label && !is_series;
        let checks_movie = !has_item && item_type == ItemType::Movie;
        let (mut title, mut category) = (self.title, self.category);
        let mut is_listed = false;
        if !self.id.is_empty() && (labels_movie || checks_movie) {
            let item = listed_movie(conn, profile, &self.id)?;
            is_listed = true;
            if labels_movie {
                title = given(title).or(item.name);
                category = given(category).or(item.genres);
            }
        }
        if !self.id.is_empty()
            && lacks_label
            && is_series
            // Without Node the link has no name of its own then: only Admin's list of who watches shows it.
            && !crate::rust_switch::is_on()
            && is_known_episode(conn, &self.id, &self.series)?
        {
            return Err("episode_label");
        }
        let mut args = json!({ "series": self.series, "id": self.id, "download": 0 });
        if let Some(cmd) = &cmd {
            args["cmd"] = cmd.as_str().into();
        }
        let item_id = given(self.item_id).unwrap_or_else(|| self.id.clone());
        let mut is_hideable = has_item || (checks_movie && is_listed);
        if is_hideable && item_type == ItemType::Movie {
            let file = (self.id.as_str(), cmd.as_deref());
            is_hideable = !is_series && is_own_file(conn, profile, &item_id, file, secret);
        }
        Ok(Question {
            op: if is_series {
                Op::SeriesLink
            } else {
                Op::MovieLink
            },
            args,
            about: Meta {
                label: title.map(Into::into),
                category: category.map(Into::into),
                item_id: Some(item_id.into()),
                profile_id: profile,
                resolve: Some(Box::new(Resolve {
                    id: Some(self.id.into()),
                    series: Some(self.series.into()),
                    cmd: cmd.map(Into::into),
                })),
                attempt_id: None,
                kind: Some(if is_series { Kind::Series } else { Kind::Movie }),
                item_type: Some(item_type),
                hideable: Some(is_hideable),
            },
        })
    }
}

/// Whether what an app asks to play is a file of the film it names. Only then can a failure of it say something about
/// the film: an app sends the file's id, the film's id and a command as it likes. The film's files are those its
/// details named (content_cache, kept when somebody opened it): the id must be one of them, and a command the one
/// that file has. Without details only the film's own id counts, and no command. What cannot be read is no
/// (content/ownFile.ts).
fn is_own_file(
    conn: &Connection,
    profile: Option<i64>,
    item: &str,
    (id, cmd): (&str, Option<&str>),
    secret: &Secret,
) -> bool {
    let Some(profile) = profile else { return false };
    if item.is_empty() || !item.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let prefix = format!("movie-detail-v2:{item}:0");
    let kept = || -> rusqlite::Result<Vec<String>> {
        let mut statement = conn.prepare_cached(
            "SELECT response FROM content_cache WHERE cacheKey >= ?1 AND cacheKey < ?2 AND profileId = ?3 AND response IS NOT NULL",
        )?;
        // ";" comes after ":".
        let keys = (format!("{prefix}:"), format!("{prefix};"), profile);
        let rows = statement.query_map(keys, |r| r.get(0))?;
        rows.collect()
    };
    let Ok(kept) = kept() else { return false };
    let mut files = Vec::new();
    for text in kept {
        let Ok(mut kept) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let data = kept.get_mut("response").and_then(|r| r.get_mut("data"));
        if let Some(Value::Array(data)) = data.map(Value::take) {
            files.extend(data);
        }
    }
    if files.is_empty() {
        return id == item && cmd.is_none();
    }
    files.iter().any(|file| {
        let is_it = match &file["id"] {
            Value::String(text) => text == id,
            Value::Number(n) => n.to_string() == id,
            _ => false,
        };
        let its = || unseal(file["cmd"].as_str()?, secret);
        is_it && cmd.is_none_or(|cmd| its().as_deref() == Some(cmd))
    })
}

/// content/catalog/all.ts allItem for a movie, as its `fromDatabase` finds it: in the list of the
/// category its row names, when that one is shown. Err when it is not there: Node looks through all
/// lists.
fn listed_movie(conn: &Connection, profile: Option<i64>, id: &str) -> Result<Listed, Left> {
    let item = movie_in_list(conn, profile, id).ok_or("item")?;
    let text = |key: &str| match item.get(key) {
        None | Some(Value::Null | Value::Bool(false)) => Ok(None),
        Some(Value::String(text)) => Ok(given(Some(text.clone()))),
        Some(_) => Err("odd_value"),
    };
    Ok(Listed {
        name: text("name")?,
        genres: text("genres_str")?,
    })
}

fn movie_in_list(conn: &Connection, profile: Option<i64>, id: &str) -> Option<Value> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let profile = profile?;
    let category: Sql = conn
        .prepare_cached("SELECT portalCategoryId FROM content_meta WHERE id = ?1")
        .ok()?
        .query_row([format!("movie_{id}")], |r| r.get(0))
        .optional()
        .ok()??;
    let Sql::Text(category) = category else {
        return None;
    };
    if category.is_empty() || category == "*" || is_hidden(conn, profile, &category)? {
        return None;
    }
    let mut statement = conn
        .prepare_cached("SELECT id FROM genres WHERE type = 'movie' AND profileId = ?1")
        .ok()?;
    let mut ids = statement.query([profile]).ok()?;
    loop {
        let genre: String = ids.next().ok()??.get(0).ok()?;
        if strip_id(&genre, "movie") == category {
            break;
        }
    }
    let list = cached_text(conn, &format!("{}{category}", prefix(false)))??;
    item_of(&list, id)
}

/// overrides.ts getHiddenGenreIds for one category: the profile's own row decides, else the older
/// one for every profile.
fn is_hidden(conn: &Connection, profile: i64, category: &str) -> Option<bool> {
    let mut statement = conn
        .prepare_cached("SELECT hidden FROM genre_overrides WHERE genre_key = ?1")
        .ok()?;
    for key in [
        format!("p{profile}:movie_{category}"),
        format!("movie_{category}"),
    ] {
        let hidden: Option<Sql> = statement.query_row([key], |r| r.get(0)).optional().ok()?;
        if let Some(hidden) = hidden {
            return Some(truthy(&hidden));
        }
    }
    Some(false)
}

/// The first item with this `stream_id`, read one at a time: a list may be megabytes.
fn item_of(list: &str, id: &str) -> Option<Value> {
    if !list.contains(id) {
        return None;
    }
    let mut rest = list.trim_start().strip_prefix('[')?;
    loop {
        let mut items = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        let item = items.next()?.ok()?;
        let is_it = match item.get("stream_id") {
            Some(Value::String(text)) => text == id,
            Some(Value::Number(n)) => n.to_string() == id,
            _ => false,
        };
        if is_it {
            return Some(item);
        }
        rest = rest[items.byte_offset()..].trim_start().strip_prefix(',')?;
    }
}

/// Whether the stored series knows this episode (content/episodeIndex.ts), under the number asked for:
/// Node then reads its title from the series.
fn is_known_episode(conn: &Connection, id: &str, series: &str) -> Result<bool, Left> {
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        // JavaScript reads numbers in other forms; a text without digits is none.
        let may_be_number = id.bytes().any(|b| b.is_ascii_digit());
        return if may_be_number || id.trim().is_empty() {
            Err("odd_id")
        } else {
            Ok(false)
        };
    }
    let Some(id) = id.parse::<u64>().ok().filter(|n| *n <= MAX_SAFE) else {
        return Ok(false);
    };
    let episode: Option<Sql> = conn
        .prepare_cached("SELECT episode FROM episode_index WHERE episodeId = ?1")
        .and_then(|mut s| s.query_row([id as i64], |r| r.get(0)).optional())
        .map_err(|_| "database")?;
    Ok(match episode {
        None => false,
        Some(Sql::Integer(n)) => n.to_string() == series,
        Some(_) => return Err("odd_value"),
    })
}

/// The provider's answer with a link where its address was; as it is when it names none (the portal
/// refused). `link` makes one for an address. None: this cannot be given to an app.
fn with_link(answer: &str, link: impl FnOnce(&str) -> String) -> Option<String> {
    // What PHP makes of an empty object.
    if answer == "[]" {
        return Some(answer.into());
    }
    let mut whole = JsObject::from_js(answer)?;
    let js = whole.get("js").filter(|js| !falsy(js));
    let mut inner = match js {
        Some(js) if js.starts_with('{') => Some(JsObject::from_js(js)?),
        _ => None,
    };
    let is_odd = js.is_some_and(|js| !js.starts_with(['{', '[']));
    let of_js = inner.as_ref().and_then(|js| js.get("cmd"));
    let address = of_js
        .filter(|cmd| !falsy(cmd))
        .or_else(|| whole.get("cmd"))
        .unwrap_or("null");
    match address.as_bytes().first()? {
        b'"' => {}
        // An address may be in it.
        b'{' | b'[' => return None,
        _ => return Some(answer.into()),
    }
    if is_odd {
        return None; // Node fails on it
    }
    let address: String = serde_json::from_str(address).ok()?;
    let link = Value::from(link(&address)).to_string();
    let beside = whole.get("cmd").is_some_and(|cmd| !falsy(cmd));
    if let Some(js) = &mut inner {
        js.set("cmd", Some(link.clone()));
        whole.set("js", Some(js.to_json()));
    }
    if inner.is_none() || beside {
        whole.set("cmd", Some(link));
    }
    Some(whole.to_json())
}

/// What an answer needs besides the request.
pub struct Ctx<'a> {
    /// channel_list::viewer_label of the signed-in caller.
    pub viewer: &'a str,
    pub secret: &'a Secret,
    /// Node takes part in the links: it plays what is made here (StreamTokens::node_takes_part).
    pub links_work: bool,
}

pub struct PlayLinks {
    database: PathBuf,
    conn: Mutex<Option<Connection>>,
}

impl PlayLinks {
    pub fn new(database: PathBuf) -> PlayLinks {
        PlayLinks {
            database,
            conn: Mutex::default(),
        }
    }

    /// Reads the database, and maybe a list: on a blocking thread.
    fn question(&self, play: Play, secret: &Secret) -> Result<Question, Left> {
        let mut held = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        if held.is_none() {
            let conn = crate::db::open(&self.database).map_err(|_| "database")?;
            // A few rows a play.
            conn.execute_batch("PRAGMA cache_size=-2048")
                .map_err(|_| "database")?;
            *held = Some(conn);
        }
        let question = play.question(held.as_ref().ok_or("database")?, secret);
        if matches!(question, Err("database")) {
            *held = None; // opened again the next time
        }
        question
    }

    /// The answer to a request `is_asked` knows, from a caller the gate let through.
    pub async fn answer<D: ProviderDoor + Sync>(
        self: &Arc<Self>,
        asked: Asked,
        http: &api::Asked<'_>,
        stamp: &Stamp,
        ctx: &Ctx<'_>,
        tokens: &StreamTokens,
        door: &D,
    ) -> Result<Response<Body>, Left> {
        if !ctx.links_work {
            return Err("links_in_node");
        }
        // hapi cuts ranges itself.
        if http.headers.contains_key(header::RANGE) || http.headers.contains_key(header::IF_RANGE) {
            return Err("range");
        }
        let play = match asked {
            Asked::Play(play) => play,
            Asked::Download(download) => {
                let (status, json) = download.answer(ctx, tokens)?;
                return Ok(api::answer(http, Some(stamp), status, json));
            }
        };
        if is_local_file(&play.id) {
            return Err("local_file");
        }
        if stamp.iptv == "offline" {
            let status = StatusCode::SERVICE_UNAVAILABLE;
            return Ok(api::answer(http, Some(stamp), status, DOWN.into()));
        }
        let (me, secret) = (self.clone(), ctx.secret.clone());
        let question = tokio::task::spawn_blocking(move || me.question(play, &secret));
        let Question { op, args, about } = question.await.map_err(|_| "failed")??;
        // From here on the answer is ours: Node would ask the provider again.
        let mint = |address: &str| {
            let now = crate::time::now_ms();
            let own = Own::default();
            let token = tokens.mint(address, ctx.viewer, None, &Arc::new(about), own, now);
            let is_playlist = address.to_ascii_lowercase().contains(".m3u8");
            let tag = if is_playlist { "&m3u8=1" } else { "" };
            format!("/api/proxy?t={}{tag}", token.hex())
        };
        let (status, json) = match door.ask_provider(op, args).await {
            Answer::Ok(answer) => match with_link(&answer, mint) {
                Some(json) => (StatusCode::OK, json),
                None => (StatusCode::INTERNAL_SERVER_ERROR, FAILED.into()),
            },
            Answer::Down => (StatusCode::SERVICE_UNAVAILABLE, DOWN.into()),
            Answer::Failed(_) => (StatusCode::INTERNAL_SERVER_ERROR, FAILED.into()),
        };
        Ok(api::answer(http, Some(stamp), status, json))
    }
}

impl Download {
    /// services/downloadTokens.ts mintDownloadToken: the link stands for what is to be downloaded.
    fn answer(self, ctx: &Ctx<'_>, tokens: &StreamTokens) -> Result<(StatusCode, String), Left> {
        if self.id.is_empty() {
            return Ok((StatusCode::BAD_REQUEST, api::error("Missing id")));
        }
        let cmd = given(Some(unseal(&self.cmd, ctx.secret).ok_or("sealed")?));
        let wanted = api::object(&[
            ("id", Some(self.id.into())),
            ("series", self.series.map(Value::from)),
            ("isSeries", Some(self.is_series.into())),
            ("cmd", cmd.map(Value::from)),
            ("title", self.title.clone().map(Value::from)),
        ]);
        let about = Arc::new(Meta {
            kind: Some(if self.is_series {
                Kind::Series
            } else {
                Kind::Movie
            }),
            label: self.title.map(Into::into),
            ..Meta::default()
        });
        let now = crate::time::now_ms();
        let token = tokens.mint(&wanted, ctx.viewer, None, &about, Own::default(), now);
        let url = format!("/api/v2/download?t={}", token.hex());
        Ok((StatusCode::OK, api::object(&[("url", Some(url.into()))])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use crate::outcome::viewer_label;
    use crate::provider_door::{AskText, Door};
    use crate::stream_tokens::{Entry, Found, Token};
    use http_body_util::BodyExt;
    use hyper::HeaderMap;
    use std::time::Duration;

    /// Node, for one request: what its door says, and what it was asked.
    struct Node {
        says: Option<String>,
        asked: Mutex<Vec<Value>>,
    }

    impl AskText for Node {
        async fn ask_text(
            &self,
            _: &'static str,
            message: Value,
            _: Duration,
        ) -> Result<String, String> {
            self.asked.lock().unwrap().push(message);
            self.says.clone().ok_or_else(|| "nobody asks this".into())
        }
    }

    /// A token's entry as the recording writes Node's.
    fn told(token: &Token, entry: &Entry) -> Value {
        let meta = &entry.meta;
        let mut out = json!({
            "resource": &*entry.resource,
            "userLabel": &*entry.user,
            "ownAttempt": entry.attempt_id(token) == Some(token.hex()),
        });
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                out[key] = value;
            }
        };
        set("kind", meta.kind.map(|k| k.as_str().into()));
        set("label", meta.label.as_deref().map(Value::from));
        set("category", meta.category.as_deref().map(Value::from));
        set("itemType", meta.item_type.map(|t| t.as_str().into()));
        set("itemId", meta.item_id.as_deref().map(Value::from));
        set("profileId", meta.profile_id.map(Value::from));
        set("hideable", meta.hideable.map(Value::from));
        if let Some(resolve) = &meta.resolve {
            let mut of =
                json!({ "id": resolve.id.as_deref(), "series": resolve.series.as_deref() });
            if let Some(cmd) = &resolve.cmd {
                of["cmd"] = (**cmd).into();
            }
            set("resolve", Some(of));
        }
        assert!(entry.referer.is_none() && !entry.stable);
        assert!(entry.own == Own::default());
        out
    }

    /// The first stream token in an answer, and the answer with TOKEN for every one.
    fn cut(body: &str) -> (Option<Token>, String) {
        let mut parts = body.split("?t=");
        let mut out = parts.next().unwrap().to_string();
        let mut first = None;
        for part in parts {
            first = first.or(Token::parse(&part[..32]));
            out.push_str("?t=TOKEN");
            out.push_str(&part[32..]);
        }
        (first, out)
    }

    /// The links local_files_tests.rs reads in its own, shorter way.
    #[test]
    fn a_link_of_my_library_is_read_as_its_replay_reads_it() {
        let file = portalcast_base::testing::cases().join("local-files.json");
        let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let cases = all["cases"].as_array().unwrap().iter();
        let mut seen = 0;
        for link in cases.filter_map(|case| case["link"].as_str()) {
            let read = values(Some(link), ["id", "title", "client", "download"]);
            let got = Asked::read(PLAY, Some(link));
            match read {
                Ok([Some(id), title, client, None]) => {
                    let got = got.unwrap();
                    let want = LocalPlay {
                        id: &id,
                        title: title.as_deref(),
                        client: client.as_deref(),
                    };
                    assert_eq!(got.local_file(), Some(want), "{link}");
                }
                Ok(_) => assert_eq!(got, Err("download"), "{link}"),
                Err(why) => assert_eq!(got, Err(why), "{link}"),
            }
            seen += 1;
        }
        assert!(seen >= 50, "{seen} links");
    }

    #[tokio::test]
    async fn answers_are_nodes() {
        let cases = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(cases.join("play-link.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let folder = crate::db::test_folder().join(format!("pc-play-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let database = folder.join("database.db");
        let conn = crate::db::for_tests(&database);
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        fill(&conn, &data["tables"]);
        drop(conn);

        let secret = Secret::from_value(data["sealedWith"].as_str().unwrap());
        let links = Arc::new(PlayLinks::new(database));
        let headers = HeaderMap::new();
        let http = api::Asked {
            method: &Method::GET,
            headers: &headers,
            secure: false,
        };
        let (mut answered, mut left) = (0, 0);
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let (path, query) = case["url"].as_str().unwrap().split_once('?').unwrap();
            assert!(is_asked(&Method::GET, path), "{name}");
            let viewer = viewer_label(&case["viewer"]).unwrap();
            let is_offline = case["offline"] == true;
            let stamp = Stamp {
                iptv: if is_offline { "offline" } else { "online" }.into(),
                ..Stamp::default()
            };
            let ctx = Ctx {
                viewer: &viewer,
                secret: &secret,
                links_work: true,
            };
            let tokens = StreamTokens::default();
            let door = Door(Node {
                says: case["door"]["answer"].as_str().map(String::from),
                asked: Mutex::default(),
            });
            let got = match Asked::read(path, Some(query)) {
                Err(why) => Err(why),
                Ok(asked) => {
                    links
                        .answer(asked, &http, &stamp, &ctx, &tokens, &door)
                        .await
                }
            };
            // At most one question, the one Node's route asks.
            let asked = door.0.asked.lock().unwrap().clone();
            let want: Vec<Value> = case
                .get("door")
                .map(|door| json!({ "op": door["op"], "args": door["args"] }))
                .into_iter()
                .collect();
            assert_eq!(asked, want, "{name}");

            let response = match got {
                Ok(response) => response,
                Err(why) => {
                    assert_eq!(case["left"], why, "{name}");
                    left += 1;
                    continue;
                }
            };
            assert!(case.get("left").is_none(), "{name}: answered");
            answered += 1;
            let want = case.get("rust").unwrap_or(case);
            assert_eq!(want["status"], response.status().as_u16(), "{name}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let (token, body) = cut(std::str::from_utf8(&body).unwrap());
            assert_eq!(body, want["body"].as_str().unwrap(), "{name}");
            let Some(token) = token else {
                assert_eq!(tokens.counts().tokens, 0, "{name}");
                continue;
            };
            if case.get("token").is_none() {
                // Node left the address as it was; the link made here stands for it.
                let Found::Entry(entry) = tokens.resolve(&token, "203.0.113.9", 1) else {
                    panic!("{name}: a link nobody can use");
                };
                assert!(case["body"].as_str().unwrap().contains(&*entry.resource));
                continue;
            }
            let mut stands_for = case["token"].clone();
            let uses = stands_for.as_object_mut().unwrap().remove("uses").unwrap();
            for used in uses.as_array().unwrap() {
                let found = tokens.resolve(&token, used[0].as_str().unwrap(), 1);
                match found {
                    Found::Entry(entry) => {
                        assert_eq!(used[1], true, "{name}: {}", used[0]);
                        assert_eq!(told(&token, &entry), stands_for, "{name}");
                    }
                    _ => assert_eq!(used[1], false, "{name}: {}", used[0]),
                }
            }
        }
        *links.conn.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&folder);
        assert!(
            answered >= 150 && left >= 28,
            "{answered} answered, {left} left"
        );
    }

    #[tokio::test]
    async fn what_node_must_answer_is_not_asked_for() {
        let links = Arc::new(PlayLinks::new(PathBuf::from("no such folder/database.db")));
        let secret = Secret::from_value("the secret of this test");
        let door = Door(Node {
            says: None,
            asked: Mutex::default(),
        });
        let (stamp, tokens) = (Stamp::default(), StreamTokens::default());
        let mut part = HeaderMap::new();
        part.insert(header::RANGE, "bytes=0-1".parse().unwrap());
        for (links_work, headers, why) in [
            (false, HeaderMap::new(), "links_in_node"),
            (true, part, "range"),
            (true, HeaderMap::new(), "database"),
        ] {
            let ctx = Ctx {
                viewer: "user:1",
                secret: &secret,
                links_work,
            };
            let http = api::Asked {
                method: &Method::GET,
                headers: &headers,
                secure: false,
            };
            let asked = Asked::read(PLAY, Some("id=7&title=T&category=C&itemId=1")).unwrap();
            let got = links
                .answer(asked, &http, &stamp, &ctx, &tokens, &door)
                .await;
            assert_eq!(got.err(), Some(why));
        }
        assert!(door.0.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn an_address_never_stays_in_an_answer() {
        let link = |answer: &str| with_link(answer, |address| format!("[{}]", address.len()));
        for (answer, want) in [
            (
                r#"{"js":{"cmd":"abc","n":1}}"#,
                Some(r#"{"js":{"cmd":"[3]","n":1}}"#),
            ),
            (
                r#"{"js":{"n":1},"cmd":"abc"}"#,
                Some(r#"{"js":{"n":1,"cmd":"[3]"},"cmd":"[3]"}"#),
            ),
            (r#"{"js":{"cmd":"a\"b"}}"#, Some(r#"{"js":{"cmd":"[3]"}}"#)),
            (r#"{"cmd":"abc","js":0}"#, Some(r#"{"cmd":"[3]","js":0}"#)),
            (r#"{"js":{"cmd":{"u":"http://a"}}}"#, None),
            (r#"{"js":1,"cmd":"abc"}"#, None),
            (r#"{"js":1}"#, Some(r#"{"js":1}"#)),
            (r#"["http://a"]"#, None),
            (r#""http://a""#, None),
            ("7", None),
        ] {
            assert_eq!(link(answer).as_deref(), want, "{answer}");
        }
    }

    #[test]
    fn an_item_is_found_in_its_list() {
        let list = r#" [{"stream_id":1,"x":[{"stream_id":2}]}, {"stream_id":"2","name":"b"},null,{"stream_id":2}]"#;
        assert_eq!(item_of(list, "2").unwrap()["name"], "b");
        assert_eq!(item_of(list, "1").unwrap()["x"][0]["stream_id"], 2);
        for (list, id) in [
            (list, "3"),
            ("[]", "1"),
            ("{\"a\":1}", "1"),
            ("[1", "1"),
            ("", ""),
        ] {
            assert!(item_of(list, id).is_none(), "{list} {id}");
        }
    }
}
