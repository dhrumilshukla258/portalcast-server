//! local_files.rs, local_images.rs and jellyfin_relay.rs against rust/tests/cases/local-files.json: every
//! recorded request on the recorded library, with a stand-in Jellyfin; then what a recording cannot show.

use super::*;
use crate::local_images::Pace;
use crate::stream_tokens::Token;
use crate::upstream::Detour;
use portalcast_base::testing::TempFolder;
use portalcast_base::testing::fill;
use portalcast_base::testing::side_by_side;
use portalcast_net::testing::{follow_events, lines_of, words};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::io::Write;
use std::net::IpAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const KEY: &str = "the-word-that-lets-this-server-in";
const THERE: &str = "jellyfin.invalid";
const DOWN: &str = "down.invalid";

fn recorded() -> Value {
    let file = portalcast_base::testing::cases().join("local-files.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn pattern(from: u64, length: u64) -> Vec<u8> {
    (from..from + length).map(|i| (i % 251) as u8).collect()
}

fn sha1(bytes: &[u8]) -> String {
    let hash = Sha1::digest(bytes);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a page or a file of the recording holds.
fn bytes_of(made: &Value) -> Vec<u8> {
    if let Some(text) = made["text"].as_str() {
        return text.replace("APIWORD", KEY).into();
    }
    if let Some(packed) = made["b64"].as_str() {
        return crate::crypto::base64_decode(packed).unwrap();
    }
    pattern(0, made["n"].as_u64().unwrap_or(0))
}

/// The image cache with the copies the generator made, and no other.
fn copies_as_recorded(all: &Value, folder: &Path) {
    let cache = folder.join("cache");
    let _ = std::fs::remove_dir_all(&cache);
    for copy in all["copies"].as_array().unwrap() {
        let path = cache.join(copy["place"].as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes_of(copy)).unwrap();
    }
}

/// The library's folders and files as the generator made them, and its tables.
fn build(all: &Value, folder: &Path) {
    let tree = folder.join("tree");
    for made in all["files"].as_array().unwrap() {
        let path = tree.join(made["path"].as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(&path).unwrap();
        if let Some(size) = made["sparse"].as_u64() {
            let mark = made["mark"].as_u64().unwrap();
            file.set_len(size).unwrap();
            file.seek(SeekFrom::Start(mark)).unwrap();
            file.write_all(&pattern(0, size - mark)).unwrap();
        } else {
            file.write_all(&bytes_of(made)).unwrap();
        }
    }
    #[cfg(unix)]
    for link in all["links"].as_array().unwrap() {
        let (path, to) = (link["path"].as_str().unwrap(), link["to"].as_str().unwrap());
        std::os::unix::fs::symlink(tree.join(to), tree.join(path)).unwrap();
    }
    copies_as_recorded(all, folder);
    let place = tree.to_str().unwrap().replace('\\', "/");
    let mut tables = all["tables"].clone();
    for rows in tables.as_object_mut().unwrap().values_mut() {
        for row in rows.as_array_mut().unwrap() {
            for cell in row.as_object_mut().unwrap().values_mut() {
                if let Some(text) = cell.as_str().filter(|t| t.contains("$LIB")) {
                    *cell = text.replace("$LIB", &place).into();
                }
            }
        }
    }
    let conn = Connection::open(folder.join("database.db")).unwrap();
    conn.execute_batch(include_str!("../../../schema/schema.sql"))
        .unwrap();
    fill(&conn, &tables);
    for login in all["logins"].as_array().unwrap() {
        let sql = "UPDATE users SET jellyfinTokenEnc = ?2 WHERE id = ?1";
        let (user, login) = (login[0].as_i64(), login[1].as_str());
        conn.execute(sql, (user, login)).unwrap();
    }
}

/// The stand-in Jellyfin of gen-local-files.ts.
#[derive(Default)]
struct Stub {
    /// By path; a session in one is written SESSION.
    pages: Mutex<Value>,
    session: Mutex<String>,
    asked: Mutex<Vec<(String, BTreeMap<String, String>)>>,
    /// How often the sizes of an item's pictures were asked for, which Node never did.
    sizes: Mutex<usize>,
}

impl Stub {
    async fn start() -> (Arc<Stub>, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stub: Arc<Stub> = Arc::default();
        let served = stub.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let stub = served.clone();
                tokio::spawn(async move { stub.serve(tcp).await });
            }
        });
        (stub, port)
    }

    async fn serve(&self, mut tcp: TcpStream) -> Option<()> {
        let mut got = Vec::new();
        loop {
            while !got.ends_with(b"\r\n\r\n") {
                if tcp.read_buf(&mut got).await.ok()? == 0 {
                    return None;
                }
            }
            let text = String::from_utf8(std::mem::take(&mut got)).ok()?;
            let mut lines = text.trim_end().split("\r\n");
            let mut first = lines.next()?.split(' ');
            let (method, target) = (first.next()?.to_string(), first.next()?);
            let headers: BTreeMap<String, String> = lines
                .filter_map(|l| l.split_once(": "))
                .map(|(k, v)| (k.to_ascii_lowercase(), v.replace(KEY, "APIWORD")))
                .collect();
            let session = self.session.lock().unwrap().clone();
            let target = target.replace(&session, "SESSION");
            let mut page = self.pages.lock().unwrap()[&target].clone();
            if page.is_null() {
                page = json!({ "status": 404, "text": "no such page" });
            }
            if let Some(part) = headers.get("range").and_then(|r| page["when"].get(r)) {
                page = part.clone();
            }
            let asked = (format!("{method} {target}"), headers);
            if target.ends_with("/Images") {
                *self.sizes.lock().unwrap() += 1;
            } else {
                self.asked.lock().unwrap().push(asked);
            }
            self.page(&mut tcp, &page, method == "HEAD").await?;
        }
    }

    async fn page(&self, tcp: &mut TcpStream, page: &Value, is_head: bool) -> Option<()> {
        tokio::time::sleep(Duration::from_millis(page["wait"].as_u64().unwrap_or(0))).await;
        let frame = page["frame"].as_str().unwrap_or("length");
        if frame == "none" {
            return None;
        }
        let body = bytes_of(page);
        let status = page["status"].as_u64().unwrap_or(200);
        let mut head = format!("HTTP/1.1 {status} Recorded\r\n");
        for header in page["headers"].as_array().into_iter().flatten() {
            head += &format!("{}: {}\r\n", header[0].as_str()?, header[1].as_str()?);
        }
        let more = if frame == "cut" { 100 } else { 0 };
        if frame == "chunked" {
            head += "Transfer-Encoding: chunked\r\n";
        } else if status != 204 {
            head += &format!("Content-Length: {}\r\n", body.len() + more);
        }
        tcp.write_all((head + "\r\n").as_bytes()).await.ok()?;
        if is_head {
            return Some(());
        }
        if frame == "chunked" {
            for piece in body.chunks(16384) {
                let size = format!("{:x}\r\n", piece.len());
                tcp.write_all(size.as_bytes()).await.ok()?;
                tcp.write_all(piece).await.ok()?;
                tcp.write_all(b"\r\n").await.ok()?;
            }
            tcp.write_all(b"0\r\n\r\n").await.ok()?;
        } else {
            tcp.write_all(&body).await.ok()?;
        }
        (frame != "cut").then_some(())
    }
}

/// A library whose Jellyfin is the stand-in.
fn library(folder: &Path, port: u16) -> Arc<Library> {
    let address = |text: &str| text.parse::<IpAddr>().unwrap();
    let (up, down) = (address("192.168.1.6"), address("192.168.1.7"));
    let names = HashMap::from([(THERE.into(), vec![up]), (DOWN.into(), vec![down])]);
    let detour = Detour {
        port,
        dead: vec![down],
        connected: Arc::default(),
    };
    Library::with(
        folder.join("database.db"),
        Jellyfin::detoured(names, detour),
    )
}

/// Before anybody else has the library.
fn pictures_of(library: &mut Arc<Library>) -> &mut Pictures {
    Arc::get_mut(library)
        .map(|library| &mut library.pictures)
        .unwrap()
}

