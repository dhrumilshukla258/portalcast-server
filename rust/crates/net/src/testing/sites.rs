//! One stand-in for the sites that are asked, the provider and Jellyfin.

use crate::upstream::{Detour, Facts, Limits, Place, Upstream};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const JELLYFIN: &str = "jellyfin.invalid:8096";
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

/// What a page or a file of the recording holds.
pub fn bytes_of(page: &Value) -> Vec<u8> {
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
pub struct Stub {
    pub pages: Mutex<Value>,
    pub asked: Mutex<Vec<Value>>,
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
pub fn detoured(port: u16, limits: Limits) -> Arc<Upstream> {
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

pub fn facts() -> Facts {
    Facts {
        base: "http://provider.invalid:80".into(),
        provider: Some(Place {
            host: "provider.invalid".into(),
            port: 80,
        }),
        direct: true,
        ..Facts::default()
    }
}
