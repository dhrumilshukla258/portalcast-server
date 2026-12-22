//! subtitles.rs, subtitle_search.rs and subtitle_choices.rs against rust/tests/cases/subtitles.json: every
//! recorded request, in its order, with one stand-in for the sites, the provider and Jellyfin. ffprobe and
//! ffmpeg are rust/tests/cases/stand-in-ffmpeg.mjs (needs `node` on PATH, or `NODE`).

use super::*;
use crate::catalog_route::tests::fill;
use crate::image_cache::tests::TempFolder;
use crate::stream_events::StreamEvents;
use crate::stream_tokens::StreamTokens;
use crate::subtitle_search::ServerKey;
use crate::upstream::{Detour, Place as Host};
use portalcast_base::testing::side_by_side;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const JELLYFIN: &str = "jellyfin.invalid:8096";
const JELLYFIN_WORD: &str = "jellyfin-word";
/// The headers of a question that are compared.
const COMPARED: [&str; 7] = [
    "api-key",
    "authorization",
    "accept",
    "user-agent",
    "content-type",
    "x-emby-token",
    "range",
];

fn cases_folder() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases")
}

fn recorded() -> Value {
    let text = std::fs::read_to_string(cases_folder().join("subtitles.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The programs' stand-in.
pub(crate) fn programs() -> Programs {
    let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
    let script = cases_folder().join("stand-in-ffmpeg.mjs");
    let of = |name: &str| vec![node.clone(), script.clone().into(), name.into()];
    Programs {
        probe: of("ffprobe"),
        convert: of("ffmpeg"),
    }
}

fn no_programs() -> Programs {
    let none = || vec!["no-such-program-here".into()];
    Programs {
        probe: none(),
        convert: none(),
    }
}

/// What a page or a file of the recording holds.
fn bytes_of(page: &Value) -> Vec<u8> {
    let mut bytes = if let Some(text) = page["text"].as_str() {
        text.as_bytes().to_vec()
    } else if let Some(packed) = page["b64"].as_str() {
        crate::crypto::base64_decode(packed).unwrap()
    } else {
        let length = page["n"].as_u64().unwrap_or(0);
        (0..length).map(|i| (i % 251) as u8).collect()
    };
    let pad = usize::try_from(page["pad"].as_u64().unwrap_or(0)).unwrap();
    bytes.resize(bytes.len().max(pad), b' ');
    bytes
}

/// Everyone who is asked: a page is found by its host and path.
#[derive(Default)]
pub(crate) struct Stub {
    pub pages: Mutex<Value>,
    asked: Mutex<Vec<Value>>,
    /// Requests to the provider, those being answered, and the most of those at once.
    pub films: AtomicUsize,
    pub holding: AtomicUsize,
    pub held: AtomicUsize,
    /// Reads refused so far (a page's `refuse`: from where, how often, with which status).
    refused: AtomicUsize,
}

struct Holding<'a>(Option<&'a AtomicUsize>);

impl Drop for Holding<'_> {
    fn drop(&mut self) {
        if let Some(count) = self.0 {
            count.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Stub {
    pub async fn start() -> (Arc<Stub>, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stub: Arc<Stub> = Arc::default();
        let served = stub.clone();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let stub = served.clone();
                tokio::spawn(async move { while stub.one(&mut tcp).await.is_some() {} });
            }
        });
        (stub, port)
    }

    /// How often a page was asked for.
    pub fn times(&self, page: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        let is_it = |a: &&Value| a["asked"].as_str().is_some_and(|a| a.ends_with(page));
        asked.iter().filter(is_it).count()
    }

    pub fn show(&self, pages: Value) {
        *self.pages.lock().unwrap() = pages;
        self.asked.lock().unwrap().clear();
        self.films.store(0, Ordering::SeqCst);
        self.held.store(0, Ordering::SeqCst);
        self.refused.store(0, Ordering::SeqCst);
    }

    /// Whether the provider is let go of, now or soon.
    pub async fn is_let_go(&self) -> bool {
        for _ in 0..600 {
            if self.holding.load(Ordering::SeqCst) == 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    /// One request and its answer; None when the connection is over.
    async fn one(&self, tcp: &mut TcpStream) -> Option<()> {
        let mut got = Vec::new();
        let body_at = loop {
            if let Some(at) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            if tcp.read_buf(&mut got).await.ok()? == 0 {
                return None;
            }
        };
        let head = String::from_utf8(got[..body_at].to_vec()).ok()?;
        let mut lines = head.trim_end().split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, target) = (first.next()?, first.next()?);
        let headers: HashMap<String, String> = lines
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.to_string()))
            .collect();
        let length = headers
            .get("content-length")
            .map_or(0, |n| n.parse().unwrap());
        while got.len() < body_at + length {
            if tcp.read_buf(&mut got).await.ok()? == 0 {
                return None;
            }
        }
        let host = headers["host"].as_str();
        let target = format!("{host}{target}");
        let is_film = host.ends_with(".invalid");
        if is_film {
            self.films.fetch_add(1, Ordering::SeqCst);
            let now = self.holding.fetch_add(1, Ordering::SeqCst) + 1;
            self.held.fetch_max(now, Ordering::SeqCst);
        } else {
            let mut asked = json!({ "asked": format!("{method} {target}").replace("%27", "'") });
            let mut told = serde_json::Map::new();
            for name in COMPARED {
                let is_told = !(host == JELLYFIN && name == "user-agent");
                if let Some(value) = headers.get(name).filter(|_| is_told) {
                    told.insert(name.into(), value.as_str().into());
                }
            }
            asked["headers"] = told.into();
            if length > 0 {
                let body = String::from_utf8(got[body_at..].to_vec()).ok()?;
                asked["body"] = body.into();
            }
            self.asked.lock().unwrap().push(asked);
        }
        let _holding = Holding(is_film.then_some(&self.holding));
        let page = {
            let pages = self.pages.lock().unwrap();
            let path = target.split('?').next().unwrap_or("");
            let page = pages.get(&target).or_else(|| pages.get(path));
            page.cloned()
                .unwrap_or(json!({ "status": 404, "text": "no such page" }))
        };
        self.send(tcp, &page, headers.get("range")).await
    }

    async fn send(&self, tcp: &mut TcpStream, page: &Value, range: Option<&String>) -> Option<()> {
        tokio::time::sleep(Duration::from_millis(page["wait"].as_u64().unwrap_or(0))).await;
        if page["frame"] == "none" {
            return None;
        }
        let (mut body, mut status) = (bytes_of(page), page["status"].as_u64().unwrap_or(200));
        let mut head = String::new();
        for (name, value) in page["headers"].as_object().into_iter().flatten() {
            head += &format!("{name}: {}\r\n", value.as_str()?);
        }
        if page["gzip"] == true {
            let mut packer =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            packer.write_all(&body).unwrap();
            body = packer.finish().unwrap();
            head += "content-encoding: gzip\r\n";
        }
        if let Some(range) = range.filter(|_| page["ranges"] == true && status == 200) {
            let (from, to) = range.strip_prefix("bytes=")?.split_once('-')?;
            let from: usize = from.parse().ok()?;
            let last = body.len() - 1;
            let refuse = &page["refuse"];
            let is_refused = refuse["from"] == json!(from)
                && (self.refused.fetch_add(1, Ordering::SeqCst) as u64)
                    < refuse["times"].as_u64().unwrap();
            if is_refused {
                let status = &refuse["status"];
                let head = format!("HTTP/1.1 {status} No\r\ncontent-length: 0\r\n\r\n");
                return tcp.write_all(head.as_bytes()).await.ok();
            }
            let to = to.parse().map_or(last, |to: usize| to.min(last));
            status = 206;
            head += &format!("content-range: bytes {from}-{to}/{}\r\n", body.len());
            body = body[from..=to].to_vec();
        }
        let is_open = page["frame"] == "open";
        let length = body.len() + if is_open { 1000 } else { 0 };
        let head = format!("HTTP/1.1 {status} Recorded\r\n{head}content-length: {length}\r\n\r\n");
        tcp.write_all(head.as_bytes()).await.ok()?;
        tcp.write_all(&body).await.ok()?;
        if is_open {
            // Until the other end goes.
            let mut more = [0; 64];
            while tcp.read(&mut more).await.ok()? > 0 {}
            return None;
        }
        Some(())
    }
}

