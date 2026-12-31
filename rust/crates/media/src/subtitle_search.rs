//! The subtitle sites (src/content/opensubtitles.ts, subdl.ts, gestdown.ts, and the subtitle search in
//! src/content/library/jellyfin.ts): the same questions Node asks them, and what they answer.
//!
//! - **A key, a login or a session is never in an answer, a log line or an error**: the types that hold
//!   one have no Debug. SubDL writes the key into its links; only their path is kept.
//! - **Downloads are counted by the sites**, per day and account. So one is asked for once: what came back
//!   is stored (subtitles.rs), and a question that went out is never left to Node, which would ask again.
//!   A link OpenSubtitles gave is kept until its file came: the link is what counts.
//! - A viewer's logins go one at a time, only when a download needs one; one that failed is not tried
//!   again for `LOGIN_AGAIN`. Nobody waits for another viewer's.
//! - While OpenSubtitles' downloads fail its files come last (`Down`).
//! - Everything asked for is at a public address, whatever a site's answer names; Jellyfin's is the
//!   owner's own setting. On a redirect to another server the keys stay behind.
//! - An answer is read up to a limit, packed or not. Of what a site found at most `RESULTS_MAX` are taken,
//!   with names of at most `RELEASE_MAX` characters (Node: all of it).
//!
//! Unlike Node, a file OpenSubtitles does not send within `FILE_LIMIT` is given up.

use crate::api::object;
use crate::jellyfin_relay::Ids;
use crate::local_files::{Config, js_number};
use crate::secret::Secret;
use crate::settings::{js_string, js_trim};
use crate::stream_playlist::AXIOS;
use crate::subtitle_text::{
    Id, TEXT_MAX, ZIP_MAX, cut, is_gestdown_id, is_jellyfin_id, is_subdl_path, language_name,
    shortened, text_in_zip, utf8,
};
use crate::subtitles::memory::{Kept, Shared};
use crate::title_clean::Rules;
use crate::upstream::{self, Facts, Got, Limits, Reach, Upstream};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, StatusCode};
use portalcast_base::refused_keys;
use portalcast_net::outcome::truthy;
use regex::Regex;
use serde_json::{Value, json};
use std::fmt::Write;
use std::io::Read;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::timeout;
use url::Url;

const OPEN_SUBTITLES: &str = "https://api.opensubtitles.com/api/v1";
const SUBDL: &str = "https://api.subdl.com/api/v1/subtitles";
const SUBDL_FILES: &str = "https://dl.subdl.com";
const GESTDOWN: &str = "https://api.gestdown.info";
/// What this server calls itself: at OpenSubtitles and Gestdown, and at SubDL.
const AGENT: &str = "PortalCast v1";
const SUBDL_AGENT: &str = "PortalCast-Server";

/// As Node waits for a site, and for a file from it.
const LIMIT: Duration = Duration::from_secs(8);
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(15);
const FILE_LIMIT: Duration = Duration::from_secs(30);
const JELLYFIN_SEARCH_LIMIT: Duration = Duration::from_secs(30);
const JELLYFIN_FILE_LIMIT: Duration = Duration::from_secs(60);
const ANSWER_MAX: usize = 4 * 1024 * 1024;
const FILE_MAX: usize = 5 * 1024 * 1024;
const REDIRECTS: usize = 10;
/// OpenSubtitles' own is 24 hours.
const SESSION_FOR: Duration = Duration::from_secs(23 * 60 * 60);
const SESSIONS: usize = 1024 * 1024;
const LOGIN_AGAIN: Duration = Duration::from_secs(60);
/// OpenSubtitles' links work for three hours.
const LINK_FOR: Duration = Duration::from_secs(60 * 60);
const LINKS: usize = 256 * 1024;

const RESULTS_MAX: usize = 100;
const RELEASE_MAX: usize = 300;
const LANGUAGE_MAX: usize = 40;
/// Far more than any id a site gives.
const ID_MAX: usize = 260;

/// For the sites, and for what is asked of Jellyfin here. No connection is kept: a request on one that has
/// just closed would be asked again, or lost when it was a download or a login.
pub const LIMITS: Limits = Limits {
    idle_per_host: 0,
    first_byte: Duration::from_secs(120),
    silent: Duration::from_secs(120),
    ..Limits::IMAGES
};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ── keys ────────────────────────────────────────────────────────────────────────

/// A key the server has of its own.
#[derive(Clone, Default)]
pub enum ServerKey {
    #[default]
    None,
    Known(String),
    /// There is one, and only Node can read it: what needs it is Node's.
    InNode,
}

impl ServerKey {
    /// `setting`: what Admin or the environment says ("" for nothing); `node_has_one`: the stamp's word.
    pub fn of(setting: &str, node_has_one: bool) -> ServerKey {
        if !setting.is_empty() {
            ServerKey::Known(setting.into())
        } else if node_has_one {
            ServerKey::InNode
        } else {
            ServerKey::None
        }
    }

    /// The viewer's own key, else this one. Err: only Node has it.
    pub fn or_own(&self, own: Option<String>) -> Result<Option<String>, &'static str> {
        match (own, self) {
            (Some(own), _) => Ok(Some(own)),
            (None, ServerKey::None) => Ok(None),
            (None, ServerKey::Known(key)) => Ok(Some(key.clone())),
            (None, ServerKey::InNode) => Err("server_key"),
        }
    }
}

#[derive(Clone, Default)]
pub struct ServerKeys {
    pub open_subtitles: ServerKey,
    pub subdl: ServerKey,
}

/// A viewer's OpenSubtitles login, as it is stored.
#[derive(Clone, PartialEq)]
pub struct Account {
    pub username: String,
    /// Sealed (crypto.rs).
    pub password: String,
}

// ── one request ─────────────────────────────────────────────────────────────────

struct SiteAsk<'a> {
    /// For the log.
    site: &'static str,
    method: Method,
    url: &'a str,
    headers: Vec<(&'static str, &'a str)>,
    body: Option<String>,
    limit: Duration,
    /// The most bytes that are read.
    most: usize,
}

