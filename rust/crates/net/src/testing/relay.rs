//! The provider of the recorded streams, and what is read of an answer.

use super::names;
use crate::access_log::AccessLog;
use crate::stream_events::StreamEvents;
use crate::stream_relay::{Relays, VIDEO};
use crate::upstream::{Detour, Facts, Upstream};
use http_body_util::BodyExt;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The stand-in provider of gen-stream-relay.ts.
#[derive(Default)]
pub struct Provider {
    pub pages: Mutex<Value>,
    /// Method and address, and the headers.
    pub asked: Mutex<Vec<(String, BTreeMap<String, String>)>>,
    pub open: AtomicUsize,
    pub written: AtomicUsize,
}

impl Provider {
    async fn start() -> (Arc<Provider>, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let provider: Arc<Provider> = Arc::default();
        let served = provider.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let provider = served.clone();
                tokio::spawn(async move {
                    provider.open.fetch_add(1, Ordering::SeqCst);
                    provider.serve(tcp).await;
                    provider.open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        (provider, port)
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
                .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
                .collect();
            let key = format!("{}{target}", headers["host"]);
            let mut page = self.pages.lock().unwrap()[&key].clone();
            if page.is_null() {
                page = serde_json::json!({
                    "status": 404, "headers": [["Content-Type", "text/plain"]], "text": "no such page",
                });
            }
            if let Some(part) = headers.get("range").and_then(|r| page["when"].get(r)) {
                page = part.clone();
            }
            if method == "HEAD" && page["head"].is_object() {
                page = page["head"].clone();
            }
            let asked = format!("{method} {key}");
            self.asked.lock().unwrap().push((asked, headers));
            self.page(&mut tcp, &page, method == "HEAD").await?;
        }
    }

    async fn page(&self, tcp: &mut TcpStream, page: &Value, is_head: bool) -> Option<()> {
        let frame = page["frame"].as_str().unwrap_or("length");
        if frame == "none" {
            return None;
        }
        if let Some(wait) = page["wait"].as_u64() {
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
        let body: Option<Vec<u8>> = match (page["text"].as_str(), page["b64"].as_str()) {
            (Some(text), _) => Some(text.into()),
            (_, Some(packed)) => Some(crate::crypto::base64_decode(packed)?),
            _ => None,
        };
        let length = match &body {
            Some(body) => body.len(),
            None => page["n"].as_u64().unwrap_or(0) as usize,
        };
        let status = page["status"].as_u64().unwrap_or(200);
        let mut head = format!("HTTP/1.1 {status} Recorded\r\n");
        for header in page["headers"].as_array().into_iter().flatten() {
            let (name, value) = (header[0].as_str()?, header[1].as_str()?);
            head += &format!("{name}: {value}\r\n");
        }
        let more = if frame == "cut" { 100 } else { 0 };
        head += &match frame {
            "length" | "cut" => format!("Content-Length: {}\r\n", length + more),
            "close" => "Connection: close\r\n".into(),
            _ => "Transfer-Encoding: chunked\r\n".into(),
        };
        head += "\r\n";
        tcp.write_all(head.as_bytes()).await.ok()?;
        if is_head {
            return (frame != "close").then_some(());
        }
        let is_chunked = matches!(frame, "chunked" | "cut chunk");
        for from in (0..length).step_by(16384) {
            let to = (from + 16384).min(length);
            // The pattern is made as it is sent: a film is larger than this test's memory.
            let part: Vec<u8> = match &body {
                Some(body) => body[from..to].to_vec(),
                None => (from..to).map(|i| (i % 251) as u8).collect(),
            };
            if is_chunked {
                let size = format!("{:x}\r\n", part.len());
                tcp.write_all(size.as_bytes()).await.ok()?;
            }
            tcp.write_all(&part).await.ok()?;
            self.written.fetch_add(part.len(), Ordering::SeqCst);
            // A server that sends slowly: a while before the last part.
            if let Some(pause) = page["pause"].as_u64()
                && to < length
                && to + 16384 >= length
            {
                tokio::time::sleep(Duration::from_millis(pause)).await;
            }
            if is_chunked {
                tcp.write_all(b"\r\n").await.ok()?;
            }
        }
        if frame == "chunked" {
            tcp.write_all(b"0\r\n\r\n").await.ok()?;
        }
        matches!(frame, "length" | "chunked").then_some(())
    }
}

pub fn sha1(bytes: &[u8]) -> String {
    let hash = Sha1::digest(bytes);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn words(value: &Value) -> BTreeMap<String, String> {
    serde_json::from_value(value.clone()).unwrap()
}

/// The log, without what differs between runs and the reasons in Node's words.
pub fn log_of(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            let line = match (line.find('?'), line.find(" -->")) {
                (Some(from), Some(to)) if from < to => {
                    format!("{}{}", &line[..from], &line[to..])
                }
                _ => line.clone(),
            };
            match (line.find(" failed"), line.find(" (")) {
                (Some(at), _) => line[..at].to_string(),
                (None, Some(at)) if line.ends_with(" ms)") => format!("{} (N ms)", &line[..at]),
                _ => line,
            }
        })
        .collect()
}

pub async fn lines_of(log: &AccessLog) -> Vec<String> {
    let mut body = log.follow();
    let mut text = Vec::new();
    while let Ok(Some(Ok(frame))) =
        tokio::time::timeout(Duration::from_millis(5), body.frame()).await
    {
        text.extend_from_slice(&frame.into_data().unwrap());
    }
    let text = String::from_utf8(text).unwrap();
    text.lines().map(String::from).collect()
}

pub struct Setup {
    pub relays: Relays,
    pub provider: Arc<Provider>,
    pub facts: Facts,
    pub home_network: bool,
    pub direct_links: bool,
}

pub async fn set_up(all: &Value, head: &Value) -> Setup {
    let (provider, port) = Provider::start().await;
    let dead = all["dead"].as_array().unwrap().iter();
    let detour = Detour {
        port,
        dead: dead.map(|a| a.as_str().unwrap().parse().unwrap()).collect(),
        connected: Arc::default(),
    };
    let mut relays = Relays::with(Upstream::detoured(names(all), VIDEO, detour), true, true);
    relays.pace = Duration::from_micros(10);
    Setup {
        relays,
        provider,
        facts: Facts::from_json(&head["facts"]).unwrap(),
        home_network: head["home"].as_bool().unwrap(),
        direct_links: head["direct"].as_bool().unwrap(),
    }
}

/// What Node is told, one message at a time.
pub fn follow_events(
    events: &Arc<StreamEvents>,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::mpsc::UnboundedReceiver<Value>,
) {
    let (sender, told) = tokio::sync::mpsc::unbounded_channel();
    let teller = tokio::spawn(crate::stream_events::tell_node(
        events.clone(),
        move |message| {
            let _ = sender.send(message);
            async { Ok(()) }
        },
    ));
    (teller, told)
}