fn address(text: &str) -> IpAddr {
    text.parse().unwrap()
}

/// A client whose every connection ends at the stand-in.
pub(crate) fn detoured(port: u16, limits: upstream::Limits) -> Arc<Upstream> {
    let sites = [
        "api.opensubtitles.com",
        "vip-api.opensubtitles.com",
        "www.opensubtitles.com",
        "api.subdl.com",
        "dl.subdl.com",
        "api.gestdown.info",
    ];
    let mut names: HashMap<String, Vec<IpAddr>> = sites
        .iter()
        .map(|site| (site.to_string(), vec![address("203.0.113.20")]))
        .collect();
    for (name, at) in [
        ("provider.invalid", "203.0.113.5"),
        ("self.invalid", "127.0.0.1"),
        ("jellyfin.invalid", "192.168.1.6"),
        ("down.invalid", "192.168.1.7"),
    ] {
        names.insert(name.into(), vec![address(at)]);
    }
    let detour = Detour {
        port,
        dead: vec![address("192.168.1.7")],
        connected: Arc::default(),
    };
    Upstream::detoured(names, limits, detour)
}

pub(crate) fn facts() -> Facts {
    Facts {
        base: "http://provider.invalid:80".into(),
        provider: Some(Host {
            host: "provider.invalid".into(),
            port: 80,
        }),
        direct: true,
        ..Facts::default()
    }
}

