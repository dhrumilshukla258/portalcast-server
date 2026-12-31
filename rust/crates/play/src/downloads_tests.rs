use super::*;
use crate::provider_downloads::is_plain_range;
use crate::stream_events::StreamEvents;
use crate::stream_tokens::StreamTokens;
use portalcast_base::access_log::AccessLog;
use portalcast_net::testing::{lines_of, set_up, sha1, words};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Mutex;

fn recorded() -> Value {
    let file = portalcast_base::testing::cases().join("leftovers.json");
    serde_json::from_str(&std::fs::read_to_string(file).expect("leftovers.json")).expect("json")
}

#[test]
fn the_route_is_get_and_head_of_one_path() {
    assert!(is_asked(&Method::GET, "/api/v2/download"));
    assert!(is_asked(&Method::HEAD, "/api/v2/download"));
    assert!(!is_asked(&Method::POST, "/api/v2/download"));
    assert!(!is_asked(&Method::GET, "/api/v2/download/"));
    assert!(!is_asked(&Method::GET, "/api/v2/download-link"));
}

#[test]
fn names_are_cleaned_and_sent_twice() {
    let name = disposition(Some("Amber Tide (2019)"), false, Some("7"), "mp4");
    assert_eq!(
        name,
        "attachment; filename=\"Amber Tide (2019).mp4\"; filename*=UTF-8''Amber%20Tide%20%282019%29.mp4"
    );
    let name = disposition(Some("a/b\\c\"d"), false, Some("7"), "mp4");
    assert!(
        name.starts_with("attachment; filename=\"abcd.mp4\""),
        "{name}"
    );
    let name = disposition(Some("  \u{a0} "), true, Some("9"), "ts");
    assert!(
        name.starts_with("attachment; filename=\"episode_9.ts\""),
        "{name}"
    );
    let name = disposition(None, false, Some("7"), "mp4");
    assert!(
        name.starts_with("attachment; filename=\"movie_7.mp4\""),
        "{name}"
    );
    let name = disposition(Some("Zwölf 100%"), false, Some("7"), "mp4");
    assert!(name.contains("filename=\"Zw_lf 100_.mp4\""), "{name}");
    assert!(
        name.ends_with("filename*=UTF-8''Zw%C3%B6lf%20100%25.mp4"),
        "{name}"
    );
    assert!(HeaderValue::from_str(&name).is_ok());
}

#[test]
fn a_token_is_read_as_javascript_reads_it() {
    let target = Target::of(&json!({"id": "7", "series": 0, "isSeries": 1, "cmd": "x"})).unwrap();
    assert_eq!(target.id.as_deref(), Some("7"));
    assert_eq!(target.series, None);
    assert!(target.is_series);
    assert!(Target::of(&json!({"id": 7})).is_err());
    assert!(Target::of(&json!({"cmd": ["a"]})).is_err());
    let target = Target::of(&json!({"id": "7", "cmd": ""})).unwrap();
    assert_eq!(target.cmd, None);
    // What a portal is asked: its own command, never an address a CDN gave.
    let own = Target::of(&json!({"id": "7", "cmd": "ffmpeg http://x/y"})).unwrap();
    assert_eq!(own.internal_cmd(), None);
    let own = Target::of(&json!({"id": "7", "cmd": "/media/file_7.mpg"})).unwrap();
    let asked = own.asked(&HeaderMap::new());
    assert_eq!(asked["cmd"], "/media/file_7.mpg");
    assert_eq!(asked["series"], "0");
    assert!(asked["range"].is_null() && asked["ifRange"].is_null());
    let asked = own.asked(&resume(Some("bytes=5-"), Some("\"abc\"")));
    assert_eq!(asked["range"], "bytes=5-");
    assert_eq!(asked["ifRange"], "\"abc\"");
}

#[test]
fn the_names_node_made_are_made_the_same() {
    let all = recorded();
    let mut seen = 0;
    for case in all["downloads"]["cases"].as_array().unwrap() {
        let said = case["answer"]["headers"]["content-disposition"].as_str();
        let (Some(said), None) = (said, case.get("rust")) else {
            continue;
        };
        let payload = &case["payload"];
        let cmd = payload["cmd"].as_str().unwrap_or_default();
        let ending = if cmd.contains(".m3u8") {
            "ts".to_string()
        } else {
            ending_of(cmd).to_str().unwrap().to_string()
        };
        let title = payload["title"].as_str();
        let is_series = payload["isSeries"].as_bool().unwrap_or(false);
        let id = payload["id"].as_str();
        let ours = disposition(title, is_series, id, &ending);
        let plain = ours.split("; filename*=").next().unwrap();
        // A recording made since Node writes both names has the second too.
        let said = said.split("; filename*=").next().unwrap();
        assert_eq!(plain, said.replace('%', "_"), "{}", case["name"]);
        seen += 1;
    }
    assert!(seen > 40, "{seen}");
}

