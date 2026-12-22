//! Replays rust/tests/cases/provider-wire.json: the bytes a stand-in portal sent, and what Node's client
//! made of them.

use super::*;
use crate::provider_pace::Knobs;
use crate::upstream::{Detour, Place};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn recorded() -> Vec<Value> {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("rust/tests/cases/provider-wire.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

type Heard = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;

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
                    let mut lines = text.trim_end().split("\r\n");
                    let line = lines.next().unwrap().to_string();
                    let headers = lines.map(|l| l.split_once(':').unwrap());
                    let headers = headers.map(|(k, v)| (k.to_lowercase(), v.trim().to_string()));
                    let n = {
                        let mut noted = noted.lock().unwrap();
                        noted.push((line, headers.collect()));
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
    let upstream = Upstream::detoured(HashMap::from(names), Limits::PROVIDER, detour);
    HttpWire::new(upstream, Arc::new(Knobs::default), power)
}

/// The request Node's client made, with its own headers but for the one about codings.
fn ask_as(asked: &Value) -> WireAsk {
    let target = asked["line"].as_str().unwrap();
    let target = target.split(' ').nth(1).unwrap();
    let headers = asked["headers"].as_array().unwrap().iter();
    let headers = headers.map(|h| (h[0].as_str().unwrap(), h[1].as_str().unwrap()));
    let headers = headers.filter(|(name, _)| !matches!(*name, "Host" | "Connection"));
    let place = Place {
        host: "portal.invalid".into(),
        port: 8080,
    };
    WireAsk {
        url: format!("http://portal.invalid:8080{target}"),
        headers: headers
            .map(|(name, value)| (name.parse().unwrap(), value.replace(", br", "")))
            .collect(),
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
    assert_eq!(cases.len(), 39);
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
    let got = wire(port, Power::On).send(ask_as(&case["asked"][0])).await;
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
    let asked = case["asked"].as_array().unwrap();
    assert_eq!(heard.len(), asked.len(), "{name}");
    for ((line, mut headers), asked) in heard.into_iter().zip(asked) {
        assert_eq!(asked["line"], line.as_str(), "{name}");
        let want = asked["headers"].as_array().unwrap().iter();
        let want = want.map(|h| (h[0].as_str().unwrap(), h[1].as_str().unwrap()));
        let mut want: Vec<(String, String)> = want
            .filter(|(name, _)| *name != "Connection")
            .map(|(name, value)| (name.to_lowercase(), value.replace(", br", "")))
            .collect();
        want.sort();
        headers.sort();
        assert_eq!(headers, want, "{name}");
    }
}

#[tokio::test]
async fn nothing_leaves_while_it_is_off() {
    assert_eq!(Power::default(), Power::Off);
    let case = recorded().swap_remove(0);
    let (port, heard) = portal(case["sends"].as_array().unwrap().clone()).await;
    let got = wire(port, Power::Off).send(ask_as(&case["asked"][0])).await;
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
    assert_eq!(header_value("caf\u{e9}").unwrap().as_bytes(), b"caf\xe9");
    assert!(header_value("\u{100}").is_none());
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