/// The recorded library and tables.
fn build(all: &Value, folder: &Path, secret: &Secret) -> PathBuf {
    let tree = folder.join("tree");
    for file in all["library"].as_array().unwrap() {
        let path = tree.join(file["path"].as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes_of(file)).unwrap();
    }
    let place = tree.to_str().unwrap().replace('\\', "/");
    let mut tables = all["tables"].clone();
    for rows in tables.as_object_mut().unwrap().values_mut() {
        for row in rows.as_array_mut().unwrap() {
            for cell in row.as_object_mut().unwrap().values_mut() {
                let Some(text) = cell.as_str() else { continue };
                *cell = match text.strip_prefix("open:") {
                    Some(text) => crate::crypto::encrypt(&secret.encryption_key(), text).into(),
                    None => text.replace("$LIB", &place).into(),
                };
            }
        }
    }
    let database = folder.join("database.db");
    let conn = Connection::open(&database).unwrap();
    conn.execute_batch(include_str!("../schema/schema.sql"))
        .unwrap();
    fill(&conn, &tables);
    database
}

fn names_of_files(conn: &Connection) -> Value {
    let mut rows = conn
        .prepare("SELECT key FROM subtitle_files ORDER BY key")
        .unwrap();
    let keys = rows.query_map([], |row| row.get::<_, String>(0)).unwrap();
    keys.map(Result::unwrap).collect::<Vec<_>>().into()
}

/// The choices, and when each changed.
fn choices_kept(conn: &Connection) -> (Value, Vec<String>) {
    let sql = "SELECT profileId, itemType, itemId, lang, userId, subtitleKey, label, delayMs, \
               updatedAt FROM subtitle_choices ORDER BY id";
    let mut rows = conn.prepare(sql).unwrap();
    let mut rows = rows.query([]).unwrap();
    let (mut all, mut times) = (Vec::new(), Vec::new());
    while let Some(row) = rows.next().unwrap() {
        all.push(json!({
            "profileId": row.get::<_, i64>(0).unwrap(),
            "itemType": row.get::<_, String>(1).unwrap(),
            "itemId": row.get::<_, String>(2).unwrap(),
            "lang": row.get::<_, String>(3).unwrap(),
            "userId": row.get::<_, i64>(4).unwrap(),
            "subtitleKey": row.get::<_, String>(5).unwrap(),
            "label": row.get::<_, Option<String>>(6).unwrap(),
            "delayMs": row.get::<_, i64>(7).unwrap(),
        }));
        times.push(row.get(8).unwrap());
    }
    (all.into(), times)
}

/// A case's stream token, handed over as Node does, and its text in the request.
fn token_of(case: &Value, tokens: &StreamTokens) -> Option<String> {
    let play = case.get("play")?;
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).unwrap();
    let id: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let how = play["how"].as_str();
    if how == Some("unknown") {
        return Some(id);
    }
    let user = case["user"].as_i64().unwrap_or(1);
    let label = play["label"].as_str().map(String::from);
    let seen = if how == Some("ended") { 0 } else { now_ms() };
    let mut entry = play.get("meta").cloned().unwrap_or(json!({}));
    entry["id"] = id.as_str().into();
    entry["resource"] = play["resource"].clone();
    entry["userLabel"] = label.unwrap_or(format!("u{user}@example.invalid")).into();
    entry["createdAt"] = seen.into();
    entry["lastSeen"] = seen.into();
    if how == Some("foreign") {
        entry["firstIp"] = "203.0.113.77".into();
    }
    let answer = tokens.put(&json!({ "tokens": [entry], "seen": {} }));
    assert_eq!(answer.unwrap()["refused"], json!([]));
    Some(match how {
        Some("odd") => id + "x",
        Some("twice") => format!("{id}&t={id}"),
        _ => id,
    })
}