#[test]
fn only_plain_ranges_are_asked_of_the_provider() {
    for yes in ["bytes=0-", "bytes=100-199", "bytes=5-5"] {
        assert!(is_plain_range(yes), "{yes}");
    }
    for no in [
        "bytes=-10",
        "bytes=9-3",
        "bytes=1-2,5-6",
        "BYTES=5-6",
        "items=0-9",
        "bytes=",
        "bytes=a-",
        "bytes=1-b",
        "bytes=1234567890123456-",
    ] {
        assert!(!is_plain_range(no), "{no}");
    }
}

#[test]
fn an_answer_that_does_not_start_where_asked_is_asked_for_again() {
    let place = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_RANGE, HeaderValue::from_str(value).unwrap());
        headers
    };
    let range = &resume(Some("bytes=1000-"), None);
    let part = StatusCode::PARTIAL_CONTENT;
    assert!(!must_start_over(
        part,
        &place("bytes 1000-4999/5000"),
        range
    ));
    assert!(must_start_over(part, &place("bytes 0-4999/5000"), range));
    assert!(must_start_over(part, &HeaderMap::new(), range));
    assert!(must_start_over(
        StatusCode::RANGE_NOT_SATISFIABLE,
        &HeaderMap::new(),
        range
    ));
    // A provider that ignores the range sends the whole file: hapi's rules cut it.
    assert!(!must_start_over(StatusCode::OK, &HeaderMap::new(), range));
    assert!(!must_start_over(
        StatusCode::FORBIDDEN,
        &HeaderMap::new(),
        range
    ));
    // No range was asked for: whatever comes is taken.
    assert!(!must_start_over(
        StatusCode::RANGE_NOT_SATISFIABLE,
        &HeaderMap::new(),
        &HeaderMap::new()
    ));
    // The app has the beginning of another file than this part is of.
    let mut of_a_file = place("bytes 1000-4999/5000");
    of_a_file.insert(header::ETAG, HeaderValue::from_static("\"new\""));
    let when = "Tue, 22 Dec 2026 10:00:00 GMT";
    of_a_file.insert(header::LAST_MODIFIED, HeaderValue::from_static(when));
    for (tag, is_other) in [("\"new\"", false), (when, false), ("\"old\"", true)] {
        let range = resume(Some("bytes=1000-"), Some(tag));
        assert_eq!(must_start_over(part, &of_a_file, &range), is_other, "{tag}");
        let unnamed = place("bytes 1000-4999/5000");
        assert!(!must_start_over(part, &unnamed, &range), "{tag}");
    }
}

#[test]
fn a_stalled_app_is_let_go_after_the_relays_limit() {
    assert_eq!(STALLED, VIDEO.silent);
    // To the provider's server a download looks like the player it says it is.
    assert_eq!(LIMITS.title_case, VIDEO.title_case);
    assert!(player(&resume(Some("bytes=5-"), None)).contains_key(header::RANGE));
    assert!(!player(&HeaderMap::new()).contains_key(header::RANGE));
}

/// Headers of the provider's that Node hands on for Xtream and M3U and this does not.
const NOT_KEPT: [&str; 1] = ["set-cookie"];

/// One recorded request: how it is asked, and its token as Node hands it over.
struct Request {
    method: Method,
    headers: HeaderMap,
    query: Option<String>,
    tokens: StreamTokens,
}

impl Request {
    fn of(case: &Value) -> Request {
        let id = "1".repeat(32);
        let mut entry = case["entry"].clone();
        entry["id"] = id.clone().into();
        entry["createdAt"] = now_ms().into();
        entry["lastSeen"] = now_ms().into();
        let tokens = StreamTokens::default();
        let put = tokens.put(&json!({ "tokens": [entry], "seen": {} }));
        assert_eq!(put.unwrap()["refused"], json!([]), "{}", case["name"]);
        let mut headers = HeaderMap::new();
        for (name, value) in case["headers"].as_object().into_iter().flatten() {
            let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
            headers.insert(name, value.as_str().unwrap().parse().unwrap());
        }
        let query = match case["how"].as_str() {
            Some("none") => None,
            Some("unknown") => Some(format!("t={}", "f".repeat(32))),
            Some("twice") => Some(format!("t={id}&t={id}")),
            _ => Some(format!("t={id}")),
        };
        Request {
            method: case["method"].as_str().unwrap_or("GET").parse().unwrap(),
            headers,
            query,
            tokens,
        }
    }
}

