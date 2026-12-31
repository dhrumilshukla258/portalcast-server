//! Replays rust/tests/cases/provider-wire.json: the bytes a stand-in portal sent, and what Node's client
//! made of them.

use super::*;
use crate::provider_pace::Knobs;
use crate::upstream::{Detour, Limits, Place, Upstream};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn recorded() -> Vec<Value> {
    let file = portalcast_base::testing::cases().join("provider-wire.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// The heads of the requests, as they came in.
type Heard = Arc<Mutex<Vec<String>>>;

/// A server that answers each request with the next of `sends`, the last one again and again.
async fn portal(sends: Vec<Value>) -> (u16, Heard) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Heard::default();
    let noted = heard.clone();
    let sends = Arc::new(sends);
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let (noted, sends) = (noted.clone(), sends.clone());
            tokio::spawn(async move {
                let mut got = Vec::new();
                while let Ok(1..) = tcp.read_buf(&mut got).await {
                    if !got.ends_with(b"\r\n\r\n") {
                        continue;
                    }
                    let text = String::from_utf8(std::mem::take(&mut got)).unwrap();
                    let n = {
                        let mut noted = noted.lock().unwrap();
                        noted.push(text);
                        noted.len() - 1
                    };
                    for piece in sends[n.min(sends.len() - 1)].as_array().unwrap() {
                        let wait = piece["wait"].as_u64().unwrap_or(0);
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        let bytes = piece["b64"].as_str().unwrap();
                        let bytes = crate::crypto::base64_decode(bytes).unwrap();
                        let _ = tcp.write_all(&bytes).await;
                        let _ = tcp.flush().await;
                        match piece["then"].as_str() {
                            Some("end" | "reset") => return,
                            Some(_) => tokio::time::sleep(Duration::from_secs(60)).await,
                            None => {}
                        }
                    }
                }
            });
        }
    });
    (port, heard)
}

fn wire(port: u16, power: Power) -> HttpWire {
    let names = ["portal.invalid", "sub.portal.invalid", "other.invalid"];
    let names = names.map(|n| (n.to_string(), vec!["127.0.0.1".parse().unwrap()]));
    let detour = Detour {
        port,
        dead: Vec::new(),
        connected: Arc::default(),
    };
    // Only its names are used: the connections are provider_http.rs's.
    let names = Upstream::detoured(HashMap::from(names), Limits::IMAGES, detour);
    let mut client = Client::new(names.resolver.clone());
    client.detour = Some(port);
    HttpWire::new(client, Arc::new(Knobs::default), power)
}

/// The head Node's client sent.
fn head_in(asked: &Value) -> String {
    let headers = asked["headers"].as_array().unwrap().iter();
    let headers =
        headers.map(|h| format!("{}: {}\r\n", h[0].as_str().unwrap(), h[1].as_str().unwrap()));
    let line = asked["line"].as_str().unwrap();
    format!("{line}\r\n{}\r\n", headers.collect::<String>())
}

/// The request Node's client made. Its headers are those stalker.ts gives, which provider_stalker.rs
/// makes itself (its tests compare them): here they only have to arrive as they are.
fn ask_as(asked: &Value) -> WireAsk {
    let target = asked["line"].as_str().unwrap();
    let target = target.split(' ').nth(1).unwrap();
    let headers = asked["headers"].as_array().unwrap().iter();
    let headers = headers.map(|h| {
        let name: &'static str = h[0].as_str().unwrap().to_string().leak();
        let value = if name == "Host" {
            ""
        } else {
            h[1].as_str().unwrap()
        };
        (name, value.to_string())
    });
    let place = Place {
        host: "portal.invalid".into(),
        port: 8080,
    };
    WireAsk {
        url: format!("http://portal.invalid:8080{target}"),
        headers: headers.collect(),
        timeout_ms: 1000,
        facts: Arc::new(Facts {
            base: "http://portal.invalid:8080".into(),
            provider: Some(place),
            direct: true,
            ..Facts::default()
        }),
    }
}