/// Every mismatch, told together at the end.
#[derive(Default)]
struct Wrong(Vec<String>);

/// Notes a difference; anything that has a JSON form.
macro_rules! same {
    ($wrong:expr, $name:expr, $what:expr, $got:expr, $want:expr $(,)?) => {
        $wrong.note($name, $what, json!($got), json!($want))
    };
}

impl Wrong {
    fn note(&mut self, name: &str, what: &str, got: Value, want: Value) {
        if got != want {
            let short = |value: Value| value.to_string().chars().take(700).collect::<String>();
            let (got, want) = (short(got), short(want));
            self.0
                .push(format!("{name}, {what}:\n  got  {got}\n  Node {want}"));
        }
    }

    fn tell(&self) {
        const MOST: usize = 20;
        let first = self.0.iter().take(MOST).cloned().collect::<Vec<_>>();
        let count = self.0.len();
        assert!(count == 0, "{count} wrong:\n{}", first.join("\n"));
    }
}

/// An answer as the recording writes one.
struct Sent {
    status: u16,
    headers: HashMap<String, String>,
    text: String,
}

/// None: its body broke off.
async fn read(response: Response<crate::body::Body>) -> Option<Sent> {
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.ok()?.to_bytes();
    let mut headers: HashMap<String, String> = parts
        .headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
        .filter(|(name, _)| name != "x-iptv")
        .collect();
    let mut text = Vec::new();
    if headers.get("content-encoding").is_some_and(|c| c == "gzip") {
        headers.remove("content-length");
        let mut unpacked = flate2::read::GzDecoder::new(&*bytes);
        unpacked.read_to_end(&mut text).unwrap();
    } else {
        text = bytes.to_vec();
    }
    Some(Sent {
        status: parts.status.as_u16(),
        headers,
        text: String::from_utf8(text).unwrap(),
    })
}

#[test]
fn answers_are_nodes() {
    let all = recorded();
    // What a request finds kept comes from those before it, but not across these borders: what is said of films
    // (in two parts), a film's tracks, and what the routes under /api/v2 answer.
    let starts = |with: &str| {
        let cases = all["cases"].as_array().unwrap();
        let is_first = |c: &Value| c["name"].as_str().unwrap().starts_with(with);
        cases.iter().position(is_first).unwrap()
    };
    let borders = [
        0,
        starts("info: slow"),
        starts("track: a track"),
        starts("search: "),
        usize::MAX,
    ];
    let (mut answered, mut left, mut gated) = (0, 0, 0);
    for part in side_by_side(4, |n| replay_part(&all, borders[n]..borders[n + 1])) {
        answered += part.0;
        left += part.1;
        gated += part.2;
    }
    assert!(
        answered >= 250 && left >= 20 && gated >= 4,
        "{answered} answered, {left} left, {gated} stopped by the gate"
    );
}