fn config(case: &Value, folder: &Path) -> Config {
    let set = &case["set"];
    Config {
        jellyfin_url: match case["jf"].as_str() {
            Some("off") => String::new(),
            Some("down") => format!("http://{DOWN}:8096/"),
            _ => format!("http://{THERE}:8096/"),
        },
        jellyfin_key: KEY.into(),
        jellyfin_app_url: set["jellyfinAppUrl"].as_str().unwrap_or("").into(),
        direct_streams: set["jellyfinDirectStreams"].as_bool().unwrap_or(true),
        browser_fallback: set["browserFallback"].as_bool().unwrap_or(true),
        custom_art: folder.join("tree/custom"),
        image_cache: folder.join("cache"),
    }
}

fn facts() -> Facts {
    Facts {
        direct: true,
        ..Facts::default()
    }
}

fn header_map(of: &Value) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in of.as_object().into_iter().flatten() {
        let name = header::HeaderName::from_bytes(name.as_bytes()).unwrap();
        headers.insert(name, value.as_str().unwrap().parse().unwrap());
    }
    headers
}

/// The recorded token, as Node hands it over.
fn token_of(case: &Value, tokens: &StreamTokens) -> Token {
    let id = sha1(case["name"].as_str().unwrap().as_bytes())[..32].to_string();
    let how = case["how"].as_str();
    let seen = if how == Some("ended") { 0 } else { now_ms() };
    let mut entry = json!({
        "id": id, "resource": case["resource"], "userLabel": "viewer@example.org", "kind": "movie",
        "label": "The Film", "category": "My Library", "itemType": "movie", "itemId": "L1",
        "hideable": false, "createdAt": seen, "lastSeen": seen,
    });
    if case["meta"]["kind"].is_string() {
        entry["kind"] = case["meta"]["kind"].clone();
    }
    if how == Some("foreign") {
        entry["firstIp"] = "203.0.113.77".into();
    }
    let answer = tokens.put(&json!({ "tokens": [entry], "seen": {} }));
    assert_eq!(answer.unwrap()["refused"], json!([]));
    Token::parse(&id).unwrap()
}

/// The query of a recorded picture, signed as the case says.
fn picture_query(case: &Value, secret: &Secret) -> String {
    let address = case["a"].as_str().unwrap();
    let sign = |address: &str| secret.local_art_signature(address);
    let signature = match case["s"].as_str() {
        None => sign(address),
        Some(text) => match text.strip_prefix("of ") {
            None => text.to_string(),
            Some(of) => {
                let more = if of.ends_with('x') { "x" } else { "" };
                format!("{}{more}", sign(of.split(' ').next().unwrap()))
            }
        },
    };
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("a", address).append_pair("s", &signature);
    let query = query.finish();
    match case["query"].as_str() {
        Some(more) => format!("{query}&{more}"),
        None => query,
    }
}

/// What the answer must be: Node's, or where `rust` or `posix` says so another one.
fn wanted(case: &Value, by_name: &HashMap<&str, &Value>) -> (Value, Value) {
    let named = |name: &Value| (*by_name[name.as_str().unwrap()]).clone();
    let rust = &case["rust"];
    let from = if case["posix"].is_string() && !cfg!(windows) {
        named(&case["posix"])
    } else if rust["like"].is_string() {
        named(&rust["like"])
    } else {
        case.clone()
    };
    let mut answer = from["answer"].clone();
    if let Some(n) = rust["n"].as_u64() {
        answer["length"] = n.into();
        answer["sha1"] = sha1(&pattern(0, n)).into();
    }
    (answer, from["touches"].clone())
}

/// The query of a request with a stream token.
fn token_query(case: &Value, token: &str, secret: &Secret) -> Option<String> {
    let id = match case["how"].as_str() {
        Some("none") => return None,
        Some("twice") => return Some(format!("t={token}&t={token}")),
        Some("unknown") => "f".repeat(32),
        _ => token.to_string(),
    };
    let mut query = format!("t={id}");
    if let Some(part) = case["p"].as_str() {
        let encoded: String = url::form_urlencoded::byte_serialize(part.as_bytes()).collect();
        query += &format!("&p={encoded}");
        let of = case["sign"].as_str().unwrap_or(part);
        if of != "none" {
            query += &format!("&s={}", secret.jellyfin_part_signature(token, of));
        }
    }
    Some(query + case["more"].as_str().unwrap_or(""))
}

/// The signatures in a playlist's addresses written SIGN; a wrong one stays.
fn unsigned(text: &str, token: &str, secret: &Secret) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("&p=") {
        let part = &rest[at + 3..];
        let end = part.find("&s=").expect("a signed part");
        let decoded = portalcast_base::query::decoded(&part[..end]).unwrap();
        let signed = secret.jellyfin_part_signature(token, &decoded);
        out += &rest[..at + 3 + end + 3];
        rest = &part[end + 3..];
        if let Some(after) = rest.strip_prefix(&*signed) {
            out += "SIGN";
            rest = after;
        }
    }
    out + rest
}

/// What Node is to be told about one case, in the end.
struct Told {
    name: String,
    touches: Value,
    teller: tokio::task::JoinHandle<()>,
    told: tokio::sync::mpsc::UnboundedReceiver<Value>,
}

#[test]
fn the_library_is_sent_as_node_sends_it() {
    let all = recorded();
    let (mut answered, mut left) = (0, 0);
    for part in side_by_side(PARTS, |part| replay_part(&all, part)) {
        answered += part.0;
        left += part.1;
    }
    assert!(
        answered >= 280 && left == 26,
        "{answered} answered, {left} left"
    );
}

/// What play_link.rs reads of such a link; its own test compares the two on the same links.
fn play_of(link: &str) -> Result<[Option<String>; 3], Left> {
    match values(Some(link), ["download"])? {
        [None] => values(Some(link), ["id", "title", "client"]),
        [Some(_)] => Err("download"),
    }
}

/// The requests know nothing of each other: each part has a library and a stand-in of its own.
const PARTS: usize = 4;