#[tokio::test]
async fn answers_are_read_as_nodes_client_reads_them() {
    let cases = recorded();
    assert_eq!(cases.len(), 40);
    let mut checks = tokio::task::JoinSet::new();
    for case in cases {
        checks.spawn(check(case));
    }
    // Every case that differs, not the first alone.
    let mut differ = Vec::new();
    while let Some(done) = checks.join_next().await {
        if let Err(error) = done {
            differ.push(error.to_string());
        }
    }
    assert!(
        differ.is_empty(),
        "{} differ:\n{}",
        differ.len(),
        differ.join("\n")
    );
}

async fn check(case: Value) {
    let name = case["name"].as_str().unwrap();
    let (port, heard) = portal(case["sends"].as_array().unwrap().clone()).await;
    let got = wire(port, Power::ON).send(ask_as(&case["asked"][0])).await;
    let want = &case["got"];
    match got {
        // Node's client makes an error of 429; the retries need it as an answer.
        Ok(reply) if reply.status == 429 => {
            assert_eq!(want["status"], 429, "{name}");
            assert_eq!(reply.retry_after.as_deref(), want["retry_after"].as_str());
            assert_eq!(case["retried"], true, "{name}");
        }
        Ok(reply) => {
            assert_eq!(want["status"], reply.status, "{name}");
            assert_eq!(want["data"].as_str(), Some(&*reply.data), "{name}");
        }
        // Not told from a connection that was closed there: not tried again.
        Err(broken) if name == "reset in the body" => assert_eq!(broken, CUT.in_answer(200)),
        Err(broken) if name == "br" => assert_eq!(broken, PACKED_AS_BR.in_answer(200)),
        // Node says of this one that the provider was not reached; it was, and is not asked again either.
        Err(broken) if name == "cut in a packed body" => assert_eq!(broken, CUT.in_answer(200)),
        // Node passes the piece on as a text.
        Err(broken) if name == "gzip cut short inside" => assert_eq!(broken, CUT.in_answer(200)),
        Err(broken) => {
            assert_eq!(want["code"], broken.code, "{name}");
            assert_eq!(
                want["status"].as_u64(),
                broken.status.map(u64::from),
                "{name}"
            );
            assert_eq!(want["down"], broken.is_down, "{name}");
            assert_eq!(case["retried"], broken.is_retried, "{name}");
        }
    }
    let heard = heard.lock().unwrap().clone();
    if name == "sent on without end" {
        assert_eq!(heard.len(), 22);
        return;
    }
    // Byte for byte.
    let asked = case["asked"].as_array().unwrap().iter();
    assert_eq!(heard, asked.map(head_in).collect::<Vec<_>>(), "{name}");
}

/// Too much is an error, packed or not, and never the beginning of it.
#[test]
fn what_is_too_long_is_no_answer() {
    let packed = |length: usize| {
        let mut pack = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut pack, &vec![b'x'; length]).unwrap();
        pack.finish().unwrap()
    };
    let (whole, is_ended) = unpacked(packed(1000), "gzip", 1000).unwrap();
    assert_eq!((whole.len(), is_ended), (1000, true));
    let got = unpacked(packed(1001), "gzip", 1000);
    assert_eq!(got.unwrap_err().code, "ERR_TOO_LARGE");
}