/// How many were answered, left to Node, and stopped by the gate.
async fn replay_part(all: &Value, part: std::ops::Range<usize>) -> (usize, usize, usize) {
    let folder = TempFolder::new(&format!("subtitles-{}", part.start));
    let secret = Secret::from_value(all["sealedWith"].as_str().unwrap());
    let database = build(all, &folder.0, &secret);
    let conn = Connection::open(&database).unwrap();
    let (stub, port) = Stub::start().await;
    let library = Library::new(database.clone(), Arc::default());
    let provider = Arc::new(Provider(detoured(port, media_probe::LIMITS)));
    let with = |programs| {
        let prober = Prober::new(provider.clone(), programs, Bounds::default());
        let search = Search::new(detoured(port, subtitle_search::LIMITS));
        Subtitles::with(database.clone(), library.clone(), prober, search, true)
    };
    let (subtitles, without) = (with(programs()), with(no_programs()));

    let (facts, tokens, events) = (facts(), StreamTokens::default(), StreamEvents::default());
    let access_log = Arc::default();
    let stamp = api::Stamp {
        iptv: "online".into(),
        title_words: Some(None),
        ..api::Stamp::default()
    };
    let mut config = Config {
        jellyfin_url: format!("http://{JELLYFIN}"),
        jellyfin_key: JELLYFIN_WORD.into(),
        ..Config::default()
    };
    let mut keys = [String::new(), String::new()];
    let (mut files, mut choices) = (names_of_files(&conn), json!([]));
    let (mut answered, mut left, mut gated) = (0, 0, 0);
    let mut wrong = Wrong::default();
    for (at, case) in all["cases"].as_array().unwrap().iter().enumerate() {
        let name = case["name"].as_str().unwrap();
        let text = |key: &str| case[key].as_str();
        let is_left = case.get("left").is_some();
        if !is_left {
            for (key, setting) in keys.iter_mut().zip(["openSubtitlesKey", "subdlKey"]) {
                if let Some(value) = case["keys"][setting].as_str() {
                    *key = value.into();
                }
            }
            if let Some(jellyfin) = text("jf") {
                config.jellyfin_url = match jellyfin {
                    "off" => String::new(),
                    "down" => "http://down.invalid:8096".into(),
                    _ => format!("http://{JELLYFIN}"),
                };
            }
        }
        // The settings go on from the cases before, also those of other parts.
        if !part.contains(&at) {
            continue;
        }
        let path = text("path").unwrap();
        let method: Method = text("method").unwrap_or("GET").parse().unwrap();
        if path.starts_with("/api/v2/") && case["answer"]["status"] == 401 {
            gated += 1;
            continue;
        }

        let mut pages = case.get("pages").cloned().unwrap_or(json!({}));
        for page in pages.as_object_mut().unwrap().values_mut() {
            if let Some(name) = page.as_str() {
                *page = all["pages"][name].clone();
            }
        }
        stub.show(pages);
        let token = token_of(case, &tokens);
        let shown = token.clone().unwrap_or("none".into());
        let token = token.map(|token| format!("t={token}"));
        let query: Vec<&str> = [text("query"), token.as_deref()]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        let query = Some(query.join("&")).filter(|q| !q.is_empty());
        let body = Bytes::from(text("body").unwrap_or("").to_string());
        let mut headers = HeaderMap::new();
        for (name, value) in case["headers"].as_object().into_iter().flatten() {
            let name = header::HeaderName::from_bytes(name.as_bytes()).unwrap();
            headers.insert(name, value.as_str().unwrap().parse().unwrap());
        }
        if case.get("body").is_some() {
            let kind = text("type").unwrap_or("application/json");
            headers.insert(header::CONTENT_TYPE, kind.parse().unwrap());
            headers.insert(header::CONTENT_LENGTH, body.len().into());
        }
        let user = case["user"].as_i64().unwrap_or(1);
        let viewer = format!("u{user}@example.invalid");
        let of = |key: &str| match case["inNode"] == true {
            true => ServerKey::InNode,
            false => ServerKey::of(key, false),
        };
        let request = || api::Asked {
            method: &method,
            headers: &headers,
            secure: false,
        };
        // A row's time is told in ms: not the one of the case before.
        tokio::time::sleep(Duration::from_millis(2)).await;
        let before = choices_kept(&conn);
        let subtitles = if case["missing"] == true {
            &without
        } else {
            &subtitles
        };
        let ask = async || {
            if is_media(&method, path) {
                let files = local_files::Ctx {
                    request: request(),
                    path,
                    query: query.as_deref(),
                    peer: "127.0.0.1",
                    ip: "127.0.0.1",
                    agent: None,
                    stamp: Some(&stamp),
                    facts: &facts,
                    config: &config,
                    secret: &secret,
                    tokens: &tokens,
                    events: &events,
                    access_log: &access_log,
                };
                let ctx = MediaCtx {
                    files,
                    home_network: true,
                };
                return subtitles.media(&ctx).await;
            }
            let ctx = Ctx {
                request: request(),
                path,
                query: query.as_deref(),
                ip: "127.0.0.1",
                agent: None,
                stamp: &stamp,
                facts: &facts,
                config: &config,
                home_network: true,
                secret: &secret,
                tokens: &tokens,
                server_keys: ServerKeys {
                    open_subtitles: of(&keys[0]),
                    subdl: of(&keys[1]),
                },
                user,
                viewer: &viewer,
            };
            let asked = Asked::read(&method, path).unwrap();
            subtitles.answer(asked, &body, &ctx).await
        };
        let got = match case["together"].as_u64() {
            None => vec![ask().await],
            Some(2) => {
                let (a, b) = tokio::join!(ask(), ask());
                vec![a, b]
            }
            Some(_) => {
                let (a, b, c) = tokio::join!(ask(), ask(), ask());
                vec![a, b, c]
            }
        };
        for got in got {
            let answer = match got {
                Ok(answer) => answer,
                Err(why) => {
                    same!(wrong, name, "left to Node", why, &case["left"]);
                    let films = stub.films.load(Ordering::SeqCst);
                    same!(wrong, name, "the provider, before", films, 0);
                    left += 1;
                    continue;
                }
            };
            same!(wrong, name, "answered", false, is_left);
            answered += 1;
            let event = answer.event.map(|e| {
                json!([{ "kind": e.kind, "path": e.path, "detail": e.detail, "user": e.user_id }])
            });
            same!(wrong, name, "the event", event, case.get("events"));
            if case["leaves"] == true {
                let mut body = answer.response.into_body();
                let is_there = matches!(body.frame().await, Some(Ok(_)));
                same!(wrong, name, "its first words", is_there, true);
                let holding = stub.holding.load(Ordering::SeqCst);
                same!(wrong, name, "connections", holding, 1);
                drop(body);
                same!(
                    wrong,
                    name,
                    "the provider is let go",
                    stub.is_let_go().await,
                    true
                );
                continue;
            }
            let Some(answer) = read(answer.response).await else {
                same!(wrong, name, "a whole body", false, true);
                continue;
            };
            if let Some(rust) = case.get("rust") {
                same!(wrong, name, "status", answer.status, &rust["status"]);
                same!(wrong, name, "text", answer.text, &rust["text"]);
                continue;
            }
            let want = &case["answer"];
            same!(wrong, name, "status", answer.status, &want["status"]);
            let want_text = match want["text"].as_u64() {
                Some(n) => &all["texts"][usize::try_from(n).unwrap()],
                None => &want["text"],
            };
            let said = answer.text.replace(&shown, "TOKEN");
            same!(wrong, name, "text", said, want_text);
            // The recorded text is without the token's own length.
            let without_length = |headers: Value| {
                let mut headers = headers;
                if let Some(length) = headers.get_mut("content-length") {
                    *length = "some".into();
                }
                headers
            };
            let (got, want) = (json!(answer.headers), want["headers"].clone());
            same!(
                wrong,
                name,
                "headers",
                without_length(got),
                without_length(want)
            );
        }

        // Asked no more than Node asks, and the same.
        let many = |key: &str| usize::try_from(case[key].as_u64().unwrap_or(0)).unwrap();
        let viewers = many("together").max(1);
        let films = stub.films.load(Ordering::SeqCst);
        // Once for everyone, also when it fails.
        let most = if path == INFO && viewers > 1 {
            1
        } else {
            many("films")
        };
        same!(
            wrong,
            name,
            "the provider, beyond Node",
            films.saturating_sub(most),
            0,
        );
        let held = stub.held.load(Ordering::SeqCst);
        same!(
            wrong,
            name,
            "at once, beyond one each",
            held.saturating_sub(viewers),
            0,
        );
        let mut asked = stub.asked.lock().unwrap().clone();
        asked.sort_by_key(|a| a["asked"].as_str().unwrap().to_string());
        let want = case.get("asked").cloned().unwrap_or(json!([]));
        same!(wrong, name, "the sites", asked, want);

        // The tables.
        if let Some(now) = case.get("files") {
            files = now.clone();
        }
        same!(wrong, name, "files", names_of_files(&conn), &files);
        let after = choices_kept(&conn);
        let is_changed = case.get("choices").is_some();
        if let Some(now) = case.get("choices") {
            choices = now.clone();
        }
        same!(wrong, name, "a new time", before.1 != after.1, is_changed);
        same!(wrong, name, "choices", after.0, &choices);
    }
    drop(conn);
    for subtitles in [subtitles, without] {
        *subtitles.conn.lock().await = None;
    }
    wrong.tell();
    (answered, left, gated)
}