/// How many were answered, and left to Node.
async fn replay_part(all: &Value, part: usize) -> (usize, usize) {
    let folder = TempFolder::new(&format!("local-files-{part}"));
    build(all, &folder.0);
    let secret = Secret::from_value(all["sealedWith"].as_str().unwrap());
    let login = all["login"].as_str().unwrap();
    let (stub, port) = Stub::start().await;
    let cases = all["cases"].as_array().unwrap();
    let by_name: HashMap<&str, &Value> = cases
        .iter()
        .map(|c| (c["name"].as_str().unwrap(), c))
        .collect();
    let stamp = Stamp {
        iptv: "online".into(),
        ..Stamp::default()
    };
    let facts = facts();
    let mut tellers = Vec::new();
    // Every mismatch, told together at the end.
    let mut wrong: Vec<String> = Vec::new();
    macro_rules! same {
        ($got:expr, $want:expr, $what:expr) => {{
            let (got, want) = (json!($got), json!($want));
            if got != want {
                wrong.push(format!("{}: got {got}, wanted {want}", $what));
            }
        }};
    }
    let (mut answered, mut left) = (0, 0);
    for case in cases.iter().skip(part).step_by(PARTS) {
        let name = case["name"].as_str().unwrap();
        if cfg!(windows) && name.contains(" link ") {
            continue; // no links without more rights there
        }
        // A copy the case before made would answer this one.
        copies_as_recorded(all, &folder.0);
        let mut library = library(&folder.0, port);
        // This is about what is sent, not how soon.
        pictures_of(&mut library).wait = Duration::from_secs(20);
        let config = config(case, &folder.0);
        let tokens = StreamTokens::default();
        let events: Arc<StreamEvents> = Arc::default();
        let access_log: Arc<AccessLog> = Arc::default();
        let headers = header_map(&case["headers"]);
        let method: Method = case["method"].as_str().unwrap_or("GET").parse().unwrap();
        *stub.pages.lock().unwrap() = case["pages"].clone();
        *stub.session.lock().unwrap() = "no session yet".into();
        stub.asked.lock().unwrap().clear();
        let request = api::Asked {
            method: &method,
            headers: &headers,
            secure: false,
        };

        let mut token = None;
        let got = if let Some(link) = case["link"].as_str() {
            let viewer = portalcast_net::outcome::viewer_label(&case["viewer"]).unwrap();
            let mut with_host = headers.clone();
            with_host.insert(header::HOST, "tv.example.org".parse().unwrap());
            let origin = portalcast_net::outcome::origin("", &with_host).unwrap();
            let ctx = LinkCtx {
                request,
                stamp: Some(&stamp),
                facts: &facts,
                config: &config,
                secret: &secret,
                tokens: &tokens,
                links_work: true,
                viewer: &viewer,
                user: case["viewer"]["userId"].as_i64().unwrap(),
                origin: &origin,
            };
            match play_of(link) {
                Ok([id, title, client]) => {
                    let asked = LocalPlay {
                        id: id.as_deref().unwrap(),
                        title: title.as_deref(),
                        client: client.as_deref(),
                    };
                    let response = library.play_link(&asked, &ctx).await;
                    response.map(|response| Answered {
                        response,
                        event: None,
                    })
                }
                Err(why) => Err(why),
            }
        } else {
            let query = if case["a"].is_string() {
                Some(picture_query(case, &secret))
            } else {
                let made = token_of(case, &tokens).hex();
                *stub.session.lock().unwrap() = session_of(&made);
                let query = token_query(case, &made, &secret);
                token = Some(made);
                query
            };
            let path = case["path"].as_str().unwrap_or(PICTURE);
            assert!(is_asked(&method, path), "{name}");
            let ctx = Ctx {
                request,
                path,
                query: query.as_deref(),
                peer: "192.168.1.2",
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
            library.answer(&ctx).await
        };

        let got = match (got, case["left"].as_str()) {
            (Err(why), left_for) => {
                same!(why, left_for, format!("{name}: left to Node"));
                left += 1;
                continue;
            }
            (Ok(_), Some(_)) => {
                wrong.push(format!("{name}: not left to Node"));
                continue;
            }
            (Ok(got), None) => got,
        };
        let (want, touches) = wanted(case, &by_name);
        same!(
            got.response.status().as_u16(),
            want["status"],
            format!("{name}: the status")
        );
        let mut headers: BTreeMap<String, String> = got
            .response
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
            .collect();
        if headers.contains_key("content-encoding") {
            headers.remove("content-length"); // hapi sends these in chunks
        }
        let stamped = headers.remove("x-iptv").is_some();
        same!(stamped, want["stamped"], format!("{name}: the stamp"));
        let wanted_headers = words(&want["headers"]);
        for key in headers.keys().chain(wanted_headers.keys()) {
            let (got, want) = (headers.get(key), wanted_headers.get(key));
            if got != want {
                wrong.push(format!("{name}: {key}: got {got:?}, wanted {want:?}"));
            }
        }
        let event = got
            .event
            .map(|e| json!([{ "kind": e.kind, "path": e.path, "detail": e.detail }]));
        let event = event.unwrap_or_default();
        same!(event, case["events"], format!("{name}: the event"));

        let (mut bytes, mut whole) = (Vec::new(), true);
        let mut body = got.response.into_body();
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => {
                    let data = frame.into_data().unwrap();
                    assert!(data.len() as u64 <= PIECE, "{name}");
                    bytes.extend_from_slice(&data);
                }
                Err(_) => {
                    whole = false;
                    break;
                }
            }
        }
        drop(body);
        // hyper sends no body for HEAD.
        if method == Method::HEAD {
            bytes.clear();
        }
        if headers.contains_key("content-encoding") {
            let mut out = Vec::new();
            let mut unpack = flate2::read::GzDecoder::new(&*bytes);
            unpack.read_to_end(&mut out).unwrap();
            bytes = out;
        }
        same!(whole, want["whole"], format!("{name}: whole"));
        if let Some(text) = want["text"].as_str() {
            let mut got = String::from_utf8(bytes).unwrap().replace(login, "LOGIN");
            let from = got.find("?t=").or_else(|| got.find("&t="));
            if let Some(from) = from.filter(|_| case["link"].is_string()) {
                token = got.get(from + 3..from + 35).map(String::from);
            }
            if let Some(token) = &token {
                got = unsigned(&got, token, &secret)
                    .replace(token, "TOKEN")
                    .replace(&session_of(token), "SESSION");
            }
            same!(got, text, format!("{name}: the text"));
        } else {
            same!(bytes.len(), want["length"], format!("{name}: the length"));
            same!(sha1(&bytes), want["sha1"], format!("{name}: the bytes"));
        }

        if case["minted"].is_object() {
            let token = Token::parse(token.as_deref().unwrap()).unwrap();
            let Found::Entry(entry) = tokens.resolve(&token, "192.168.1.2", now_ms()) else {
                panic!("{name}: a link nobody can use");
            };
            let meta = &entry.meta;
            let user = match case["viewer"]["email"].as_str() {
                Some(_) => entry.user.to_string(),
                None => entry
                    .user
                    .replace(&case["viewer"]["userId"].to_string(), "ID"),
            };
            let mut made = json!({
                "resource": &*entry.resource, "userLabel": user,
                "kind": meta.kind.map(Kind::as_str), "itemType": meta.item_type.map(ItemType::as_str),
                "category": meta.category.as_deref(), "itemId": meta.item_id.as_deref(), "hideable": meta.hideable,
            });
            if let Some(label) = &meta.label {
                made["label"] = (**label).into();
            }
            same!(made, case["minted"], format!("{name}: the token"));
        }

        let asked = std::mem::take(&mut *stub.asked.lock().unwrap());
        let asked: Vec<Value> = asked
            .into_iter()
            .map(|(asked, mut headers)| {
                assert_eq!(headers["accept-encoding"], "identity", "{name}");
                let known = ["authorization", "x-emby-token", "accept", "range", "host"];
                headers.retain(|k, _| known.contains(&&**k));
                for value in headers.values_mut() {
                    *value = value.replace(login, "LOGIN");
                }
                json!({ "asked": asked, "headers": headers })
            })
            .collect();
        let mut wanted = case["asked"].as_array().cloned().unwrap_or_default();
        if case["a"].is_string() {
            // The copy is made for HEAD too, so the whole picture is asked for.
            for asked in &mut wanted {
                asked["asked"] = asked["asked"]
                    .as_str()
                    .unwrap()
                    .replace("HEAD ", "GET ")
                    .into();
            }
            until("the copy is written", || library.pictures.cache.at_rest()).await;
        }
        same!(asked, wanted, format!("{name}: what Jellyfin was asked"));

        let lines = lines_of(&access_log).await;
        if case["link"].is_null() {
            let last = lines.last().unwrap();
            assert!(last.starts_with("192.168.1.2: "), "{name}: {last}");
        }
        let lines = lines.join("\n");
        for secret in [KEY, THERE, DOWN, "Amber Tide", "outside", login] {
            assert!(!lines.contains(secret), "{name}: {lines}");
        }
        let (teller, told) = follow_events(&events);
        tellers.push(Told {
            name: name.into(),
            touches,
            teller,
            told,
        });
        answered += 1;
    }
    // "Now watching" is told every two seconds: all cases wait for it together.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    for mut told in tellers {
        let name = &told.name;
        let message = if told.touches.as_array().is_none_or(Vec::is_empty) {
            told.told.try_recv().unwrap_or_default()
        } else {
            let message = tokio::time::timeout(Duration::from_secs(10), told.told.recv());
            message.await.ok().flatten().unwrap_or_default()
        };
        let seen = message["touches"].as_array().into_iter().flatten().map(|t| {
            json!({
                "type": t["type"], "ip": t["ip"], "resource": t["resource"], "user": t["user"],
                "kind": t["meta"]["kind"], "label": t["meta"]["label"], "category": t["meta"]["category"],
            })
        });
        let seen = Value::from_iter(seen);
        same!(seen, told.touches, format!("{name}: touches"));
        told.teller.abort();
    }
    for sign in all["signs"].as_array().unwrap() {
        let of = |i: usize| sign[i].as_str().unwrap();
        let signed = secret.jellyfin_part_signature(of(0), of(1));
        same!(signed, sign[2], "a signature");
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    (answered, left)
}