impl<'a> SiteAsk<'a> {
    fn get(site: &'static str, url: &'a str, agent: &'a str) -> SiteAsk<'a> {
        SiteAsk {
            site,
            method: Method::GET,
            url,
            headers: vec![
                ("accept", "application/json, text/plain, */*"),
                ("user-agent", agent),
            ],
            body: None,
            limit: LIMIT,
            most: ANSWER_MAX,
        }
    }
}

/// None: one of them cannot be sent as a header.
fn header_map(headers: &[(&'static str, &str)]) -> Option<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let value = HeaderValue::from_str(value).ok()?;
        map.insert(HeaderName::from_static(name), value);
    }
    map.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    Some(map)
}

/// A whole body of at most `most` bytes, unpacked.
async fn whole(got: Got, most: usize) -> Result<Vec<u8>, &'static str> {
    let coding = got.headers.get(header::CONTENT_ENCODING);
    let coding = coding.map(|c| c.as_bytes().to_ascii_lowercase());
    let bytes = Limited::new(got.body, most).collect().await;
    let bytes = bytes
        .map_err(|_| "it broke off, or is too large")?
        .to_bytes();
    match coding.as_deref() {
        None | Some(b"" | b"identity") => Ok(bytes.to_vec()),
        Some(b"gzip" | b"x-gzip") => {
            let mut text = Vec::new();
            let mut unpacked = flate2::read::MultiGzDecoder::new(&*bytes).take(most as u64 + 1);
            let read = unpacked.read_to_end(&mut text);
            if read.is_err() || text.len() > most {
                return Err("packed in a way that cannot be read");
            }
            Ok(text)
        }
        Some(_) => Err("packed in another way"),
    }
}

/// encodeURIComponent.
fn component(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

/// A query as axios writes one.
fn with_query(address: &str, params: &[(&str, &str)]) -> String {
    let encoded = |text: &str| {
        component(text)
            .replace("%3A", ":")
            .replace("%24", "$")
            .replace("%2C", ",")
            .replace("%20", "+")
    };
    let pairs = params.iter();
    let pairs = pairs.map(|(name, value)| format!("{name}={}", encoded(value)));
    format!("{address}?{}", pairs.collect::<Vec<_>>().join("&"))
}

/// A number as JavaScript writes it.
fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        (n as i64).into()
    } else {
        n.into()
    }
}

/// A value of a site's answer as it goes on.
fn as_js(value: &Value) -> Value {
    match value.as_f64() {
        Some(n) if value.is_f64() => number(n),
        _ => value.clone(),
    }
}

/// `value || other`.
fn or(value: Option<&Value>, other: impl Into<Value>) -> Value {
    let value = value.filter(|v| truthy(v));
    value.map_or_else(|| other.into(), as_js)
}

/// `Number(value) || 0`.
fn count(value: Option<&Value>) -> f64 {
    let n = match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => js_number(text).unwrap_or(0.0),
        Some(Value::Bool(true)) => 1.0,
        _ => 0.0,
    };
    if n.is_nan() { 0.0 } else { n }
}

/// `String(a ?? b ?? other)`.
fn text_or(values: &[Option<&Value>], other: &str) -> String {
    let given = values.iter().flatten().find(|v| !v.is_null());
    given.map_or_else(|| other.into(), |v| js_string(v))
}

// ── a result ────────────────────────────────────────────────────────────────────

/// SubtitleResult.
#[derive(Clone, Debug)]
pub struct Found {
    pub id: Option<Value>,
    /// OpenSubtitles' number of the file; 0 for the others.
    pub file: Option<Value>,
    pub download: String,
    pub source: &'static str,
    pub language: Value,
    pub release: Value,
    pub downloads: Value,
    /// Made for this very file; None: the site does not say.
    pub is_exact: Option<bool>,
    /// How many viewers kept it on, and the timing they used.
    pub kept: Option<(usize, i64)>,
}

/// A text or a number of a site's, not longer than it has to be.
fn plain(value: &Value, most: usize) -> Value {
    match value {
        Value::String(text) => shortened(text, most).into(),
        Value::Array(_) | Value::Object(_) => "".into(),
        value => value.clone(),
    }
}

/// What is taken of a site's results: the first ones, their texts cut.
fn taken(found: Vec<Found>) -> Vec<Found> {
    let usable = found.into_iter().filter(|f| f.download.len() <= ID_MAX);
    let cut = usable.take(RESULTS_MAX).map(|f| Found {
        id: f.id.map(|id| plain(&id, ID_MAX)),
        file: f.file.map(|file| plain(&file, ID_MAX)),
        language: plain(&f.language, LANGUAGE_MAX),
        release: plain(&f.release, RELEASE_MAX),
        downloads: plain(&f.downloads, LANGUAGE_MAX),
        ..f
    });
    cut.collect()
}

impl Found {
    /// About how many bytes it takes in memory.
    pub fn size(&self) -> usize {
        let length = |value: &Value| value.as_str().map_or(0, str::len);
        let texts = [&self.language, &self.release, &self.downloads];
        let ids = [&self.id, &self.file].into_iter().flatten();
        let texts: usize = texts.into_iter().chain(ids).map(length).sum();
        size_of::<Found>() + self.download.len() + texts
    }

    pub fn json(&self) -> String {
        object(&[
            ("id", self.id.clone()),
            ("fileId", self.file.clone()),
            ("downloadId", Some(self.download.as_str().into())),
            ("source", Some(self.source.into())),
            ("language", Some(self.language.clone())),
            ("releaseName", Some(self.release.clone())),
            ("downloadCount", Some(self.downloads.clone())),
            ("exactMatch", self.is_exact.map(Value::from)),
            ("kept", self.kept.map(|(count, _)| count.into())),
            ("keptDelayMs", self.kept.map(|(_, delay)| delay.into())),
        ])
    }
}