#[test]
fn a_track_is_a_number_as_javascript_reads_one() {
    for (text, want) in [
        ("3", Some(3)),
        (" 3abc", Some(3)),
        ("+4", Some(4)),
        ("007", Some(7)),
        ("-0", Some(0)),
        ("-0x", Some(0)),
        ("-01", None),
        ("64", Some(64)),
        ("65", None),
        ("", None),
        ("x", None),
        ("-", None),
    ] {
        assert_eq!(track_number(text), want, "{text}");
    }
}

#[test]
fn a_language_is_two_or_three_letters() {
    for text in ["en", "GER", "pt-BR"] {
        assert!(is_language(text), "{text}");
    }
    for text in [
        "", "e", "engl", "en-", "en-gbr", "en-b1", "e1", "é", "en-us-x",
    ] {
        assert!(!is_language(text), "{text}");
    }
}

#[test]
fn a_hash_adds_up_both_ends() {
    // A file of 128 KB whose bytes are all 0: only its size counts.
    let end = vec![0; PIECE];
    assert_eq!(
        hash_from(131_072, &end, &end).as_deref(),
        Some("0000000000020000")
    );
    let mut head = end.clone();
    head[..8].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(
        hash_from(131_072, &head, &end).as_deref(),
        Some("000000000001ffff")
    );
    assert_eq!(hash_from(131_072, &head[1..], &end), None);
    assert_eq!(last_piece(131_071), None);
}