#[test]
fn a_place_is_below_a_folder_of_its_library() {
    let base = if cfg!(windows) { "C:/media" } else { "/media" };
    let folders = [format!("{base}/films"), format!("{base}/more/")];
    let of = |root: &str, rel: &[&str]| Place::of(&folders, &format!("{base}{root}"), rel);
    for (root, rel) in [
        ("/films", &["a.mkv"][..]),
        ("/films/", &["A (2019)/a.mkv"][..]),
        ("/films/A", &["b", "c.jpg"][..]),
        ("/more", &["./a..b/...mkv"][..]),
    ] {
        assert!(of(root, rel).is_some(), "{root} {rel:?}");
    }
    for (root, rel) in [
        ("/films", &[][..]),
        ("/films", &[""][..]),
        ("/films", &["a", ""][..]),
        ("/films", &["../more/a.mkv"][..]),
        ("/films", &["a/../../b.mkv"][..]),
        ("/films", &["/etc/passwd"][..]),
        ("/films", &["a", "/etc/passwd"][..]),
        ("/films", &["a\0.mkv"][..]),
        ("/films/../secret", &["a.mkv"][..]),
        ("/films2", &["a.mkv"][..]),
        ("/film", &["s/a.mkv"][..]),
        ("", &["films/a.mkv"][..]),
    ] {
        assert!(of(root, rel).is_none(), "{root} {rel:?}");
    }
    let on = |folders: &[&str], root: &str| {
        let folders: Vec<String> = folders.iter().map(|f| f.to_string()).collect();
        Place::of(&folders, root, &["a.mkv"]).is_some()
    };
    assert!(!on(&[], base));
    assert!(!on(&["films"], "films"));
    assert!(!on(&[""], base));
    assert!(!on(&["jellyfin"], ROOT));
    // A database that came from the other kind of system.
    assert_eq!(on(&["D:\\films"], "D:\\films"), cfg!(windows));
    assert_eq!(on(&["/films"], "/films"), !cfg!(windows));
    if cfg!(windows) {
        for rel in [
            "C:a.mkv",
            "C:\\a.mkv",
            "a.mkv:hidden",
            "\\\\host\\a",
            "..\\a",
        ] {
            assert!(!is_plain(rel), "{rel}");
        }
        assert!(is_plain("A\\a.mkv"));
    } else {
        // Names like any other there.
        assert!(is_plain("Alien: Covenant\\x.mkv"));
    }
}

fn place(folder: &Path, rel: &str) -> Place {
    Place::in_folder(folder, &[rel]).unwrap()
}

/// A file that is swapped for a link between the check and the opening.
#[cfg(target_os = "linux")]
#[test]
fn a_link_put_in_its_place_is_not_followed_out() {
    use std::os::unix::fs::symlink;
    let folder = TempFolder::new("local-swap");
    let inside = std::fs::canonicalize(&folder.0).unwrap().join("library");
    std::fs::create_dir_all(inside.join("a")).unwrap();
    let secret = inside.with_file_name("secret");
    std::fs::write(&secret, "x").unwrap();
    let film = inside.join("a/film.mkv");
    std::fs::write(&film, "film").unwrap();
    let here = place(&inside, "a/film.mkv");
    assert!(matches!(here.open(|| {}), Opened::File(_, 4, _)));
    let swapped = here.open(|| {
        std::fs::remove_file(&film).unwrap();
        symlink(&secret, &film).unwrap();
    });
    assert!(matches!(swapped, Opened::Refused));
    // As it is from now on.
    assert!(matches!(here.open(|| {}), Opened::Refused));
    std::fs::remove_file(&film).unwrap();
    // A link that stays inside is one of the owner's own.
    std::fs::write(inside.join("b.mkv"), "other").unwrap();
    symlink(inside.join("b.mkv"), &film).unwrap();
    assert!(matches!(here.open(|| {}), Opened::File(_, 5, _)));
    // No ordinary file: never opened.
    assert!(matches!(place(&inside, "a").open(|| {}), Opened::Gone));
    std::fs::remove_file(&film).unwrap();
    symlink("/dev/zero", &film).unwrap();
    assert!(matches!(here.open(|| {}), Opened::Refused));
}

/// Holds threads up, as a disk that does not answer does, until it is opened.
#[derive(Default)]
struct Gate {
    is_open: Mutex<bool>,
    changed: std::sync::Condvar,
    inside: std::sync::atomic::AtomicUsize,
}

impl Gate {
    fn pass(&self) {
        use std::sync::atomic::Ordering;
        self.inside.fetch_add(1, Ordering::SeqCst);
        let is_open = self.is_open.lock().unwrap();
        drop(
            self.changed
                .wait_while(is_open, |is_open| !*is_open)
                .unwrap(),
        );
        self.inside.fetch_sub(1, Ordering::SeqCst);
    }