/// What is looked for.
#[derive(Clone)]
pub struct Wanted {
    /// Without release words (`Rules::strip_release_noise`).
    pub title: String,
    pub year: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// Two or three letters, and perhaps a country.
    pub language: Option<String>,
    /// The file's own (subtitles.rs movie_hash).
    pub hash: Option<String>,
}

impl Wanted {
    fn language(&self) -> &str {
        self.language.as_deref().unwrap_or("en")
    }

    /// Its first two letters.
    fn two_letters(&self) -> &str {
        self.language().get(..2).unwrap_or("en")
    }

    /// `year`, `season_number` and `episode_number` as two of the sites take them.
    fn numbers(&self) -> Vec<(&'static str, String)> {
        let named = |name, n: Option<u32>| n.map(|n| (name, n.to_string()));
        let year = self.year.clone().map(|year| ("year", year));
        let season = named("season_number", self.season);
        let episode = named("episode_number", self.episode);
        [year, season, episode].into_iter().flatten().collect()
    }
}

// ── OpenSubtitles' downloads ────────────────────────────────────────────────────

const DOWN_FIRST_MS: u64 = 15 * 60 * 1000;
const DOWN_MOST_MS: u64 = 6 * 60 * 60 * 1000;

/// Its downloads fail while its search still answers. Each failure in a row doubles the while its files
/// come last; one that works ends it.
#[derive(Default)]
struct Down {
    until: u64,
    in_a_row: u32,
}

impl Down {
    fn is_on(&self, now: u64) -> bool {
        now < self.until
    }

    /// noteOpenSubtitlesDownload; `is_shared`: without a login, from the server's own daily pool.
    fn note(&mut self, status: Option<u16>, is_shared: bool, now: u64) {
        let Some(status) = status else {
            *self = Down::default();
            return;
        };
        if status >= 500 || (is_shared && matches!(status, 406 | 429)) {
            self.in_a_row = (self.in_a_row + 1).min(16);
            let how_long = (DOWN_FIRST_MS << (self.in_a_row - 1)).min(DOWN_MOST_MS);
            self.until = self.until.max(now + how_long);
        }
    }
}

struct Session {
    /// The login it was made with: another one needs a session of its own.
    of: Account,
    token: String,
    base: String,
}

/// The name refused_keys.rs knows OpenSubtitles by.
pub const OPEN_SUBTITLES_KEY: &str = "opensubtitles";

/// What a download came to.
pub enum Fetched {
    Text(String),
    /// OpenSubtitles gave no link.
    NoLink,
    /// Nothing, or no subtitle in it.
    Nothing,
    /// It broke on the way, where Node fails as a whole.
    Broken,
}

pub struct Search {
    upstream: Arc<Upstream>,
    /// By the viewer's number.
    sessions: Kept<Arc<Session>>,
    /// Logins that failed a moment ago.
    refused: Kept<Account>,
    logins: Shared<Option<Arc<Session>>>,
    /// Links whose file has not come yet, by the file's number.
    links: Kept<String>,
    down: Mutex<Down>,
}

impl Search {
    pub fn new(upstream: Arc<Upstream>) -> Search {
        Search {
            upstream,
            sessions: Kept::new(SESSION_FOR, SESSIONS),
            refused: Kept::new(LOGIN_AGAIN, SESSIONS),
            logins: Shared::default(),
            links: Kept::new(LINK_FOR, LINKS),
            down: Mutex::default(),
        }
    }

    /// openSubtitlesDownloadsFailing.
    pub fn is_down(&self, now: u64) -> bool {
        locked(&self.down).is_on(now)
    }

    /// The answer's status and body; None when there is no whole one in time. Redirects of a GET are
    /// followed.
    async fn ask(&self, ask: SiteAsk<'_>) -> Option<(StatusCode, Vec<u8>)> {
        let site = ask.site;
        let answer = timeout(ask.limit, self.ask_all(ask)).await;
        let why = match answer {
            Ok(Ok(answer)) => return Some(answer),
            Ok(Err(why)) => why,
            Err(_) => "no answer in time".into(),
        };
        let event = json!({ "event": "subtitle_site_failed", "site": site, "error": why });
        crate::log(event);
        None
    }

    async fn ask_all(&self, ask: SiteAsk<'_>) -> Result<(StatusCode, Vec<u8>), String> {
        let mut url = Url::parse(ask.url).map_err(|_| "its address")?;
        let mut headers = header_map(&ask.headers).ok_or("a key that cannot be sent")?;
        for _ in 0..=REDIRECTS {
            let body = ask.body.clone().map(|text| {
                Full::new(Bytes::from(text))
                    .map_err(|never| match never {})
                    .boxed_unsync()
            });
            let request = upstream::Ask {
                method: ask.method.clone(),
                url: &url,
                headers: headers.clone(),
                body,
                reach: Reach::Public,
                first_byte: None,
            };
            let got = self.upstream.open(request, &Facts::default()).await;
            let got = got.map_err(|failed| failed.to_string())?;
            let is_moved = ask.method == Method::GET && got.status.is_redirection();
            let next = got.headers.get(header::LOCATION).filter(|_| is_moved);
            let next = next.and_then(|next| next.to_str().ok());
            let Some(next) = next.map(|next| url.join(next)) else {
                let status = got.status;
                return Ok((status, whole(got, ask.most).await?));
            };
            let next = next.map_err(|_| "a redirect to nowhere")?;
            if next.origin() != url.origin() {
                for name in ["api-key", "authorization"] {
                    headers.remove(name);
                }
            }
            url = next;
        }
        Err("too many redirects".into())
    }