/// Subtitles on the recorded tables, whose sites are the stand-in.
async fn set_up(folder: &Path) -> (Arc<Subtitles>, Arc<Stub>, Connection, With) {
    let secret = Secret::from_value("a secret of this test");
    let database = build(&recorded(), folder, &secret);
    let (stub, port) = Stub::start().await;
    let library = Library::new(database.clone(), Arc::default());
    let provider = Arc::new(Provider(detoured(port, media_probe::LIMITS)));
    let prober = Prober::new(provider, programs(), Bounds::default());
    let search = Search::new(detoured(port, subtitle_search::LIMITS));
    let conn = Connection::open(&database).unwrap();
    let with = With {
        key: None,
        login: None,
        secret,
        config: Config::default(),
    };
    let subtitles = Subtitles::with(database, library, prober, search, true);
    (subtitles, stub, conn, with)
}

const COUNTED: &str = "api.gestdown.info/subtitles/download/s1s1s1s1s1";
const ID: &str = "gd:s1s1s1s1s1";

fn again(with: &With) -> With {
    With {
        key: None,
        login: None,
        secret: with.secret.clone(),
        config: with.config.clone(),
    }
}

#[tokio::test]
async fn a_download_the_database_does_not_take_is_not_asked_for_again() {
    let folder = TempFolder::new("subtitles-unstored");
    let (subtitles, stub, conn, with) = set_up(&folder.0).await;
    let text = "1\n00:00:01,000 --> 00:00:02,000\nx\n";
    stub.show(json!({ COUNTED: { "text": text } }));
    conn.execute_batch(
        "CREATE TRIGGER full BEFORE INSERT ON subtitle_files BEGIN SELECT RAISE(ABORT, 'full'); END",
    )
    .unwrap();
    let first = subtitles.fetch(ID.into(), again(&with)).await.unwrap();
    let second = subtitles.fetch(ID.into(), again(&with)).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(stub.times(COUNTED), 1);
    assert_eq!(stored(&conn, ID), Ok(None));
    // It takes it later.
    conn.execute_batch("DROP TRIGGER full").unwrap();
    assert_eq!(
        subtitles.fetch(ID.into(), again(&with)).await.unwrap(),
        first
    );
    assert_eq!(stored(&conn, ID), Ok(Some(first)));
    assert_eq!(stub.times(COUNTED), 1);
    drop(conn);
    *subtitles.conn.lock().await = None;
}

#[tokio::test]
async fn a_download_that_fails_is_asked_for_once_for_all_who_wait() {
    let folder = TempFolder::new("subtitles-failing");
    let (subtitles, stub, conn, with) = set_up(&folder.0).await;
    stub.show(json!({ COUNTED: { "status": 500, "wait": 200 } }));
    let ask = || subtitles.fetch(ID.into(), again(&with));
    let (a, b, c) = tokio::join!(ask(), ask(), ask());
    assert!(a.is_err() && a == b && b == c);
    assert_eq!(stub.times(COUNTED), 1);
    // One that is no subtitle stays none for a while.
    stub.show(json!({ COUNTED: { "text": "<html>" } }));
    assert!(ask().await.is_err());
    assert!(ask().await.is_err());
    assert_eq!(stub.times(COUNTED), 1);
    drop(conn);
    *subtitles.conn.lock().await = None;
}