    fn open(&self) {
        *self.is_open.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn inside(&self) -> usize {
        self.inside.load(std::sync::atomic::Ordering::SeqCst)
    }
}

async fn until(what: &str, is_so: impl Fn() -> bool) {
    for _ in 0..1000 {
        if is_so() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("not after 5 s: {what}");
}

/// With one thread more in the pool than the library may have.
#[test]
fn disks_that_hang_leave_the_other_threads_free() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(LIBRARY_THREADS + 1)
        .enable_all()
        .build();
    runtime.unwrap().block_on(all_disks_hang());
}

async fn all_disks_hang() {
    let disks = Arc::new(Disks::new(Duration::from_millis(300)));
    let gate: Arc<Gate> = Arc::default();
    let mut asks = tokio::task::JoinSet::new();
    for i in 0..60 {
        let disk = disks.of(Path::new(&format!("/nas/{}", i % 5)));
        let gate = gate.clone();
        asks.spawn(async move { disk.run(move || gate.pass()).await });
    }
    while let Some(asked) = asks.join_next().await {
        assert_eq!(asked.unwrap(), None);
    }
    assert_eq!(gate.inside(), LIBRARY_THREADS, "of all folders together");
    until("it is known", || disks.all.is_full_of_hung(disks.wait)).await;
    // Work that is no disk's still finds a thread; one more folder is told at once.
    let other = tokio::task::spawn_blocking(|| 7);
    assert_eq!(other.await.unwrap(), 7);
    let asked = Instant::now();
    let another = disks.of(Path::new("/nas/another"));
    assert_eq!(another.run(|| 7).await, None);
    assert!(asked.elapsed() < Duration::from_millis(200));
    gate.open();
    until("the threads end", || disks.all.is_idle()).await;
    assert_eq!(another.run(|| 7).await, Some(7));
}

#[tokio::test]
async fn a_folder_that_hangs_leaves_the_others_theirs() {
    let disks = Disks::new(Duration::from_millis(300));
    let gate: Arc<Gate> = Arc::default();
    let (hung, well) = (disks.of(Path::new("/a")), disks.of(Path::new("/b")));
    let asks = (0..DISK_TURNS).map(|_| {
        let (hung, gate) = (hung.clone(), gate.clone());
        tokio::spawn(async move { hung.run(move || gate.pass()).await })
    });
    for asked in asks.collect::<Vec<_>>() {
        assert_eq!(asked.await.unwrap(), None);
    }
    until("it is known", || hung.is_silent()).await;
    let asked = Instant::now();
    assert_eq!(hung.run(|| 7).await, None);
    assert_eq!(well.run(|| 7).await, Some(7));
    assert!(asked.elapsed() < Duration::from_millis(200));
    gate.open();
    until("it answers", || hung.own.is_idle()).await;
    assert!(!hung.is_silent());
    assert_eq!(hung.run(|| 7).await, Some(7));
}

/// Its first files take as long as it starts; whoever waits behind them gets theirs all the same.
#[tokio::test]
async fn a_disk_that_starts_is_waited_for() {
    let disk = Disks::new(Duration::from_millis(1000)).of(Path::new("/a"));
    let mut asks = tokio::task::JoinSet::new();
    for _ in 0..DISK_TURNS * 2 {
        let disk = disk.clone();
        let starts = || std::thread::sleep(Duration::from_millis(600));
        asks.spawn(async move { disk.run(starts).await });
    }
    while let Some(asked) = asks.join_next().await {
        assert_eq!(asked.unwrap(), Some(()));
    }
}

/// How often this process has the file open.
#[cfg(target_os = "linux")]
fn times_open(path: &Path) -> usize {
    let open = std::fs::read_dir("/proc/self/fd").unwrap();
    let open = open.filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok());
    open.filter(|place| place == path).count()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_file_is_closed_by_a_thread_of_its_disk() {
    let folder = TempFolder::new("local-close");
    let here = std::fs::canonicalize(&folder.0).unwrap();
    let film = here.join("film.mkv");
    std::fs::write(&film, pattern(0, 3 * PIECE)).unwrap();
    let library = library(&here, 1);
    let open = library.open(Some(place(&here, "film.mkv")), "").await;
    let length = 3 * PIECE;
    let mut left = library.send(open.unwrap(), 0, length, |_| {}).unwrap();
    left.frame().await.unwrap().unwrap();
    let unused = library.open(Some(place(&here, "film.mkv")), "").await;
    let gate: Arc<Gate> = Arc::default();
    let disk = library.disks.of(&here);
    let busy = (0..DISK_TURNS).map(|_| {
        let (disk, gate) = (disk.clone(), gate.clone());
        tokio::spawn(async move { disk.run(move || gate.pass()).await })
    });
    let busy: Vec<_> = busy.collect();
    until("every place is taken", || gate.inside() == DISK_TURNS).await;
    // The viewer leaves: nothing here waits for the disk, and the file keeps its place.
    drop(left);
    drop(unused);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(times_open(&film), 2);
    assert_eq!(library.files.available_permits(), FILES_MAX - 1);
    gate.open();
    until("closed", || times_open(&film) == 0).await;
    until("its place", || {
        library.files.available_permits() == FILES_MAX
    })
    .await;
    for busy in busy {
        assert_eq!(busy.await.unwrap(), Some(()));
    }
}

#[tokio::test]
async fn a_jellyfin_that_is_away_is_no_bad_login() {
    let all = recorded();
    let folder = TempFolder::new("local-login");
    build(&all, &folder.0);
    let secret = Secret::from_value(all["sealedWith"].as_str().unwrap());
    let (stub, port) = Stub::start().await;
    *stub.session.lock().unwrap() = "no session".into();
    let (facts, config) = (facts(), config(&Value::Null, &folder.0));
    let (tokens, headers) = (StreamTokens::default(), HeaderMap::new());
    let ctx = LinkCtx {
        request: api::Asked {
            method: &Method::GET,
            headers: &headers,
            secure: false,
        },
        stamp: None,
        facts: &facts,
        config: &config,
        secret: &secret,
        tokens: &tokens,
        links_work: true,
        viewer: "viewer@example.org",
        user: 12,
        origin: "http://tv.example.org",
    };
    let asked = LocalPlay {
        id: "LF220",
        title: None,
        client: None,
    };
    let me = |status: u16| json!({ "/Users/Me": { "status": status } });
    // The last page of each row is not asked for: what was said before it is remembered.
    for said in [
        [(503, false), (0, false), (200, true), (401, true)],
        [(302, false), (500, false), (401, false), (200, false)],
    ] {
        let library = library(&folder.0, port);
        for (status, is_direct) in said {
            *stub.pages.lock().unwrap() = match status {
                0 => json!({ "/Users/Me": { "frame": "none" } }),
                status => me(status),
            };
            let response = library.play_link(&asked, &ctx).await.unwrap();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8(body.to_vec()).unwrap();
            assert_eq!(text.contains(THERE), is_direct, "after {status}: {text}");
        }
    }
}

/// Node's answers to the same are in the recording (`changes`): it leaves the app waiting when the file
/// got shorter.
#[tokio::test]
async fn a_file_that_changes_is_sent_whole_or_broken_off() {
    const LONG: u64 = 3 * PIECE + 5;
    let folder = TempFolder::new("local-changes");
    let library = library(&folder.0, 1);
    let film = folder.0.join("film.mkv");
    let begin = async |from: u64, length: u64| {
        std::fs::write(&film, pattern(0, LONG)).unwrap();
        let open = library.open(Some(place(&folder.0, "film.mkv")), "").await;
        let (told, why) = std::sync::mpsc::channel();
        let told = move |kind| told.send(kind).unwrap();
        let open = open.unwrap();
        assert_eq!(open.length, LONG);
        let mut body = library.send(open, from, length, told).unwrap();
        let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(first.len() as u64, PIECE);
        (first.to_vec(), body, why)
    };

    let (mut got, body, _) = begin(3, LONG - 3).await;
    let mut more = File::options().append(true).open(&film).unwrap();
    more.write_all(b"more").unwrap();
    got.extend(body.collect().await.unwrap().to_bytes());
    assert_eq!(got, pattern(3, LONG - 3), "longer");
    drop(more);

    let (_, body, why) = begin(0, LONG).await;
    let shorter = File::options().write(true).open(&film).unwrap();
    shorter.set_len(PIECE + 1).unwrap();
    assert!(body.collect().await.is_err(), "shorter");
    assert_eq!(why.recv().unwrap(), std::io::ErrorKind::UnexpectedEof);
    drop(shorter);

    if cfg!(unix) {
        let (mut got, body, _) = begin(0, LONG).await;
        let other = folder.0.join("other");
        std::fs::write(&other, vec![7; LONG as usize]).unwrap();
        std::fs::rename(&other, &film).unwrap();
        got.extend(body.collect().await.unwrap().to_bytes());
        assert_eq!(got, pattern(0, LONG), "another in its place");
    }
}

#[tokio::test]
async fn viewers_do_not_mix_and_give_their_places_back() {
    const LONG: u64 = 2 * PIECE + 9;
    let folder = TempFolder::new("local-viewers");
    let library = library(&folder.0, 1);
    std::fs::write(folder.0.join("film.mkv"), pattern(0, LONG)).unwrap();
    let mut viewers = tokio::task::JoinSet::new();
    for i in 0..40u64 {
        let (library, here) = (library.clone(), place(&folder.0, "film.mkv"));
        viewers.spawn(async move {
            let open = library.open(Some(here), "").await.unwrap();
            let (from, length) = (i * 1000, LONG - i * 5000);
            let body = library.send(open, from, length, |_| {}).unwrap();
            if i % 4 == 0 {
                return; // leaves
            }
            let got = body.collect().await.unwrap().to_bytes();
            assert_eq!(&got[..], &pattern(from, length)[..]);
        });
    }
    while let Some(viewer) = viewers.join_next().await {
        viewer.unwrap();
    }
    let is_free = || library.files.available_permits() == FILES_MAX;
    until("every place is free", is_free).await;
}

#[test]
fn ranges_are_read_as_node_reads_them() {
    for (range, size, wanted) in [
        ("", 0, Span::Whole),
        ("bytes=0-", 0, Span::None),
        ("bytes=-5", 0, Span::None),
        ("bytes=0-0", 1, Span::Part(0, 0)),
        (" bytes=1-2 ", 9, Span::Part(1, 2)),
        ("bytes=-99", 9, Span::Part(0, 8)),
        ("bytes=7-99999999999999999999999", 9, Span::Part(7, 8)),
        ("bytes=99999999999999999999999-", 9, Span::None),
        ("bytes=1-2-3", 9, Span::None),
        ("bytes=+1-2", 9, Span::None),
    ] {
        assert_eq!(span_of(range, size), wanted, "{range} of {size}");
    }
}

/// These settings must be known to settings.rs: one that is not reads as off.
#[test]
fn the_settings_are_known() {
    let config = Config::read(&Settings::defaults(), Path::new("/data/database.db"));
    assert!(config.direct_streams && config.browser_fallback);
    assert_eq!(config.custom_art, Path::new("/data/custom-art"));
}

/// A pass at night, whose lines nobody reads.
const AT_NIGHT: Pace<'static> = Pace {
    is_night: &|| true,
    say: &|_| {},
};