    /// The same, as JSON; Null for what is none. Err: no answer, or its status when that is an error.
    async fn ask_json(&self, ask: SiteAsk<'_>) -> Result<Value, Option<u16>> {
        let site = ask.site;
        let (status, body) = self.ask(ask).await.ok_or(None)?;
        if !status.is_success() {
            let status = status.as_u16();
            let event = json!({ "event": "subtitle_site_refused", "site": site, "status": status });
            crate::log(event);
            return Err(Some(status));
        }
        Ok(serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    // ── OpenSubtitles ──

    fn open_subtitles<'a>(method: Method, url: &'a str, key: &'a str) -> SiteAsk<'a> {
        SiteAsk {
            method,
            headers: vec![
                ("api-key", key),
                ("content-type", "application/json"),
                // Anything else there and a POST gets an error page.
                ("accept", "application/json"),
                ("user-agent", AGENT),
            ],
            ..SiteAsk::get("opensubtitles", url, AGENT)
        }
    }

    /// searchSubtitles.
    pub async fn in_open_subtitles(&self, wanted: &Wanted, key: Option<&str>) -> Vec<Found> {
        let Some(key) = key else {
            return Vec::new();
        };
        let numbers = wanted.numbers();
        let mut params = vec![
            ("query", wanted.title.as_str()),
            ("languages", wanted.language()),
        ];
        params.extend(numbers.iter().map(|(name, value)| (*name, value.as_str())));
        params.extend(wanted.hash.as_deref().map(|hash| ("moviehash", hash)));
        let url = with_query(&format!("{OPEN_SUBTITLES}/subtitles"), &params);
        let ask = Self::open_subtitles(Method::GET, &url, key);
        let answer = self.ask_json(ask).await;
        if matches!(answer, Ok(_) | Err(Some(401 | 403))) {
            refused_keys::note(OPEN_SUBTITLES_KEY, key, answer.is_err());
        }
        let Ok(answer) = answer else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for row in answer["data"].as_array().into_iter().flatten() {
            let about = &row["attributes"];
            let file = &about["files"][0];
            if !truthy(file) {
                continue;
            }
            let id = file.get("file_id");
            let release = about.get("release").filter(|r| truthy(r));
            found.push(Found {
                id: row.get("id").map(as_js),
                file: id.map(as_js),
                download: format!("os:{}", id.map_or("undefined".into(), js_string)),
                source: "opensubtitles",
                language: or(about.get("language"), "unknown"),
                release: or(release.or(file.get("file_name")), "Subtitle"),
                downloads: or(about.get("download_count"), 0),
                is_exact: Some(about["moviehash_match"] == Value::Bool(true)),
                kept: None,
            });
        }
        found.sort_by(|a, b| {
            let downloads = |f: &Found| count(Some(&f.downloads));
            let exact = b.is_exact.cmp(&a.is_exact);
            exact.then_with(|| downloads(b).total_cmp(&downloads(a)))
        });
        taken(found)
    }

    /// loginOpenSubtitlesUser.
    async fn log_in(&self, account: &Account, secret: &Secret, key: &str) -> Option<Session> {
        let password = crate::crypto::decrypt(&secret.encryption_key(), &account.password)?;
        let url = format!("{OPEN_SUBTITLES}/login");
        let body = object(&[
            ("username", Some(account.username.as_str().into())),
            ("password", Some(password.into())),
        ]);
        let ask = SiteAsk {
            body: Some(body),
            ..Self::open_subtitles(Method::POST, &url, key)
        };
        let answer = self.ask_json(ask).await.ok()?;
        let token = answer.get("token").filter(|token| truthy(token))?;
        // The server it wants this account's downloads at: one of its own.
        let is_own = |host: &&str| {
            let before = host.strip_suffix("opensubtitles.com");
            let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"-.".contains(&b);
            before.is_some_and(|name| name.is_empty() || name.ends_with('.'))
                && host.bytes().all(is_plain)
        };
        let host = answer["base_url"].as_str().filter(is_own);
        Some(Session {
            of: account.clone(),
            token: js_string(token),
            base: host.map_or(OPEN_SUBTITLES.into(), |h| format!("https://{h}/api/v1")),
        })
    }

    /// getUserSession.
    async fn session(
        &self,
        user: i64,
        account: &Account,
        secret: &Secret,
        key: &str,
    ) -> Option<Arc<Session>> {
        let of = user.to_string();
        let held = || self.sessions.get(&of).filter(|s| s.of == *account);
        if let Some(held) = held() {
            return Some(held);
        }
        // The stored password's own text: another one is another login.
        let login = format!("{of} {}", account.password);
        let work = async {
            if let Some(held) = held() {
                return Some(held);
            }
            if self.refused.get(&of).is_some_and(|a| a == *account) {
                return None;
            }
            let size = 2 * (account.username.len() + account.password.len());
            let Some(made) = self.log_in(account, secret, key).await else {
                self.refused.put(&of, account.clone(), size);
                return None;
            };
            let made = Arc::new(made);
            let size = size + made.token.len() + made.base.len();
            self.sessions.put(&of, made.clone(), size);
            Some(made)
        };
        self.logins.run(&login, work).await
    }

    async fn ask_link(
        &self,
        file: u64,
        session: Option<&Session>,
        key: &str,
    ) -> Result<Option<String>, Option<u16>> {
        let base = session.map_or(OPEN_SUBTITLES, |s| &s.base);
        let url = format!("{base}/download");
        let bearer = session.map(|s| format!("Bearer {}", s.token));
        let mut ask = SiteAsk {
            body: Some(format!("{{\"file_id\":{file}}}")),
            ..Self::open_subtitles(Method::POST, &url, key)
        };
        if let Some(bearer) = &bearer {
            ask.headers.push(("authorization", bearer));
        }
        let answer = self.ask_json(ask).await?;
        let link = answer.get("link").filter(|link| truthy(link));
        if link.is_some() {
            let now = crate::time::now_ms();
            locked(&self.down).note(None, session.is_none(), now);
        }
        Ok(link.map(js_string))
    }

    /// resolveSubtitleDownloadUrl: with the viewer's own login and its daily number, when they have one.
    async fn link(
        &self,
        file: u64,
        login: Option<(i64, &Account)>,
        secret: &Secret,
        key: &str,
    ) -> Option<String> {
        let session = match login {
            Some((user, account)) => self.session(user, account, secret, key).await,
            None => None,
        };
        let mut status = match self.ask_link(file, session.as_deref(), key).await {
            Ok(link) => return link,
            Err(status) => status,
        };
        let mut is_shared = session.is_none();
        if let (Some(401), Some(_), Some((user, _))) = (status, &session, login) {
            // It ended early, or was taken back: once more without it.
            self.sessions.forget(&user.to_string());
            match self.ask_link(file, None, key).await {
                Ok(link) => return link,
                // What the pool all share answered counts against it.
                Err(Some(again)) => (status, is_shared) = (Some(again), true),
                Err(None) => {}
            }
        }
        if status.is_some() {
            let now = crate::time::now_ms();
            locked(&self.down).note(status, is_shared, now);
        }
        None
    }

    async fn open_subtitles_file(&self, file: u64, with: &With) -> Fetched {
        let Some(key) = with.key.as_deref() else {
            return Fetched::NoLink;
        };
        let login = with.login.as_ref();
        let login = login.map(|(user, account)| (*user, account));
        let number = file.to_string();
        let link = match self.links.get(&number) {
            Some(link) => link,
            None => {
                let Some(link) = self.link(file, login, &with.secret, key).await else {
                    return Fetched::NoLink;
                };
                self.links.put(&number, link.clone(), link.len());
                link
            }
        };
        let ask = SiteAsk {
            limit: FILE_LIMIT,
            most: FILE_MAX,
            ..SiteAsk::get("opensubtitles file", &link, AXIOS)
        };
        let answer = self.ask(ask).await;
        if answer.is_some() {
            self.links.forget(&number);
        }
        match answer {
            Some((status, body)) if status.is_success() => Fetched::Text(utf8(&body)),
            Some(_) => Fetched::Nothing,
            // The link is kept: the next try is not counted.
            None => Fetched::Broken,
        }
    }

    // ── SubDL ──

    /// searchSubdl.
    pub async fn in_subdl(&self, wanted: &Wanted, key: Option<&str>) -> Vec<Found> {
        let Some(key) = key else {
            return Vec::new();
        };
        let is_show = wanted.season.is_some() || wanted.episode.is_some();
        let language = wanted.two_letters().to_ascii_uppercase();
        let numbers = wanted.numbers();
        let mut params = vec![
            ("api_key", key),
            ("film_name", wanted.title.as_str()),
            ("type", if is_show { "tv" } else { "movie" }),
            ("languages", language.as_str()),
            ("subs_per_page", "30"),
        ];
        params.extend(numbers.iter().map(|(name, value)| (*name, value.as_str())));
        let url = with_query(SUBDL, &params);
        let ask = SiteAsk::get("subdl", &url, SUBDL_AGENT);
        let Ok(answer) = self.ask_json(ask).await else {
            return Vec::new();
        };
        if !truthy(&answer["status"]) {
            return Vec::new();
        }
        let mut found = Vec::new();
        for row in answer["subtitles"].as_array().into_iter().flatten() {
            let link = text_or(&[row.get("url")], "");
            let path = link.split(['?', '#']).next().unwrap_or("");
            if !is_subdl_path(path) {
                continue;
            }
            let id = format!("subdl:{path}");
            let languages = [row.get("lang"), row.get("language")];
            let language = wanted.language.as_deref().unwrap_or("unknown");
            let language = text_or(&languages, language).to_lowercase();
            let names = [row.get("release_name"), row.get("name")];
            found.push(Found {
                id: Some(id.as_str().into()),
                file: Some(0.into()),
                download: id,
                source: "subdl",
                language: language.into(),
                release: text_or(&names, "Subtitle").into(),
                downloads: 0.into(),
                is_exact: None,
                kept: None,
            });
        }
        taken(found)
    }

    /// downloadSubdlText.
    async fn subdl_file(&self, path: &str, key: Option<&str>) -> Fetched {
        let Some(key) = key else {
            return Fetched::Nothing;
        };
        let url = with_query(&format!("{SUBDL_FILES}{path}"), &[("api_key", key)]);
        let ask = SiteAsk {
            limit: DOWNLOAD_LIMIT,
            most: ZIP_MAX,
            ..SiteAsk::get("subdl file", &url, SUBDL_AGENT)
        };
        let zip = match self.ask(ask).await {
            Some((status, zip)) if status.is_success() => zip,
            _ => return Fetched::Nothing,
        };
        let text = tokio::task::spawn_blocking(move || text_in_zip(&zip)).await;
        text.ok().flatten().map_or(Fetched::Nothing, Fetched::Text)
    }

    // ── Gestdown ──

    /// searchGestdown: episodes only.
    pub async fn in_gestdown(&self, wanted: &Wanted, rules: &Rules) -> Vec<Found> {
        self.of_show(wanted, rules).await.unwrap_or_default()
    }

    async fn of_show(&self, wanted: &Wanted, rules: &Rules) -> Option<Vec<Found>> {
        let (season, episode) = (wanted.season?, wanted.episode?);
        let title = component(&cut(&wanted.title, 100)?);
        let url = format!("{GESTDOWN}/shows/search/{title}");
        let ask = SiteAsk::get("gestdown", &url, AGENT);
        let listed = self.ask_json(ask).await.ok()?;
        let title = plain_name(&wanted.title, rules);
        // Those whose name is the title.
        let mut shows: Vec<(String, &str)> = Vec::new();
        for show in listed["shows"].as_array().into_iter().flatten() {
            let id = text_or(&[show.get("id")], "");
            if !is_gestdown_id(&id) {
                continue;
            }
            let Some(name) = show["name"].as_str() else {
                continue;
            };
            if plain_name(name, rules) == title {
                shows.push((id, name));
            }
        }
        // One with the year in its name, else the first.
        let year = wanted.year.as_deref();
        let is_of_year = |show: &&(String, &str)| year.is_some_and(|year| show.1.contains(year));
        let (show, _) = shows.iter().find(is_of_year).or(shows.first())?;
        let language = component(&language_name(wanted.two_letters())?);
        let url = format!("{GESTDOWN}/subtitles/get/{show}/{season}/{episode}/{language}");
        let ask = SiteAsk::get("gestdown", &url, AGENT);
        let answer = self.ask_json(ask).await.ok()?;
        let mut found = Vec::new();
        for row in answer["matchingSubtitles"].as_array().into_iter().flatten() {
            let id = text_or(&[row.get("subtitleId")], "");
            if !row.get("completed").is_some_and(truthy) || !is_gestdown_id(&id) {
                continue;
            }
            let about = [answer["episode"].get("show"), row.get("version")];
            let about = about.into_iter().flatten().filter(|v| truthy(v));
            let is_for_deaf = row.get("hearingImpaired").is_some_and(truthy);
            let more = is_for_deaf.then(|| "HI".to_string());
            let release: Vec<String> = about.map(js_string).chain(more).collect();
            let id = format!("gd:{id}");
            found.push(Found {
                id: Some(id.as_str().into()),
                file: Some(0.into()),
                download: id,
                source: "gestdown",
                language: wanted.language().into(),
                release: release.join(" · ").into(),
                downloads: number(count(row.get("downloadCount"))),
                is_exact: None,
                kept: None,
            });
        }
        found.sort_by(|a, b| {
            let downloads = |f: &Found| count(Some(&f.downloads));
            downloads(b).total_cmp(&downloads(a))
        });
        Some(taken(found))
    }

    /// downloadGestdownText.
    async fn gestdown_file(&self, id: &str) -> Fetched {
        let url = format!("{GESTDOWN}/subtitles/download/{id}");
        let ask = SiteAsk {
            limit: DOWNLOAD_LIMIT,
            most: TEXT_MAX,
            ..SiteAsk::get("gestdown file", &url, AGENT)
        };
        match self.ask(ask).await {
            Some((status, body)) if status.is_success() => Fetched::Text(utf8(&body)),
            Some(_) => Fetched::Nothing,
            None => Fetched::Broken,
        }
    }

    // ── Jellyfin ──

    /// jellyfinFetch, up to its answer's headers. None: not set up, or no answer.
    pub async fn open_jellyfin(
        &self,
        config: &Config,
        path: &str,
        range: Option<&str>,
    ) -> Option<Got> {
        let base = portalcast_net::outcome::base_url(&config.jellyfin_url, &config.jellyfin_key)?;
        let key = js_trim(&config.jellyfin_key);
        let url = Url::parse(&format!("{base}{path}")).ok()?;
        let device = format!(
            r#"MediaBrowser Client="PortalCast", Device="PortalCast Server", DeviceId="portalcast-server", Version="1", Token="{key}""#
        );
        let mut headers = vec![
            ("authorization", device.as_str()),
            ("x-emby-token", key),
            ("accept", "application/json"),
        ];
        headers.extend(range.map(|range| ("range", range)));
        let mut headers = header_map(&headers)?;
        // Bytes of the file, not of a packed one.
        let as_they_are = HeaderValue::from_static("identity");
        headers.insert(header::ACCEPT_ENCODING, as_they_are);
        let ask = upstream::Ask {
            method: Method::GET,
            url: &url,
            headers,
            body: None,
            // The address is the owner's own setting.
            reach: Reach::Trusted,
            first_byte: None,
        };
        match self.upstream.open(ask, &Facts::default()).await {
            // `redirect: "error"`.
            Ok(got) => {
                let is_moved = matches!(got.status.as_u16(), 301 | 302 | 303 | 307 | 308);
                (!is_moved).then_some(got)
            }
            Err(failed) => {
                let why = failed.to_string();
                let event =
                    json!({ "event": "subtitle_site_failed", "site": "jellyfin", "error": why });
                crate::log(event);
                None
            }
        }
    }

    async fn jellyfin_text(
        &self,
        config: &Config,
        path: &str,
        limit: Duration,
        most: usize,
    ) -> Option<Vec<u8>> {
        let read = async {
            let got = self.open_jellyfin(config, path, None).await?;
            if !got.status.is_success() {
                return None;
            }
            whole(got, most).await.ok()
        };
        timeout(limit, read).await.ok().flatten()
    }

    /// jellyfinSubtitleSearch: what Jellyfin's own plugins find for one of its items.
    pub async fn in_jellyfin(&self, wanted: &Wanted, config: &Config, item: &str) -> Vec<Found> {
        let Some(language) = three_letters(wanted.two_letters()) else {
            return Vec::new();
        };
        let path = format!("/Items/{item}/RemoteSearch/Subtitles/{language}");
        let text = self.jellyfin_text(config, &path, JELLYFIN_SEARCH_LIMIT, ANSWER_MAX);
        let answer = text.await.unwrap_or_default();
        let answer: Value = serde_json::from_slice(&answer).unwrap_or(Value::Null);
        let mut found = Vec::new();
        for row in answer.as_array().into_iter().flatten() {
            let Some(id) = row["Id"].as_str().filter(|id| is_jellyfin_id(id)) else {
                continue;
            };
            let name = row.get("Name").filter(|n| truthy(n));
            let name = js_string(&or(name.or(row.get("Comment")), "Subtitle"));
            let name = cut(&name, 200).unwrap_or(name);
            let provider = js_string(&or(row.get("ProviderName"), "Jellyfin"));
            let id = format!("jfsub:{id}");
            found.push(Found {
                id: Some(id.as_str().into()),
                file: Some(0.into()),
                download: id,
                source: "jellyfin",
                language: wanted.language().into(),
                release: format!("{name} · {provider}").into(),
                downloads: number(count(row.get("DownloadCount"))),
                is_exact: Some(row.get("IsHashMatch").is_some_and(truthy)),
                kept: None,
            });
        }
        taken(found)
    }

    /// jellyfinSubtitleText.
    async fn jellyfin_file(&self, id: &str, config: &Config) -> Fetched {
        let path = format!("/Providers/Subtitles/Subtitles/{}", component(id));
        let text = self.jellyfin_text(config, &path, JELLYFIN_FILE_LIMIT, FILE_MAX);
        let text = text.await;
        text.map_or(Fetched::Nothing, |text| Fetched::Text(utf8(&text)))
    }

    /// A subtitle's file from where its id says it is.
    pub async fn download(&self, id: Id<'_>, with: &With) -> Fetched {
        match id {
            Id::OpenSubtitles(file) => self.open_subtitles_file(file, with).await,
            Id::Subdl(path) => self.subdl_file(path, with.key.as_deref()).await,
            Id::Gestdown(id) => self.gestdown_file(id).await,
            Id::Jellyfin(id) => self.jellyfin_file(id, &with.config).await,
        }
    }
}

/// What a download is made with.
pub struct With {
    /// The key for the site it comes from.
    pub key: Option<String>,
    pub login: Option<(i64, Account)>,
    pub secret: Secret,
    pub config: Config,
}

/// gestdown.ts norm: a show's name to compare.
fn plain_name(name: &str, rules: &Rules) -> String {
    static YEAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\([0-9]{4}\)").expect("year pattern"));
    static OTHER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[^a-z0-9]+").expect("name pattern"));
    let name = rules.strip_release_noise(name).to_lowercase();
    let name = YEAR.replace_all(&name, "");
    let name = OTHER.replace_all(&name, " ");
    name.trim_matches(' ').to_string()
}

/// The code Jellyfin's search takes (jellyfin.ts LANG3).
fn three_letters(language: &str) -> Option<&'static str> {
    const CODES: &str = "en eng hi hin ta tam te tel ml mal kn kan bn ben mr mar gu guj pa pan \
        ur urd ar ara es spa pt por fr fre de ger it ita nl dut pl pol ru rus tr tur el gre he heb \
        fa per zh chi ja jpn ko kor th tha vi vie id ind ms may sv swe no nor da dan fi fin ro rum";
    let mut words = CODES.split(' ');
    while let (Some(two), Some(three)) = (words.next(), words.next()) {
        if language.eq_ignore_ascii_case(two) {
            return Some(three);
        }
    }
    None
}

/// Where a Jellyfin file's bytes are, for its hash.
pub fn film_path(rel: &str) -> Option<String> {
    Ids::of(rel).map(|ids| ids.stream())
}

#[cfg(test)]
mod tests {
    use super::*;
    use portalcast_net::testing::sites::{Stub, detoured};