/// `direct_links`: false for a portal.
async fn ask<P: Portal>(
    downloads: &Downloads,
    asked: &Request,
    facts: &Facts,
    portal: Option<&P>,
) -> (Result<Answered, Left>, Arc<AccessLog>) {
    let stamp = api::Stamp {
        iptv: "online".into(),
        ..api::Stamp::default()
    };
    let (events, access_log) = (StreamEvents::default(), Arc::<AccessLog>::default());
    let ctx = Ctx {
        request: api::Asked {
            method: &asked.method,
            headers: &asked.headers,
            secure: false,
        },
        path: PATH,
        query: asked.query.as_deref(),
        ip: "127.0.0.1",
        agent: None,
        stamp: Some(&stamp),
        facts,
        direct_links: portal.is_none(),
        home_network: true,
        retries: 3,
        timeout: Duration::from_secs(5),
        tokens: &asked.tokens,
        events: &events,
        access_log: &access_log,
    };
    (downloads.answer(&ctx, portal).await, access_log)
}

/// The bytes, and whether they were all.
async fn read(mut body: Body) -> (Vec<u8>, bool) {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(frame) => bytes.extend_from_slice(&frame.into_data().unwrap()),
            Err(_) => return (bytes, false),
        }
    }
    (bytes, true)
}

fn headers_of(response: &Response<Body>) -> BTreeMap<String, String> {
    let headers = response.headers().iter();
    headers
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
        .collect()
}

/// Every recorded download, on the recorded provider: the status, the headers and the bytes, or that it is Node's; and
/// what the provider was asked.
#[tokio::test]
async fn downloads_are_answered_as_node_answers_them() {
    let all = recorded();
    let (mut answered, mut left) = (0, 0);
    for case in all["downloads"]["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        // Node's words for an address that is refused; which side answers is all the same.
        if name == "302 to this machine" {
            continue;
        }
        // Its own connections: none is kept from the case before.
        let setup = set_up(&all, &all["downloads"]["head"]).await;
        *setup.provider.pages.lock().unwrap() = case["pages"].clone();
        let downloads = Downloads {
            upstream: setup.relays.upstream(),
            direct: true,
            alone: false,
        };
        let request = Request::of(case);
        let nobody = None::<&crate::provider_side::Side>;
        let (got, access_log) = ask(&downloads, &request, &setup.facts, nobody).await;
        if let Some(why) = case["left"].as_str() {
            assert_eq!(got.err(), Some(why), "{name}");
            assert!(lines_of(&access_log).await.is_empty(), "{name}: logged");
            left += 1;
            continue;
        }
        let response = got
            .unwrap_or_else(|why| panic!("{name}: left to Node, {why}"))
            .response;
        // On purpose otherwise (gen-leftovers.ts `rust` says why): the file comes all the same.
        let differs = case["rust"].is_string();
        let is_ours = name == "a title with letters outside Latin-1";
        let want = &case["answer"];
        let status = if is_ours {
            json!(200)
        } else {
            want["status"].clone()
        };
        assert_eq!(json!(response.status().as_u16()), status, "{name}");
        let mut headers = headers_of(&response);
        let is_stamped = json!(headers.remove("x-iptv").is_some());
        // Node's 500 comes from hapi itself, without what the server adds; the file has it.
        let stamped = if is_ours {
            json!(true)
        } else {
            want["stamped"].clone()
        };
        assert_eq!(is_stamped, stamped, "{name}: the stamp");
        assert!(!headers.contains_key("set-cookie"), "{name}");
        let file_name = headers.get_mut("content-disposition");
        if let Some(file_name) = file_name {
            // What an old app reads of it is what Node sent.
            let plain = file_name.split("; filename*=").next().unwrap().to_string();
            *file_name = plain;
        }
        let mut wanted = words(&want["headers"]);
        wanted.retain(|name, _| !NOT_KEPT.contains(&&**name));
        wanted.remove("access-control-allow-credentials");
        headers.remove("access-control-allow-credentials");
        if let Some(said) = wanted.get_mut("content-disposition") {
            let plain = said.split("; filename*=").next().unwrap().to_string();
            *said = plain;
        }
        if !differs {
            assert_eq!(headers, wanted, "{name}");
        }
        let (mut bytes, whole) = read(response.into_body()).await;
        // hyper sends no body for HEAD.
        if request.method == Method::HEAD {
            bytes.clear();
        }
        if !differs {
            assert_eq!(whole, want["whole"], "{name}: whole");
            assert_eq!(json!(bytes.len()), want["length"], "{name}");
            assert_eq!(sha1(&bytes), want["sha1"], "{name}");
        } else if is_ours {
            assert_eq!((bytes.len(), whole), (300, true), "{name}");
        }
        // Rust asks for the part Node cuts out itself; each entry: the address, and the range asked for.
        let asked = std::mem::take(&mut *setup.provider.asked.lock().unwrap());
        for (_, headers) in &asked {
            assert_eq!(headers["user-agent"], PLAYER, "{name}");
            for own in ["cookie", "authorization", "referer", "x-forwarded-for"] {
                assert!(!headers.contains_key(own), "{name}: {own}");
            }
        }
        let asked: Vec<Value> = asked
            .iter()
            .map(|(address, headers)| json!([address, headers.get("range")]))
            .collect();
        let range = request.headers.get(header::RANGE);
        let range = range.and_then(|r| r.to_str().ok());
        let range = range.filter(|r| is_plain_range(r) && request.method == Method::GET);
        let wanted = match case["asks"].as_array() {
            Some(asks) => asks.clone(),
            None => {
                let asks = case["asked"].as_array().unwrap().iter();
                asks.map(|a| json!([a["asked"], range])).collect()
            }
        };
        assert_eq!(asked, wanted, "{name}: what was asked");
        answered += 1;
    }
    assert!(answered > 65, "{answered} answered");
    assert_eq!(left, 7, "left to Node");
}