/// A library of the recorded files whose pictures are asked for one by one.
struct Asking {
    folder: TempFolder,
    secret: Secret,
    config: Config,
    port: u16,
    stub: Arc<Stub>,
}

impl Asking {
    async fn start(name: &str, jellyfin: &str) -> Asking {
        let all = recorded();
        let folder = TempFolder::new(name);
        build(&all, &folder.0);
        let (stub, port) = Stub::start().await;
        *stub.session.lock().unwrap() = "no session".into();
        Asking {
            secret: Secret::from_value(all["sealedWith"].as_str().unwrap()),
            config: config(&json!({ "jf": jellyfin }), &folder.0),
            folder,
            port,
            stub,
        }
    }

    /// As after a start: nothing in memory. Nobody waits longer than `wait` for a picture.
    fn library(&self, wait: u64) -> Arc<Library> {
        let mut library = library(&self.folder.0, self.port);
        let pictures = pictures_of(&mut library);
        pictures.wait = Duration::from_millis(wait);
        pictures.pause = Duration::from_millis(1);
        pictures.program = vec!["no-such-program-here".into()];
        library
    }

    fn films(&self) -> PathBuf {
        let tree = self
            .folder
            .0
            .join("tree")
            .to_str()
            .unwrap()
            .replace('\\', "/");
        PathBuf::from(format!("{tree}/films"))
    }

    /// `more`: the rest of the query. The status, whether it may be kept for good, and the picture.
    async fn ask(&self, library: &Arc<Library>, address: &str, more: &str) -> (u16, bool, Vec<u8>) {
        let signature = self.secret.local_art_signature(address);
        let query = format!("a={address}&s={signature}{more}");
        let (headers, facts) = (HeaderMap::new(), facts());
        let (tokens, events) = (StreamTokens::default(), StreamEvents::default());
        let access_log: Arc<AccessLog> = Arc::default();
        let ctx = Ctx {
            request: api::Asked {
                method: &Method::GET,
                headers: &headers,
                secure: false,
            },
            path: PICTURE,
            query: Some(&query),
            peer: "192.168.1.2",
            ip: "127.0.0.1",
            agent: None,
            stamp: None,
            facts: &facts,
            config: &self.config,
            secret: &self.secret,
            tokens: &tokens,
            events: &events,
            access_log: &access_log,
        };
        let response = library.answer(&ctx).await.unwrap().response;
        let status = response.status().as_u16();
        let cache = response.headers().get(header::CACHE_CONTROL);
        let is_kept = cache.is_some_and(|cache| cache.to_str().unwrap().ends_with("immutable"));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, is_kept, body.to_vec())
    }

    async fn at_rest(&self, library: &Arc<Library>) {
        until("the copies are made", || library.pictures.cache.at_rest()).await;
    }
}

/// Every place at the disk of `folder` is taken by work that waits for `gate`.
async fn hang(library: &Library, folder: &Path, gate: &Arc<Gate>) {
    let disk = library.disks.of(folder);
    for _ in 0..DISK_TURNS {
        let (disk, gate) = (disk.clone(), gate.clone());
        tokio::spawn(async move { disk.run(move || gate.pass()).await });
    }
    until("the disk hangs", || gate.inside() == DISK_TURNS).await;
}

/// Asks for all of them at once: what each got, and after how long.
async fn ask_all(
    asking: &Arc<Asking>,
    library: &Arc<Library>,
    of: &[&'static str],
    widths: &[&'static str],
) -> Vec<(u16, bool, Duration)> {
    let mut asks = tokio::task::JoinSet::new();
    for address in of.iter().copied() {
        for more in widths.iter().copied() {
            let (asking, library) = (asking.clone(), library.clone());
            asks.spawn(async move {
                let begun = Instant::now();
                let (status, is_kept, _) = asking.ask(&library, address, more).await;
                (status, is_kept, begun.elapsed())
            });
        }
    }
    asks.join_all().await
}

const FIVE: [&str; 5] = [
    "1.poster.5",
    "1.backdrop.5",
    "1.logo.5",
    "7.poster.5",
    "2.poster.6",
];

#[tokio::test]
async fn few_requests_wait_for_a_disk_that_hangs() {
    let asking = Arc::new(Asking::start("pictures-asleep", "off").await);
    let library = asking.library(1500);
    let gate: Arc<Gate> = Arc::default();
    hang(&library, &asking.films(), &gate).await;
    let all = ask_all(&asking, &library, &FIVE, &["", "&w=780", "&w=1280"]).await;
    // None of them may be kept; four waited, the others were told at once.
    assert!(
        all.iter()
            .all(|(status, is_kept, _)| (*status, *is_kept) == (503, false))
    );
    let waited = |at: &&(u16, bool, Duration)| at.2 >= Duration::from_millis(1500);
    assert_eq!((all.len(), all.iter().filter(waited).count()), (15, 4));
    // What needs no disk of the library is not held up: a copy, and a picture chosen in Admin.
    let begun = Instant::now();
    let got = asking.ask(&library, "1.poster.5", "&w=342").await;
    assert_eq!(got, (200, true, pattern(0, 700)));
    let got = asking.ask(&library, "cmovie_77.poster.1", "").await;
    assert_eq!(got, (200, true, pattern(0, 2000)));
    assert!(begun.elapsed() < Duration::from_millis(1000));
    assert_eq!(gate.inside(), DISK_TURNS);
    // The disk has started: what was asked for is there, without another read.
    gate.open();
    asking.at_rest(&library).await;
    std::fs::rename(asking.films(), asking.folder.0.join("away")).unwrap();
    let got = asking.ask(&library, "1.poster.5", "&w=780").await;
    assert_eq!(got, (200, true, pattern(0, 3000)));
}

#[tokio::test]
async fn a_disk_that_starts_in_time_gives_the_picture() {
    let asking = Asking::start("pictures-starting", "off").await;
    let library = asking.library(15_000);
    let gate: Arc<Gate> = Arc::default();
    hang(&library, &asking.films(), &gate).await;
    let opened = gate.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        opened.open();
    });
    let got = asking.ask(&library, "1.poster.5", "&w=780").await;
    assert_eq!(got, (200, true, pattern(0, 3000)));
}

#[tokio::test]
async fn an_original_that_was_not_scaled_is_sent_and_not_kept() {
    let asking = Asking::start("pictures-failed", "off").await;
    let film = asking.films().join("Amber Tide (2019)");
    let large = [&[0xff, 0xd8, 0xff, 0xe0][..], &pattern(0, 5000)].concat();
    std::fs::write(film.join("poster.jpg"), &large).unwrap();
    // ffmpeg does not start: the whole picture, which the app asks for again soon.
    let library = asking.library(20_000);
    for _ in 0..2 {
        let got = asking.ask(&library, "1.poster.5", "&w=780").await;
        assert_eq!(got, (200, false, large.clone()));
    }
    asking.at_rest(&library).await;
    // It works again: nothing stands in the small one's place.
    let script = asking.folder.0.join("fake.mjs");
    let says = "process.stdin.resume();process.stdin.on('end',()=>process.stdout.write('small'));";
    std::fs::write(&script, says).unwrap();
    let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
    let mut library = asking.library(20_000);
    pictures_of(&mut library).program = vec![node, script.into_os_string()];
    let got = asking.ask(&library, "1.poster.5", "&w=780").await;
    assert_eq!(got, (200, true, b"small".to_vec()));
}