    #[test]
    fn failing_downloads_are_remembered_longer_each_time() {
        const MIN: u64 = 60_000;
        let mut down = Down::default();
        assert!(!down.is_on(1));
        let failures = [
            (0, 15),
            (20, 30),
            (60, 60),
            (130, 120),
            (260, 240),
            (510, 360),
            (900, 360),
        ];
        for (at, minutes) in failures {
            let now = at * MIN;
            down.note(Some(503), false, now);
            assert!(down.is_on(now + minutes * MIN - 1), "{at}");
            assert!(!down.is_on(now + minutes * MIN), "{at}");
        }
        down.note(None, true, 901 * MIN);
        assert!(!down.is_on(901 * MIN));
        // A login's own limit is that viewer's alone.
        down.note(Some(406), false, 0);
        down.note(Some(401), true, 0);
        assert!(!down.is_on(1));
        down.note(Some(429), true, 0);
        assert!(down.is_on(1));
    }

    #[test]
    fn a_query_is_written_as_axios_writes_it() {
        let params = [("query", "Tom & Jerry: 1, $2 é"), ("x", "(a)'~*!")];
        let url = with_query("https://site.invalid/a", &params);
        let want = "https://site.invalid/a?query=Tom+%26+Jerry:+1,+$2+%C3%A9&x=(a)'~*!";
        assert_eq!(url, want);
    }