#[tokio::test]
async fn a_redirected_playlists_entries_are_beside_where_it_came_from() {
    let all = recorded();
    let cases = all["downloads"]["cases"].as_array().unwrap();
    let case = cases.iter().find(|case| case["name"] == "a playlist");
    let setup = set_up(&all, &all["downloads"]["head"]).await;
    let away = [["Location", "http://cdn2.invalid/x/a.m3u8"]];
    *setup.provider.pages.lock().unwrap() = json!({
        "cdn.invalid/hls/a.m3u8": { "status": 302, "headers": away },
        "cdn2.invalid/x/a.m3u8": { "text": "#EXTM3U\n#EXTINF:6,\ns1.ts\n" },
        "cdn2.invalid/x/s1.ts": { "n": 300 },
    });
    let downloads = Downloads {
        upstream: setup.relays.upstream(),
        direct: true,
        alone: false,
    };
    let request = Request::of(case.unwrap());
    let nobody = None::<&crate::provider_side::Side>;
    let (got, _) = ask(&downloads, &request, &setup.facts, nobody).await;
    let (bytes, whole) = read(got.unwrap().response.into_body()).await;
    assert_eq!((bytes.len(), whole), (300, true));
}

/// A server that packs whatever it is asked: without Node there is nobody else to unpack it.
#[tokio::test]
async fn what_a_provider_packs_is_kept_without_node() {
    let all = recorded();
    let cases = all["downloads"]["cases"].as_array().unwrap();
    let setup = set_up(&all, &all["downloads"]["head"]).await;
    let nobody = None::<&crate::provider_side::Side>;
    let find = |name: &str| cases.iter().find(|case| case["name"] == name).unwrap();
    let packed = find("packed by the provider");
    let mut pages = packed["pages"].clone();
    let gzip = [["Content-Encoding", "gzip"]];
    // Two segments, s1.ts and s2.ts; the first is 200,000 zeros.
    let list = "H4sIAAAAAAAC/1N2jQjxNQ7lUgbSnn5uVmY6XMWGeiXFKAJGIAEAgJd/ISoAAAA=";
    let zeros = concat!(
        "H4sIAAAAAAAC/+3BMQEAAADCoPVPbQZ/oAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAAAAAACA1wB7WOBcQA0DAA==",
    );
    pages["cdn.invalid/hls/a.m3u8"] = json!({ "headers": gzip, "b64": list });
    pages["cdn.invalid/hls/s1.ts"] = json!({ "headers": gzip, "b64": zeros });
    pages["cdn.invalid/hls/s2.ts"] = json!({ "n": 200 });
    *setup.provider.pages.lock().unwrap() = pages;
    let mut downloads = Downloads {
        upstream: setup.relays.upstream(),
        direct: true,
        alone: false,
    };
    let playlist = Request::of(find("a playlist"));
    let (got, _) = ask(&downloads, &playlist, &setup.facts, nobody).await;
    assert_eq!(got.err(), Some("encoding"), "Node's, while there is one");

    downloads.alone = true;
    let (got, _) = ask(&downloads, &playlist, &setup.facts, nobody).await;
    let (mut body, mut sizes) = (got.unwrap().response.into_body(), Vec::new());
    while let Some(frame) = body.frame().await {
        sizes.push(frame.unwrap().into_data().unwrap().len());
    }
    assert_eq!(sizes.iter().sum::<usize>(), 200_200);
    assert!(sizes.iter().all(|size| *size <= PIECE), "{sizes:?}");

    // A file goes on as it came, and says so.
    let file = Request::of(packed);
    let (got, _) = ask(&downloads, &file, &setup.facts, nobody).await;
    let response = got.unwrap().response;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    let (bytes, whole) = read(response.into_body()).await;
    assert_eq!((bytes.len(), whole), (26, true));
}