#[tokio::test]
async fn a_jellyfin_that_hangs_leaves_the_folders_their_turns() {
    let asking = Arc::new(Asking::start("pictures-apart", "up").await);
    let page = |more: &str| {
        let path = format!("/Items/000000000000000000000000000000b0/Images/Primary{more}");
        (path, json!({ "n": 900, "wait": 700 }))
    };
    let pages = ["", "?maxWidth=342&quality=90", "?maxWidth=780&quality=90"].map(page);
    *asking.stub.pages.lock().unwrap() = Value::Object(pages.into_iter().collect());
    let library = asking.library(500);
    ask_all(
        &asking,
        &library,
        &["10.poster.9"],
        &["", "&w=342", "&w=780"],
    )
    .await;
    let mut library = library;
    // The three go on at Jellyfin; a folder's picture is made meanwhile.
    let got = asking.ask(&library, "1.logo.5", "").await;
    assert_eq!(got, (200, true, pattern(0, 900)));
    assert!(!library.pictures.cache.at_rest());
    asking.at_rest(&library).await;
    library = asking.library(500);
    let got = asking.ask(&library, "10.poster.9", "&w=342").await;
    assert_eq!(got, (200, true, pattern(0, 900)));
}

#[tokio::test]
async fn what_cannot_be_made_starts_no_disk_again() {
    let asking = Asking::start("pictures-noted", "off").await;
    let facts = facts();
    let make = async |library: &Arc<Library>| {
        let made = library.make_ahead(&asking.config, &facts, &asking.secret, &AT_NIGHT);
        made.await.unwrap().made
    };
    let library = asking.library(1);
    assert!(make(&library).await > 0);
    asking.at_rest(&library).await;
    // After a start: some are gone, and that is known. The disk is not asked.
    let library = asking.library(1);
    let gate: Arc<Gate> = Arc::default();
    hang(&library, &asking.films(), &gate).await;
    let made = timeout(Duration::from_secs(5), make(&library)).await;
    gate.open();
    assert_eq!(made.expect("it waited for the disk"), 0);
    // The scan saw another file: it is tried.
    let film = asking.films().join("Amber Tide (2019)");
    std::fs::write(film.join("gone.jpg"), pattern(0, 1234)).unwrap();
    let conn = Connection::open(asking.folder.0.join("database.db")).unwrap();
    let art = r#"{"poster":"gone.jpg","v":5,"seen":{"poster":{"is":"gone.jpg|1234|1","v":77}}}"#;
    conn.execute("UPDATE local_items SET art = ?1 WHERE id = 2", [art])
        .unwrap();
    let library = asking.library(1);
    // In both of its sizes.
    assert_eq!(make(&library).await, 2);
    let got = asking.ask(&library, "2.poster.77", "&w=342").await;
    assert_eq!(got, (200, true, pattern(0, 1234)));
}

/// A folder without its disk: not there, or the empty one it is mounted on.
#[tokio::test]
async fn pictures_of_a_folder_that_was_away_are_made_when_it_is_back() {
    for is_empty in [false, true] {
        let asking = Asking::start(&format!("pictures-away-{is_empty}"), "off").await;
        let (films, away) = (asking.films(), asking.folder.0.join("away"));
        let facts = facts();
        std::fs::rename(&films, &away).unwrap();
        if is_empty {
            std::fs::create_dir(&films).unwrap();
        }
        let library = asking.library(1);
        let pass = library.make_ahead(&asking.config, &facts, &asking.secret, &AT_NIGHT);
        assert!(pass.await.unwrap().left > 0);
        asking.at_rest(&library).await;
        if is_empty {
            std::fs::remove_dir(&films).unwrap();
        }
        std::fs::rename(&away, &films).unwrap();
        // The same library, then one after a start: nothing was noted in either.
        let again = asking.library(1);
        let pass = library.make_ahead(&asking.config, &facts, &asking.secret, &AT_NIGHT);
        assert!(pass.await.unwrap().made > 0);
        asking.at_rest(&library).await;
        let pass = again.make_ahead(&asking.config, &facts, &asking.secret, &AT_NIGHT);
        assert_eq!(pass.await.unwrap().made, 0);
        let got = asking.ask(&again, "1.backdrop.5", "&w=1280").await;
        assert_eq!(got, (200, true, pattern(0, 300_000)));
    }
}

#[test]
fn only_an_error_of_the_disk_is_no_answer() {
    use std::io::ErrorKind;
    assert!(is_answer(ErrorKind::NotFound) && is_answer(ErrorKind::PermissionDenied));
    // EIO.
    let broken = std::io::Error::from_raw_os_error(5).kind();
    assert!(cfg!(windows) || !is_answer(broken));
}

#[tokio::test]
async fn by_day_only_what_is_new_is_made_and_the_rest_at_night() {
    let asking = Asking::start("pictures-night", "off").await;
    let mut library = asking.library(1);
    pictures_of(&mut library).hour = Duration::ZERO;
    let facts = facts();
    let lines: Mutex<Vec<Value>> = Mutex::default();
    let say = |line: Value| lines.lock().unwrap().push(line);
    // So many looks at the clock find it night.
    let looks = Mutex::new(0_usize);
    let is_night = || {
        let mut looks = looks.lock().unwrap();
        let less = looks.checked_sub(1);
        *looks = less.unwrap_or(0);
        less.is_some()
    };
    let pace = Pace {
        is_night: &is_night,
        say: &say,
    };
    let pass = async || {
        let pass = library.make_ahead(&asking.config, &facts, &asking.secret, &pace);
        let pass = pass.await.unwrap();
        asking.at_rest(&library).await;
        (
            pass.made,
            pass.left,
            std::mem::take(&mut *lines.lock().unwrap()),
        )
    };
    // By day, after a start: said, and left for the night.
    let (made, missing, said) = pass().await;
    assert!(made == 0 && missing > 5);
    let [begun, ended] = &said[..] else {
        panic!("{said:?}");
    };
    assert_eq!(begun["event"], "library_pictures_missing");
    assert_eq!(
        (&begun["missing"], &begun["now"]),
        (&json!(missing), &json!(0))
    );
    assert!(begun["folder"].as_str().unwrap().ends_with("local"));
    assert_eq!(
        (&ended["made"], &ended["left"]),
        (&json!(0), &json!(missing))
    );
    // A scan found another picture: made at once, in both sizes, and nothing else.
    let conn = Connection::open(asking.folder.0.join("database.db")).unwrap();
    let art = r#"{"poster":"poster.jpg","v":78}"#;
    conn.execute("UPDATE local_items SET art = ?1 WHERE id = 7", [art])
        .unwrap();
    let film = asking.films().join("Again");
    if !film.join("poster.jpg").exists() {
        std::fs::create_dir_all(&film).unwrap();
        std::fs::write(film.join("poster.jpg"), pattern(0, 1234)).unwrap();
    }
    let (made, still, said) = pass().await;
    assert_eq!((made, &said[0]["now"]), (2, &json!(2)));
    // The night ends in the middle, and the next one goes on. How far it is, is said on the way.
    *looks.lock().unwrap() = 3;
    let (_, left, said) = pass().await;
    assert!(left > 0 && left < still, "{left} of {still}");
    assert!(
        said.iter()
            .any(|line| line["event"] == "library_pictures_going")
    );
    *looks.lock().unwrap() = 1000;
    let (_, left, said) = pass().await;
    assert_eq!((left, &said.last().unwrap()["why"]), (0, &json!("done")));
    // Nothing is missing: nothing is said.
    let (_, _, said) = pass().await;
    assert!(said.is_empty(), "{said:?}");
}

#[tokio::test]
async fn copies_are_made_ahead_in_their_turn() {
    let asking = Asking::start("pictures-turn", "off").await;
    let library = asking.library(1);
    let facts = facts();
    let work = library.make_ahead(&asking.config, &facts, &asking.secret, &AT_NIGHT);
    let has_begun = || !library.pictures.notes.is_empty();
    let viewer = async {
        let got = asking.ask(&library, "1.poster.5", "&w=342").await;
        assert_eq!(got.0, 200);
    };
    let made = portalcast_base::heavy_turn::waits_its_turn(work, has_begun, viewer).await;
    assert!(made.unwrap().made > 0);
}