    #[test]
    fn a_key_only_node_has_leaves_the_request_to_it() {
        let own = Some("own".to_string());
        assert!(matches!(ServerKey::of("set", true), ServerKey::Known(k) if k == "set"));
        assert_eq!(ServerKey::of("", true).or_own(None), Err("server_key"));
        assert_eq!(ServerKey::of("", true).or_own(own.clone()), Ok(own));
        assert_eq!(ServerKey::of("", false).or_own(None), Ok(None));
    }

    #[test]
    fn what_is_taken_of_a_site_is_bounded() {
        let one = |n: usize| Found {
            id: Some(json!({ "odd": [1] })),
            file: Some(n.into()),
            download: if n == 1 {
                "x".repeat(ID_MAX + 1)
            } else {
                format!("os:{n}")
            },
            source: "opensubtitles",
            language: "x".repeat(1000).into(),
            release: "\u{1f600}".repeat(1000).into(),
            downloads: 5.into(),
            is_exact: None,
            kept: None,
        };
        let found = taken((0..500).map(one).collect());
        assert_eq!(found.len(), RESULTS_MAX);
        assert_eq!(found[1].download, "os:2");
        assert_eq!(found[0].id, Some("".into()));
        assert_eq!(found[0].release, "\u{1f600}".repeat(RELEASE_MAX / 2));
        assert_eq!(found[0].language, "x".repeat(LANGUAGE_MAX));
        assert!(found[0].size() > 4 * RELEASE_MAX / 2 && found[0].size() < 2000);
    }