/// A body that is open as long as somebody holds it.
struct Open {
    _held: Arc<()>,
    bytes: Option<Bytes>,
}

impl hyper::body::Body for Open {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        Poll::Ready(self.bytes.take().map(|bytes| Ok(Frame::data(bytes))))
    }
}

/// A portal that allows one connection and always starts at the beginning.
struct OneAtATime {
    open: Arc<()>,
    asked: Mutex<Vec<Value>>,
}

impl Portal for OneAtATime {
    async fn file(&self, asked: &Value) -> Result<Option<Response<Body>>, String> {
        assert_eq!(Arc::strong_count(&self.open), 1, "one is still open");
        self.asked.lock().unwrap().push(asked.clone());
        let film = Open {
            _held: self.open.clone(),
            bytes: Some(Bytes::from_static(b"0123456789")),
        };
        let mut file = Response::new(film.boxed_unsync());
        let headers = file.headers_mut();
        headers.insert(header::CONTENT_LENGTH, 10.into());
        headers.insert(header::ETAG, HeaderValue::from_static("\"abc\""));
        if !asked["range"].is_null() {
            let from_the_start = HeaderValue::from_static("bytes 0-9/10");
            headers.insert(header::CONTENT_RANGE, from_the_start);
            *file.status_mut() = StatusCode::PARTIAL_CONTENT;
        }
        Ok(Some(file))
    }
}

/// A paused download goes on where it was, and the account never has two connections.
#[tokio::test]
async fn a_portals_file_is_resumed_on_one_connection() {
    let all = recorded();
    let setup = set_up(&all, &all["downloads"]["head"]).await;
    let downloads = Downloads {
        upstream: setup.relays.upstream(),
        direct: true,
        alone: false,
    };
    let portal = OneAtATime {
        open: Arc::default(),
        asked: Mutex::default(),
    };
    let film = &all["downloads"]["cases"][0];
    let whole = Request::of(film);
    let (got, _) = ask(&downloads, &whole, &setup.facts, Some(&portal)).await;
    let response = got.unwrap().response;
    // What the browser needs to go on later.
    assert_eq!(response.headers()[header::ETAG], "\"abc\"");
    drop(response);

    let mut rest = Request::of(film);
    rest.headers
        .insert(header::RANGE, "bytes=4-".parse().unwrap());
    rest.headers
        .insert(header::IF_RANGE, "\"abc\"".parse().unwrap());
    let (got, _) = ask(&downloads, &rest, &setup.facts, Some(&portal)).await;
    let response = got.unwrap().response;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 4-9/10");
    assert_eq!(read(response.into_body()).await, (b"456789".to_vec(), true));
    let asked = portal.asked.lock().unwrap();
    let ranges = asked.iter().map(|asked| asked["range"].clone());
    let ranges: Vec<Value> = ranges.collect();
    assert_eq!(ranges, [Value::Null, json!("bytes=4-"), Value::Null]);
    assert_eq!(asked[1]["ifRange"], "\"abc\"");
}