#[tokio::test]
async fn a_slow_jellyfin_holds_up_no_page_and_is_asked_once() {
    let asking = Asking::start("pictures-jellyfin", "up").await;
    let path = "/Items/000000000000000000000000000000b0/Images/Primary?maxWidth=342&quality=90";
    *asking.stub.pages.lock().unwrap() = json!({ path: { "n": 900, "wait": 1500 } });
    let library = asking.library(100);
    let begun = Instant::now();
    for _ in 0..5 {
        let (status, is_kept, _) = asking.ask(&library, "10.poster.9", "&w=342").await;
        assert_eq!((status, is_kept), (503, false));
    }
    assert!(begun.elapsed() < Duration::from_millis(1400));
    asking.at_rest(&library).await;
    // Also after a start.
    for library in [library, asking.library(100)] {
        let got = asking.ask(&library, "10.poster.9", "&w=342").await;
        assert_eq!(got, (200, true, pattern(0, 900)));
    }
    assert_eq!(asking.stub.asked.lock().unwrap().len(), 1);
}

/// A drawing too large for its memory brought a Jellyfin down, again and again.
#[tokio::test]
async fn no_picture_brings_jellyfin_down_twice() {
    let asking = Asking::start("pictures-too-large", "up").await;
    let item = "/Items/000000000000000000000000000000b0/Images";
    let sizes = json!([
        { "ImageType": "Backdrop", "ImageIndex": 1, "Width": 90_000, "Height": 90_000 },
        { "ImageType": "Backdrop", "ImageIndex": 0, "Width": 12_000, "Height": 4791 },
        { "ImageType": "Logo", "ImageIndex": null, "Width": 61_845, "Height": 4713 },
        { "ImageType": "Primary", "Width": 2000, "Height": 3000 },
    ]);
    let (still, small) = (
        "/Items/00000000000000000000000000000069/Images",
        "?maxWidth=342&quality=90",
    );
    *asking.stub.pages.lock().unwrap() = json!({
        item: { "text": sizes.to_string() },
        format!("{item}/Logo"): { "n": 900 },
        format!("{item}/Backdrop/0?maxWidth=780&quality=90"): { "n": 900 },
        // It falls over while it draws.
        format!("{item}/Primary{small}"): { "frame": "none" },
        format!("{item}/Primary?maxWidth=780&quality=90"): { "n": 900 },
        format!("{item}/Backdrop/0?maxWidth=1280&quality=90"): { "status": 500 },
        // Away, for now.
        still: { "frame": "none" },
        format!("{still}/Primary{small}"): { "n": 700 },
    });
    let drawn = |of: &str| {
        let asked = asking.stub.asked.lock().unwrap();
        asked.iter().filter(|(path, _)| path.contains(of)).count()
    };
    let library = asking.library(15_000);
    for _ in 0..2 {
        let got = asking.ask(&library, "10.logo.9", "").await;
        assert_eq!((got.0, got.1), (404, false));
        // No other width of it either.
        for width in ["&w=342", "&w=780"] {
            let got = asking.ask(&library, "10.poster.9", width).await;
            assert_eq!((got.0, got.1), (502, false));
        }
    }
    assert_eq!((drawn("/Logo"), drawn("/Primary")), (0, 1));
    let got = asking.ask(&library, "10.backdrop.9", "&w=780").await;
    assert_eq!(got, (200, true, pattern(0, 900)));
    // One that is only away is asked again.
    let got = asking.ask(&library, "f105.still.0", "&w=342").await;
    assert_eq!((got.0, drawn(still)), (502, 0));
    asking.stub.pages.lock().unwrap()[still] = Value::Null;
    let got = asking.ask(&library, "f105.still.0", "&w=342").await;
    assert_eq!(got, (200, true, pattern(0, 700)));
    // The pass goes by it, and so does the next start.
    let facts = facts();
    for library in [asking.library(15_000), library] {
        let got = asking.ask(&library, "10.poster.9", "&w=780").await;
        assert_eq!(got.0, 502);
        let pass = library.make_ahead(&asking.config, &facts, &asking.secret, &AT_NIGHT);
        pass.await.unwrap();
        asking.at_rest(&library).await;
        let got = asking.ask(&library, "10.poster.9", "&w=342").await;
        assert_eq!(got.0, 502);
        assert_eq!((drawn("/Logo"), drawn(&format!("{item}/Primary"))), (0, 1));
    }
    // A Jellyfin that gives no picture at all, and is there: tried again soon.
    let state = asking.folder.0.join("cache/local/not-made.json");
    let notes = std::fs::read_to_string(state).unwrap();
    let notes: Value = serde_json::from_str(&notes).unwrap();
    let until = |name: &str| notes[name]["until"].as_u64();
    assert!(until("10.poster.9|all").unwrap() > now_ms() + 23 * 3_600_000);
    assert_eq!(
        (until("10.logo.9|all"), notes["10.logo.9|all"].is_object()),
        (None, true)
    );
    assert!(until("10.backdrop.9|all").unwrap() < now_ms() + 120_000);
    assert!(*asking.stub.sizes.lock().unwrap() > 0);
}

#[tokio::test]
async fn a_changed_picture_shows_and_a_removed_copy_is_made_again() {
    let asking = Asking::start("pictures-changed", "off").await;
    let films = asking.films().join("Amber Tide (2019)");
    let library = asking.library(20_000);
    let got = asking.ask(&library, "1.poster.5", "").await;
    assert_eq!(got.2, pattern(0, 3000));
    asking.at_rest(&library).await;
    // Changed: the same address goes on with its copy, the scan's new one has the new picture.
    std::fs::write(films.join("poster.jpg"), pattern(7, 4000)).unwrap();
    assert_eq!(
        asking.ask(&library, "1.poster.5", "").await.2,
        pattern(0, 3000)
    );
    assert_eq!(
        asking.ask(&library, "1.poster.6", "").await.2,
        pattern(7, 4000)
    );
    // Changed in Admin: at once, with a new version too.
    let chosen = asking.config.custom_art.join("movie_77/poster.jpg");
    assert_eq!(
        asking.ask(&library, "cmovie_77.poster.1", "").await.2,
        pattern(0, 2000)
    );
    std::fs::write(chosen, pattern(9, 2100)).unwrap();
    assert_eq!(
        asking.ask(&library, "cmovie_77.poster.2", "").await.2,
        pattern(9, 2100)
    );
    asking.at_rest(&library).await;
    // Removed to make room.
    std::fs::remove_dir_all(&asking.config.image_cache).unwrap();
    let library = asking.library(20_000);
    let got = asking.ask(&library, "1.poster.5", "").await;
    assert_eq!(got, (200, true, pattern(7, 4000)));
}

#[tokio::test]
async fn after_a_scan_every_copy_is_there() {
    let asking = Asking::start("pictures-ahead", "off").await;
    let before = std::fs::read_dir(asking.films()).unwrap().count();
    let make = async |library: &Arc<Library>| {
        let facts = facts();
        let made = library.make_ahead(&asking.config, &facts, &asking.secret, &AT_NIGHT);
        let made = made.await.unwrap().made;
        asking.at_rest(library).await;
        made
    };
    assert!(make(&asking.library(1)).await > 0);
    // Those that are there are not made again, and nothing was written in the library.
    assert_eq!(make(&asking.library(1)).await, 0);
    assert_eq!(std::fs::read_dir(asking.films()).unwrap().count(), before);
    // The library's disk is gone.
    std::fs::rename(asking.films(), asking.folder.0.join("away")).unwrap();
    let library = asking.library(1);
    for (address, more, n) in [
        ("1.poster.5", "&w=342", 700),
        ("1.poster.5", "&w=780", 3000),
        ("1.backdrop.5", "&w=1280", 300_000),
        ("1.logo.5", "", 900),
    ] {
        let got = asking.ask(&library, address, more).await;
        assert_eq!(got, (200, true, pattern(0, n)), "{address}{more}");
    }
}