/// What Node's zlib, asked as axios asks it, makes of gzip and zlib that are not quite right; but JSON that stops in
/// the middle is an error here.
#[tokio::test]
async fn packed_json_cut_short_is_no_answer_and_sloppy_packing_is_one() {
    const LIST: &str = r#"{"js":[{"id":"1"},{"id":"2"}]}"#;
    let gzip = |text: &str| {
        let mut pack = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut pack, text.as_bytes()).unwrap();
        pack.finish().unwrap()
    };
    let zlib = |text: &str| {
        let mut pack = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut pack, text.as_bytes()).unwrap();
        pack.finish().unwrap()
    };
    let read_as = |status: u16, coding: &'static str, body: Vec<u8>| {
        let mut headers = HeaderMap::new();
        let coding = header::HeaderValue::from_static(coding);
        headers.insert(header::CONTENT_ENCODING, coding);
        read(Answer {
            status,
            headers,
            body,
        })
    };
    let (g, z) = (gzip(LIST), zlib(LIST));
    let without = |packed: &[u8], n: usize| packed[..packed.len() - n].to_vec();
    let and = |packed: &[u8], more: &[u8]| [packed, more].concat();
    for (what, coding, body) in [
        ("without its sums", "gzip", without(&g, 8)),
        ("with half of them", "gzip", without(&g, 4)),
        ("zeros after it", "gzip", and(&g, &[0; 10])),
        ("a zero, then anything", "gzip", and(&g, b"\0rest")),
        ("another begun", "gzip", and(&g, &[0x1f, 0x8b])),
        ("zlib without its sum", "deflate", without(&z, 4)),
        ("zlib, then anything", "deflate", and(&z, b"rest")),
    ] {
        let reply = read_as(200, coding, body).await;
        let reply = reply.unwrap_or_else(|broken| panic!("{what}: {broken:?}"));
        assert_eq!(&*reply.data, LIST, "{what}");
    }
    for (what, coding, body) in [
        ("its last bytes", "gzip", without(&g, 12)),
        ("the middle", "gzip", g[..g.len() / 2].to_vec()),
        ("the head alone", "gzip", g[..10].to_vec()),
        ("less than the head", "gzip", g[..5].to_vec()),
        (
            "a mark before it",
            "gzip",
            without(&gzip(&format!("\u{feff}{LIST}")), 12),
        ),
        ("the second of two", "gzip", and(&g, &g[..20])),
        ("zlib", "deflate", without(&z, 8)),
    ] {
        let got = read_as(200, coding, body).await;
        assert_eq!(got.err(), Some(CUT.in_answer(200)), "{what}");
    }
    let mut damaged = g.clone();
    let sum = g.len() - 8;
    damaged[sum] ^= 1;
    for body in [damaged, and(&g, b"rest")] {
        let got = read_as(200, "gzip", body).await;
        assert_eq!(got.err().unwrap().code, "Z_DATA_ERROR");
    }
    // A refusal is one without its end too, and a status says enough.
    let refusal = gzip("Authorization failed.");
    let reply = read_as(200, "gzip", without(&refusal, 8)).await.ok();
    assert_eq!(&*reply.unwrap().data, "\"Authorization failed.\"");
    let reply = read_as(403, "gzip", without(&g, 12)).await.ok();
    assert_eq!(reply.unwrap().status, 403);
}