    #[test]
    fn jellyfin_takes_three_letters() {
        assert_eq!(three_letters("EN"), Some("eng"));
        assert_eq!(three_letters("ro"), Some("rum"));
        assert_eq!(three_letters("xx"), None);
    }

    const SECRET: &str = "a secret of this test";

    fn with(user: i64) -> With {
        let secret = Secret::from_value(SECRET);
        let password = crate::crypto::encrypt(&secret.encryption_key(), "word");
        let username = format!("viewer {user}");
        With {
            key: Some("key".into()),
            login: Some((user, Account { username, password })),
            secret,
            config: Config::default(),
        }
    }

    async fn search() -> (Arc<Stub>, Search) {
        let (stub, port) = Stub::start().await;
        (stub, Search::new(detoured(port, LIMITS)))
    }

    const LOGIN: &str = "api.opensubtitles.com/api/v1/login";
    const DOWNLOAD: &str = "api.opensubtitles.com/api/v1/download";
    const FILE: &str = "www.opensubtitles.com/download/a";

    fn link() -> Value {
        json!({ "text": r#"{"link":"https://www.opensubtitles.com/download/a"}"# })
    }

    #[tokio::test]
    async fn a_key_the_site_refuses_is_noted() {
        const KEY: &str = "a-key-that-is-refused";
        let (stub, search) = search().await;
        let wanted = Wanted {
            title: "Amber".into(),
            year: None,
            season: None,
            episode: None,
            language: None,
            hash: None,
        };
        for (status, is_refused) in [(500, false), (403, true), (429, true), (200, false)] {
            let page = json!({ "status": status, "text": r#"{"data":[]}"# });
            stub.show(json!({ "api.opensubtitles.com/api/v1/subtitles": page }));
            assert!(
                search
                    .in_open_subtitles(&wanted, Some(KEY))
                    .await
                    .is_empty()
            );
            let noted = refused_keys::is_refused(OPEN_SUBTITLES_KEY, KEY);
            assert_eq!(noted, is_refused, "{status}");
        }
    }

    #[tokio::test]
    async fn the_shared_pool_is_noted_after_an_ended_session() {
        const VIP_LOGIN: &str = r#"{"token":"yes","base_url":"vip-api.opensubtitles.com"}"#;
        const VIP: &str = "vip-api.opensubtitles.com/api/v1/download";
        let (stub, search) = search().await;
        stub.show(json!({
            LOGIN: { "text": VIP_LOGIN },
            VIP: { "status": 401, "text": "{}" },
            DOWNLOAD: { "status": 429, "text": "{}" },
        }));
        let mut with = with(1);
        with.key = Some("key-of-a-busy-pool".into());
        let fetched = search.download(Id::OpenSubtitles(1), &with).await;
        assert!(matches!(fetched, Fetched::NoLink));
        assert!(search.is_down(crate::time::now_ms()));
    }

    #[tokio::test]
    async fn a_show_without_a_name_is_passed_over() {
        let (stub, search) = search().await;
        let shows =
            r#"{"shows":[{"id":"abcdefghij","name":null},{"id":"klmnopqrst","name":"Amber"}]}"#;
        let rows = r#"{"matchingSubtitles":[{"subtitleId":"s1s1s1s1s1","completed":true}]}"#;
        stub.show(json!({
            "api.gestdown.info/shows/search/Amber": { "text": shows },
            "api.gestdown.info/subtitles/get/klmnopqrst/1/2/English": { "text": rows },
        }));
        let wanted = Wanted {
            title: "Amber".into(),
            year: None,
            season: Some(1),
            episode: Some(2),
            language: None,
            hash: None,
        };
        let rules = crate::title_clean::RulesCache::new().get(None);
        assert_eq!(search.in_gestdown(&wanted, &rules).await.len(), 1);
    }

    #[tokio::test]
    async fn a_login_that_failed_is_not_tried_again_at_once() {
        let (stub, search) = search().await;
        stub.show(json!({
            LOGIN: { "status": 401, "text": "{}" }, DOWNLOAD: link(), FILE: { "text": "text" },
        }));
        let with = with(1);
        // Two at once, and one later: each file comes from the pool all share.
        let (a, b) = tokio::join!(
            search.download(Id::OpenSubtitles(1), &with),
            search.download(Id::OpenSubtitles(2), &with),
        );
        let c = search.download(Id::OpenSubtitles(3), &with).await;
        for fetched in [a, b, c] {
            assert!(matches!(fetched, Fetched::Text(text) if text == "text"));
        }
        assert_eq!(stub.times(LOGIN), 1);
        // Another login is another matter.
        let mut other = self::with(1);
        if let Some((_, account)) = &mut other.login {
            account.username = "new".into();
        }
        search.download(Id::OpenSubtitles(4), &other).await;
        assert_eq!(stub.times(LOGIN), 2);
    }

    #[tokio::test]
    async fn nobody_waits_for_another_viewers_login() {
        let (stub, search) = search().await;
        let login = |wait: u64| json!({ "text": r#"{"token":"yes"}"#, "wait": wait });
        let pages =
            |wait| json!({ LOGIN: login(wait), DOWNLOAD: link(), FILE: { "text": "text" } });
        let (one, two) = (with(1), with(2));
        stub.show(pages(0));
        search.download(Id::OpenSubtitles(1), &one).await;
        stub.show(pages(3000));
        let slow = search.download(Id::OpenSubtitles(2), &two);
        let quick = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            search.download(Id::OpenSubtitles(3), &one).await
        };
        tokio::select! {
            _ = slow => panic!("the login was slower"),
            fetched = quick => assert!(matches!(fetched, Fetched::Text(_))),
        }
    }

    #[tokio::test]
    async fn a_link_that_was_counted_is_used_until_its_file_came() {
        let (stub, search) = search().await;
        let mut with = with(1);
        with.login = None;
        stub.show(json!({ DOWNLOAD: link(), FILE: { "frame": "none" } }));
        let fetched = search.download(Id::OpenSubtitles(1), &with).await;
        assert!(matches!(fetched, Fetched::Broken));
        assert_eq!(stub.times(DOWNLOAD), 1);
        stub.show(json!({ DOWNLOAD: link(), FILE: { "text": "text" } }));
        let fetched = search.download(Id::OpenSubtitles(1), &with).await;
        assert!(matches!(fetched, Fetched::Text(_)));
        assert_eq!(stub.times(DOWNLOAD), 0);
        // It came: the next one is counted.
        search.download(Id::OpenSubtitles(1), &with).await;
        assert_eq!(stub.times(DOWNLOAD), 1);
    }
}