/// With an outbound proxy or own certificates the provider would see another address from here.
#[tokio::test]
async fn an_install_with_a_proxy_is_not_asked_for_from_here() {
    let case = recorded().swap_remove(0);
    let (port, heard) = portal(case["sends"].as_array().unwrap().clone()).await;
    let mut ask = ask_as(&case["asked"][0]);
    let mut facts = (*ask.facts).clone();
    facts.direct = false;
    ask.facts = Arc::new(facts);
    let got = wire(port, Power::ON).send(ask).await;
    assert_eq!(got.err().unwrap().code, "ERR_SWITCHED_OFF");
    assert!(heard.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nothing_leaves_while_it_is_off() {
    assert!(!Power::default().is_on());
    let case = recorded().swap_remove(0);
    let (port, heard) = portal(case["sends"].as_array().unwrap().clone()).await;
    let got = wire(port, Power::default())
        .send(ask_as(&case["asked"][0]))
        .await;
    assert_eq!(got.err().unwrap().code, "ERR_SWITCHED_OFF");
    assert!(heard.lock().unwrap().is_empty());
}

#[test]
fn queries_are_written_as_axios_writes_them() {
    let params = [
        ("cmd", Param::from("a b?x=1&y=é,$:~'()*!+/")),
        ("none", Param::Undefined),
        ("nil", Param::Null),
        ("metrics[mac]", Param::from("")),
    ];
    let want = "cmd=a+b%3Fx%3D1%26y%3D%C3%A9,$:~'()*!%2B%2F&metrics%5Bmac%5D=";
    assert_eq!(query(&params), want);
}

#[test]
fn header_values_are_cleaned_as_axios_cleans_them() {
    for (value, want) in [
        ("Bearer ", "Bearer"),
        ("\t SN 7\u{7f} \n", "SN 7"),
        ("a\tb\u{1}c", "a\tbc"),
        ("", ""),
    ] {
        assert_eq!(header_text(value), want);
    }
    let url = Url::parse("http://a.invalid:81/x").unwrap();
    let head = head_of(
        "/x?a='b'",
        &url,
        &[("SN", "caf\u{e9}".into()), ("Host", String::new())],
    );
    let want = b"GET /x?a='b' HTTP/1.1\r\nSN: caf\xe9\r\nHost: a.invalid:81\r\n\r\n";
    assert_eq!(head.unwrap(), want);
    assert!(head_of("/", &url, &[("SN", "\u{100}".into())]).is_none());
}

#[test]
fn the_session_stays_behind_at_another_host() {
    let leaves =
        |from: &str, to: &str| leaves(&Url::parse(from).unwrap(), &Url::parse(to).unwrap());
    assert!(!leaves("http://a.invalid/x", "http://a.invalid/y"));
    assert!(!leaves("http://a.invalid/x", "https://a.invalid/y"));
    assert!(!leaves("http://a.invalid/x", "http://b.a.invalid/y"));
    assert!(leaves("http://a.invalid/x", "http://ba.invalid/y"));
    assert!(leaves("http://a.invalid/x", "http://a.invalid:81/y"));
    assert!(leaves("https://a.invalid/x", "http://a.invalid/y"));
}

/// What a server sends, one piece after the other.
fn piece(text: &str) -> Value {
    serde_json::json!({ "b64": crate::crypto::base64(text.as_bytes()) })
}

/// A file comes in pieces, at the end of a redirect; one that falls silent in the middle ends as an error.
#[tokio::test]
async fn a_file_is_read_as_it_comes() {
    let moved = "HTTP/1.1 302 Found\r\nLocation: /list\r\nContent-Length: 0\r\n\r\n";
    let head = "HTTP/1.1 200 OK\r\nContent-Encoding: GZIP\r\nContent-Length: 11\r\n\r\nhello";
    let (mut rest, mut silent) = (piece(" world"), piece(head));
    rest["wait"] = 50.into();
    silent["then"] = "nothing".into();
    let sends = vec![
        Value::from(vec![piece(moved)]),
        Value::from(vec![piece(head), rest]),
        Value::from(vec![silent]),
    ];
    let (port, heard) = portal(sends).await;
    let asked = serde_json::json!({
        "line": "GET /get?u=ann HTTP/1.1", "headers": [["Accept", "*/*"], ["Host", ""]],
    });
    let mut ask = ask_as(&asked);
    ask.timeout_ms = 300;
    let on = wire(port, Power::ON);
    let mut file = on.open(ask.clone()).await.ok().unwrap();
    assert_eq!((file.status, &*file.coding), (200, "gzip"));
    let mut text = Vec::new();
    while let Some(piece) = file.pieces.recv().await {
        text.push(String::from_utf8(piece.unwrap().to_vec()).unwrap());
    }
    assert_eq!(text, ["hello", " world"]);
    let targets = heard.lock().unwrap().clone();
    let targets: Vec<_> = targets
        .iter()
        .map(|head| head.lines().next().unwrap())
        .collect();
    assert_eq!(targets, ["GET /get?u=ann HTTP/1.1", "GET /list HTTP/1.1"]);

    let mut file = on.open(ask.clone()).await.ok().unwrap();
    assert_eq!(file.pieces.recv().await.unwrap().unwrap(), "hello");
    let end = file.pieces.recv().await.unwrap().unwrap_err();
    assert_eq!((end.code, end.status), ("ERR_BAD_RESPONSE", Some(200)));
    assert!(file.pieces.recv().await.is_none());

    // Off, nothing is asked.
    let off = wire(port, Power::default()).open(ask).await;
    assert_eq!(off.err().unwrap().code, "ERR_SWITCHED_OFF");
    assert_eq!(heard.lock().unwrap().len(), 3);
}
