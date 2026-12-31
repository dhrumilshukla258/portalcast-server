//! live_portal.rs against what Node answers (rust/tests/cases/live-portal.json), and what is its own.

use super::*;
use crate::access_log::AccessLog;
use crate::stream_events::StreamEvents;
use crate::stream_tokens::{Found, Part};
use hyper::header::HeaderName;
use portalcast_base::testing::side_by_side;
use portalcast_net::testing::{Setup, follow_events, lines_of, log_of, set_up, sha1, words};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::sync::atomic::Ordering;

static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\?t=|/player/)([0-9a-f]{32})").unwrap());

fn recorded() -> Value {
    let file = portalcast_base::testing::cases().join("live-portal.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// Node, whose portal gives these links.
#[derive(Clone, Default)]
struct Node(Arc<Portals>);

#[derive(Default)]
struct Portals {
    /// For each command, one after the other; the last one again and again.
    links: Mutex<Value>,
    slow: Duration,
    /// What Node says instead.
    says: Mutex<Option<&'static str>>,
    /// What was asked for, and the channels told.
    linked: Mutex<Vec<Value>>,
    active: Mutex<Vec<String>>,
}

impl PortalCalls for Node {
    async fn ask_node(
        &self,
        path: &'static str,
        message: Value,
        _: Duration,
    ) -> Result<Value, String> {
        let me = &self.0;
        if path == "/__front/active-channel" {
            let id = message["id"].as_str().unwrap().to_string();
            locked(&me.active).push(id);
            tokio::time::sleep(me.slow).await;
            return Ok(json!({ "ok": true }));
        }
        assert_eq!(path, "/__front/channel-link");
        locked(&me.linked).push(message.clone());
        tokio::time::sleep(me.slow).await;
        if let Some(error) = *locked(&me.says) {
            return Err(error.into());
        }
        let mut links = locked(&me.links);
        let waiting = links[message["cmd"].as_str().unwrap()].as_array_mut();
        let waiting = waiting.ok_or("400 Bad Request")?;
        let url = if waiting.len() > 1 {
            waiting.remove(0)
        } else {
            waiting[0].clone()
        };
        Ok(json!({ "url": url }))
    }
}

fn node(links: Value, slow: u64) -> Node {
    Node(Arc::new(Portals {
        links: Mutex::new(links),
        slow: Duration::from_millis(slow),
        ..Portals::default()
    }))
}

/// The scenario's own tokens, as Node hands them over, by name.
fn made(head: &Value, tokens: &StreamTokens) -> HashMap<String, String> {
    let mut ids = HashMap::new();
    for (at, (name, about)) in head["tokens"].as_object().unwrap().iter().enumerate() {
        let id = format!("{:032x}", at + 1);
        let mut entry = head["meta"].clone();
        let resource = about["resource"].as_str().or(head["cmd"].as_str());
        let user = about["user"].as_str().or(head["user"].as_str());
        let seen = if about["how"] == "ended" { 0 } else { now_ms() };
        entry["id"] = id.clone().into();
        entry["resource"] = resource.unwrap().into();
        entry["userLabel"] = user.unwrap().into();
        entry["createdAt"] = seen.into();
        entry["lastSeen"] = seen.into();
        if about["how"] == "foreign" {
            entry["firstIp"] = "203.0.113.77".into();
        }
        let given = json!({ "tokens": [entry], "seen": {} });
        assert_eq!(tokens.put(&given).unwrap()["refused"], json!([]));
        ids.insert(name.clone(), id);
    }
    ids
}

/// The text with its links numbered, and what the new ones stand for.
fn numbered(
    text: &str,
    links: &mut Vec<String>,
    tokens: &StreamTokens,
    ip: &str,
) -> (String, Vec<Value>) {
    let mut new = Vec::new();
    let text = LINK.replace_all(text, |found: &regex::Captures<'_>| {
        let id = &found[2];
        let known = links.iter().position(|l| l == id);
        let at = known.unwrap_or_else(|| {
            let token = Token::parse(id).unwrap();
            let Found::Entry(entry) = tokens.resolve(&token, ip, now_ms()) else {
                panic!("a link to nothing");
            };
            new.push(json!({
                "resource": &*entry.resource, "userLabel": &*entry.user,
                "label": entry.meta.label.as_deref(), "itemId": entry.meta.item_id.as_deref(),
                "part": entry.own.part.map(Part::as_str), "brief": entry.own.brief,
                "variant": entry.own.variant.as_deref(),
                "stable": entry.stable, "network": entry.own.network.as_deref(),
            }));
            links.push(id.to_string());
            links.len() - 1
        });
        format!("{}LINK{at}", &found[1])
    });
    (text.into_owned(), new)
}

/// The same as Node wrote it: what is not there is null, or false.
fn wanted_link(link: &Value) -> Value {
    let mut link = link.clone();
    for name in ["part", "network", "variant"] {
        let value = link[name].take();
        link[name] = value;
    }
    for name in ["brief", "stable"] {
        link[name] = (link[name] == true).into();
    }
    link
}

/// What one viewer asks with, but for the address.
struct Viewer {
    setup: Setup,
    relays: Arc<Relays>,
    portal: Portal,
    segments: Arc<Segments>,
    tokens: StreamTokens,
    events: Arc<StreamEvents>,
    access_log: Arc<AccessLog>,
    method: Method,
    headers: HeaderMap,
    ip: String,
}

impl Viewer {
    async fn new(all: &Value, head: &Value, fresh: Duration) -> Viewer {
        let mut setup = set_up(all, head).await;
        // The setup's own is not used again.
        let unused = Relays::new(Arc::default(), true);
        let relays = Arc::new(std::mem::replace(&mut setup.relays, unused));
        Viewer {
            setup,
            relays,
            portal: Portal {
                fresh,
                pause: Duration::ZERO,
                ..Portal::default()
            },
            segments: Arc::default(),
            tokens: StreamTokens::default(),
            events: Arc::default(),
            access_log: Arc::default(),
            method: Method::GET,
            headers: HeaderMap::new(),
            ip: "127.0.0.1".into(),
        }
    }

    async fn ask(&self, node: &Node, url: &str) -> Result<Answered, &'static str> {
        let (path, query) = match url.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (url, None),
        };
        let ctx = Ctx {
            request: api::Asked {
                method: &self.method,
                headers: &self.headers,
                secure: false,
            },
            path,
            query,
            ip: &self.ip,
            agent: None,
            stamp: None,
            facts: &self.setup.facts,
            direct_links: false,
            home_network: true,
            retries: 3,
            timeout: Duration::from_secs(5),
            tokens: &self.tokens,
            events: &self.events,
            access_log: &self.access_log,
        };
        let (relays, segments) = (&self.relays, &self.segments);
        self.portal
            .answer(relays, &ctx, false, segments, node)
            .await
    }

    /// A new viewer's link to the channel.
    fn link(&self, cmd: &str) -> String {
        let (meta, own) = (Arc::default(), Own::default());
        let token = self.tokens.mint(cmd, "v", None, &meta, own, now_ms());
        format!("/live.m3u8?t={}", token.hex())
    }

    fn pages(&self, pages: Value) {
        *self.setup.provider.pages.lock().unwrap() = pages;
    }

    /// What the CDN was asked for since the last call, in order of the alphabet.
    fn asked(&self) -> Vec<String> {
        let asked = std::mem::take(&mut *self.setup.provider.asked.lock().unwrap());
        let mut asked: Vec<String> = asked.into_iter().map(|(asked, _)| asked).collect();
        asked.sort();
        asked
    }
}

async fn text_of(answered: Result<Answered, &'static str>) -> (u16, String) {
    let response = answered
        .unwrap_or_else(|why| panic!("left to Node: {why}"))
        .response;
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The links in a playlist, as they are asked for.
fn links_in(text: &str) -> Vec<String> {
    let lines = text.lines().filter(|line| line.starts_with('/'));
    lines.map(String::from).collect()
}

async fn until(what: &str, is_so: impl Fn() -> bool) {
    assert!(is_soon(is_so).await, "never: {what}");
}

/// What is asked in turn of one channel, and what differs from what was recorded.
struct Replay<'a> {
    all: &'a Value,
    viewer: Viewer,
    node: Node,
    ids: HashMap<String, String>,
    links: Vec<String>,
    pages: Value,
    wrong: Vec<String>,
}

impl Replay<'_> {
    fn same<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        &mut self,
        what: &str,
        got: A,
        want: B,
    ) {
        if got != want {
            let line = format!("{what}\n     got {got:?}\n    want {want:?}");
            self.wrong.push(line);
        }
    }

    /// The step's request, with this run's links.
    fn prepare(&mut self, step: &Value) -> String {
        for (key, page) in step["pages"].as_object().into_iter().flatten() {
            self.pages[key] = page.clone();
        }
        let (viewer, node) = (&mut self.viewer, &self.node.0);
        viewer.pages(self.pages.clone());
        viewer.asked();
        *locked(&node.links) = step["next"].clone();
        locked(&node.linked).clear();
        locked(&node.active).clear();
        viewer.access_log = Arc::default();
        viewer.method = step["method"].as_str().unwrap_or("GET").parse().unwrap();
        viewer.ip = step["ip"].as_str().unwrap_or("127.0.0.1").into();
        viewer.headers = HeaderMap::new();
        for (key, value) in step["headers"].as_object().into_iter().flatten() {
            let key = HeaderName::from_bytes(key.as_bytes()).unwrap();
            let value = value.as_str().unwrap().parse().unwrap();
            viewer.headers.insert(key, value);
        }
        let mut url = step["url"].as_str().unwrap().to_string();
        for (name, id) in &self.ids {
            url = url.replace(&format!("{{{name}}}"), id);
        }
        // The longest numbers first: LINK1 is the start of LINK13.
        for (at, link) in self.links.iter().enumerate().rev() {
            url = url.replace(&format!("LINK{at}"), link);
        }
        url
    }

    /// The text with its links numbered; the new ones are compared.
    fn text(&mut self, text: &str, step: &Value) -> String {
        let (tokens, ip) = (&self.viewer.tokens, &self.viewer.ip);
        let (text, new) = numbered(text, &mut self.links, tokens, ip);
        let made = step["made"].as_array().into_iter().flatten();
        let mut made: Vec<Value> = made.map(wanted_link).collect();
        if let (Some(track), Some(first)) = (step["rust"]["nested"].as_str(), made.first_mut()) {
            first["resource"] = CMD.into();
            first["variant"] = track.into();
            first["part"] = Value::Null;
            first["brief"] = false.into();
        }
        if !(new.is_empty() && text.is_empty()) {
            self.same("links", new, made);
        }
        text
    }

    async fn answer(&mut self, step: &Value, got: Answered) {
        let (want, rust) = (&step["answer"], &step["rust"]);
        let is_other = rust["status"].is_u64();
        let status = u64::from(got.response.status().as_u16());
        let wanted = if is_other { rust } else { want };
        self.same("status", status, wanted["status"].as_u64().unwrap());
        let headers = got.response.headers().iter();
        let mut headers: BTreeMap<String, String> = headers
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
            .collect();
        let location = headers.get("location").cloned();
        if let Some(to) = &location {
            let to = self.text(to, step);
            headers.insert("location".into(), to);
        }
        let mut wanted = words(&want["headers"]);
        wanted.remove("server"); // the CDN's (stream_relay.rs KEPT)
        if status == 502 && self.viewer.headers.contains_key(header::RANGE) {
            wanted.insert("cache-control".into(), "no-store".into());
        }
        if rust["nested"].is_string() {
            // Its links are longer.
            headers.remove("content-length");
            wanted.remove("content-length");
        }
        if !is_other {
            self.same("headers", headers, wanted);
        }
        let event = got.event.map(|e| {
            let path = e.path.map(|p| {
                let ids = self.ids.values().chain(&self.links);
                ids.fold(p, |path, id| path.replace(&**id, "TOKEN"))
            });
            json!([{ "kind": e.kind, "path": path, "detail": e.detail }])
        });
        self.same("events", event.unwrap_or_default(), step["events"].clone());

        let (mut bytes, mut whole) = (Vec::new(), true);
        let mut body = got.response.into_body();
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                whole = false;
                break;
            };
            bytes.extend_from_slice(&frame.into_data().unwrap());
        }
        drop(body);
        // hyper sends no body for HEAD.
        if self.viewer.method == Method::HEAD {
            bytes.clear();
        }
        self.same("whole", whole, want["whole"].as_bool().unwrap());
        if is_other {
            let text = String::from_utf8(bytes).unwrap();
            self.same("text", text.as_str(), rust["text"].as_str().unwrap());
        } else if let Some(text) = want["text"].as_str() {
            let got = String::from_utf8(bytes).unwrap();
            let got = match location {
                Some(_) => got,
                None => self.text(&got, step),
            };
            let mut text = text.to_string();
            if rust["nested"].is_string() {
                let own = "/live.m3u8?t=LINK0&play=1&proxy=1";
                text = text.replace("/api/proxy?t=LINK0", own);
            }
            self.same("text", got, text);
        } else {
            let length = want["length"].as_u64().unwrap();
            self.same("length", bytes.len() as u64, length);
            self.same(
                "bytes",
                sha1(&bytes).as_str(),
                want["sha1"].as_str().unwrap(),
            );
        }
    }

    /// What the CDN and the portal were asked for, and Node was told.
    async fn asks(&mut self, step: &Value) {
        let rust = &step["rust"];
        let of_node = step["asked"].as_array().unwrap();
        let mut wanted: Vec<(String, Option<BTreeMap<String, String>>)> = of_node
            .iter()
            .map(|a| {
                let sent = a["headers"].as_u64().unwrap() as usize;
                let asked = a["asked"].as_str().unwrap().to_string();
                (asked, Some(words(&self.all["sent"][sent])))
            })
            .collect();
        let is_other = rust["asked"].is_array();
        if let Some(asked) = rust["asked"].as_array() {
            wanted = asked
                .iter()
                .map(|a| (a.as_str().unwrap().to_string(), None))
                .collect();
            wanted.sort();
            assert!(wanted.len() <= of_node.len(), "more than Node");
        }
        // The next segment is read ahead, so it may be on its way still.
        let provider = self.viewer.setup.provider.clone();
        let count = || provider.asked.lock().unwrap().len();
        is_soon(|| count() >= wanted.len()).await;
        tokio::time::sleep(Duration::from_millis(3)).await;
        let asked = std::mem::take(&mut *provider.asked.lock().unwrap());
        let mut asked: Vec<(String, Option<BTreeMap<String, String>>)> = asked
            .into_iter()
            .map(|(asked, mut headers)| {
                headers.remove("host");
                headers.remove("connection");
                // The codings are this side's own.
                let coding = headers.remove("accept-encoding");
                self.same("a coding", coding.is_some(), true);
                (asked, (!is_other).then_some(headers))
            })
            .collect();
        asked.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, headers) in &mut wanted {
            if let Some(headers) = headers {
                headers.remove("accept-encoding");
            }
        }
        // upstream.rs: a kept connection that ends without an answer had been closed at the other
        // end, and the request goes to a new one, once. A body cut in the middle is not that.
        for (key, page) in self.pages.as_object().unwrap() {
            let ask = format!("GET {key}");
            let is_ask = |(asked, _): &(String, _)| *asked == ask;
            let (got, want) = (
                asked.iter().filter(|a| is_ask(a)).count(),
                wanted.iter().filter(|a| is_ask(a)).count(),
            );
            if page["frame"] == "none" && got == want + 1 {
                let first = asked.iter().position(is_ask).unwrap();
                asked.remove(first);
            }
        }
        self.same("asked", asked, wanted);

        let linked = std::mem::take(&mut *locked(&self.node.0.linked));
        if let Some(count) = rust["linked"].as_u64() {
            self.same("links made", linked.len() as u64, count);
        } else {
            let linked: Vec<Value> = linked
                .into_iter()
                .map(|mut asked| {
                    for time in ["start", "end"] {
                        if let Some(at) = asked.get(time).and_then(Value::as_u64) {
                            asked[time] = at.to_string().into();
                        }
                    }
                    asked
                })
                .collect();
            self.same("links made", Value::Array(linked), step["linked"].clone());
        }
        let active = || json!(*locked(&self.node.0.active));
        is_soon(|| active() == step["active"]).await;
        let active = active();
        self.same("the channel told", active, step["active"].clone());
    }

    async fn log(&mut self, step: &Value) {
        let lines = lines_of(&self.viewer.access_log).await;
        let is_secret = |l: &String| l.contains("token=") || l.contains("mac=");
        self.same("a secret in the log", lines.iter().any(is_secret), false);
        if step["rust"].is_null() {
            let wanted = step["log"].as_array().unwrap().iter();
            let wanted = wanted.map(|l| l.as_str().unwrap().into()).collect();
            self.same("log", short(lines), short(wanted));
        }
    }
}

/// The log without what differs between runs; the reasons are each side's own words.
fn short(lines: Vec<String>) -> Vec<String> {
    let any = Regex::new("/player/[0-9A-Za-z]+").unwrap();
    let lines = log_of(&lines).into_iter();
    let lines = lines.map(|l| any.replace(&l, "/player/TOKEN").into_owned());
    lines
        .map(|l| {
            let is_reasoned = l.starts_with("[Player]") || l.starts_with("Failed to refresh");
            let end = if is_reasoned { l.find(": ") } else { None };
            let end = end.or_else(|| l.find(" {")).unwrap_or(l.len());
            l[..end].to_string()
        })
        .collect()
}

/// Whether it is so within a few seconds.
async fn is_soon(is_so: impl Fn() -> bool) -> bool {
    for _ in 0..1000 {
        if is_so() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    false
}

/// Every channel's requests in turn: what was asked of the portal and the CDN, the status, headers
/// and bytes, the links (the same ones again where Node gives the same again), what is counted,
/// the channel told, and the log. Where Rust does better on purpose, `rust` says what it does.
#[test]
fn channels_are_answered_as_node_answers_them() {
    let all = recorded();
    let (mut answered, mut left, mut wrong) = (0, 0, Vec::new());
    for part in side_by_side(PARTS, |part| replay_part(&all, part)) {
        answered += part.0;
        left += part.1;
        wrong.extend(part.2);
    }
    let count = wrong.len();
    assert!(wrong.is_empty(), "{count} differ\n{}", wrong.join("\n"));
    assert!(answered >= 200, "{answered} answered");
    assert_eq!(left, 6, "left to Node");
}

/// The scenarios know nothing of each other, and most of their time is waiting.
const PARTS: usize = 8;

/// Answered, left to Node, and what differs.
async fn replay_part(all: &Value, part: usize) -> (usize, usize, Vec<String>) {
    let (mut answered, mut left, mut wrong) = (0, 0, Vec::new());
    let scenarios = all["scenarios"].as_array().unwrap().iter();
    for scenario in scenarios.skip(part).step_by(PARTS) {
        let head = &scenario["head"];
        let viewer = Viewer::new(all, head, Duration::ZERO).await;
        crate::stream_events::away_from_a_new_count().await;
        let (teller, mut told) = follow_events(&viewer.events);
        let mut replay = Replay {
            all,
            ids: made(head, &viewer.tokens),
            viewer,
            node: Node::default(),
            links: Vec::new(),
            pages: head["pages"].clone(),
            wrong: Vec::new(),
        };
        for (at, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let name = format!("{}: {}", head["name"], step["name"]);
            let url = replay.prepare(step);
            let got = replay.viewer.ask(&replay.node, &url).await;
            match got {
                Err(why) if step["left"] != true => {
                    replay.same("left to Node", why, "");
                }
                Err(_) => {
                    let lines = lines_of(&replay.viewer.access_log).await;
                    replay.same("logged", lines.is_empty(), true);
                    left += 1;
                }
                Ok(_) if step["left"] == true => replay.same("answered here", true, false),
                Ok(got) => {
                    replay.answer(step, got).await;
                    replay.asks(step).await;
                    let result = counted(&mut told, at == 0, step, &mut replay).await;
                    let rust = &step["rust"]["ok"];
                    if rust.is_boolean() {
                        replay.same("counted", result["ok"].clone(), rust.clone());
                    } else {
                        for what in ["ok", "status", "error"] {
                            let want = step["counted"][what].clone();
                            replay.same("counted", result[what].clone(), want);
                        }
                    }
                    replay.log(step).await;
                    answered += 1;
                }
            }
            let new = replay.wrong.drain(..);
            wrong.extend(new.map(|line| format!("{name}: {line}")));
        }
        teller.abort();
    }
    (answered, left, wrong)
}

/// What Node was told of this step: a result at once, "Now watching" every 2 s.
async fn counted(
    told: &mut tokio::sync::mpsc::UnboundedReceiver<Value>,
    is_first: bool,
    step: &Value,
    replay: &mut Replay<'_>,
) -> Value {
    let rust = &step["rust"]["ok"];
    let is_counted = !step["counted"].is_null() || rust.is_boolean();
    let is_seen = step["touches"].as_array().is_some_and(|t| !t.is_empty());
    let is_told = is_counted || (is_first && is_seen);
    let wait = Duration::from_secs(if is_told { 10 } else { 0 });
    while let Ok(Some(message)) = tokio::time::timeout(wait, told.recv()).await {
        if is_first {
            replay.same("touches", touches_of(&message), step["touches"].clone());
        }
        let result = message["results"][0].clone();
        if is_first || !result.is_null() {
            return result;
        }
    }
    Value::Null
}

fn touches_of(message: &Value) -> Value {
    let touches = message["touches"].as_array().unwrap().iter();
    touches
        .map(|t| {
            let meta = &t["meta"];
            json!({
                "type": t["type"], "ip": t["ip"], "resource": t["resource"], "user": t["user"],
                "kind": meta["kind"], "label": meta["label"], "category": meta["category"],
            })
        })
        .collect()
}

const CMD: &str = "ffrt http://localhost/ch/71_";

/// A channel of one quality behind `n` links.
fn channel(n: u64) -> Value {
    let mut pages = json!({
        "cdn.invalid/a/s1.ts": { "n": 1000 }, "cdn.invalid/a/s2.ts": { "n": 1000 },
    });
    for n in 1..=n {
        let text = format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8?t={n}\n");
        pages[format!("cdn.invalid/a/m.m3u8?t={n}")] = json!({ "text": text });
        let text = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:4,\ns1.ts\n#EXTINF:4,\ns2.ts\n";
        pages[format!("cdn.invalid/a/v.m3u8?t={n}")] = json!({ "text": text });
    }
    pages
}

fn links_to(n: u64) -> Value {
    let links = (1..=n).map(|n| format!("http://cdn.invalid/a/m.m3u8?t={n}"));
    json!({ CMD: links.collect::<Vec<_>>() })
}

fn slot_of(viewer: &Viewer) -> Arc<Slot> {
    viewer
        .portal
        .slot(&format!("0 http://portal.invalid:80 {CMD}"))
}

async fn a_viewer(fresh: Duration) -> Viewer {
    let all = recorded();
    Viewer::new(&all, &all["scenarios"][0]["head"], fresh).await
}

/// Two open a channel, look at its playlists and refresh them at the same time: each thing is
/// asked for once. Node asked for the first look, and then for each viewer.
#[tokio::test]
async fn who_watches_together_asks_once() {
    let viewer = a_viewer(FRESH).await;
    viewer.pages(channel(1));
    let node = node(links_to(1), 20);
    let (a, b) = (viewer.link(CMD), viewer.link(CMD));
    let (a, b) = tokio::join!(viewer.ask(&node, &a), viewer.ask(&node, &b));
    let (a, b) = (text_of(a).await, text_of(b).await);
    assert_eq!((a.0, b.0), (200, 200));
    assert_eq!(locked(&node.0.linked).len(), 1);
    let opened = [
        "GET cdn.invalid/a/m.m3u8?t=1",
        "GET cdn.invalid/a/v.m3u8?t=1",
    ];
    assert_eq!(viewer.asked(), opened);
    // The same viewer in Node's eyes: the same link.
    assert_eq!(a, b);
    let play = &links_in(&a.1)[0];
    let (one, two) = tokio::join!(viewer.ask(&node, play), viewer.ask(&node, play));
    assert_eq!(text_of(one).await, text_of(two).await);
    assert!(viewer.asked().is_empty(), "it was read a moment ago");
    tokio::time::sleep(FRESH).await;
    let (one, two) = tokio::join!(viewer.ask(&node, play), viewer.ask(&node, play));
    assert_eq!(text_of(one).await, text_of(two).await);
    assert_eq!(viewer.asked(), opened[1..]);
    assert_eq!(locked(&node.0.linked).len(), 1);
}

/// A CDN slower than a playlist stays fresh: the first look's master is the answer, not a reason for another.
#[tokio::test]
async fn a_slow_channel_is_opened_with_one_look() {
    let viewer = a_viewer(Duration::from_millis(300)).await;
    let mut pages = channel(1);
    pages["cdn.invalid/a/v.m3u8?t=1"]["wait"] = 500.into();
    viewer.pages(pages);
    let node = node(links_to(1), 0);
    let link = viewer.link(CMD);
    assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 200);
    let opened = [
        "GET cdn.invalid/a/m.m3u8?t=1",
        "GET cdn.invalid/a/v.m3u8?t=1",
    ];
    assert_eq!(viewer.asked(), opened);
    assert_eq!(locked(&node.0.linked).len(), 1);
}

#[tokio::test]
async fn who_waits_for_a_portal_shares_its_failure() {
    let viewer = a_viewer(Duration::ZERO).await;
    let node = node(json!({ CMD: [null] }), 20);
    let link = viewer.link(CMD);
    let ask = || viewer.ask(&node, &link);
    let (a, b, c) = tokio::join!(ask(), ask(), ask());
    for got in [a, b, c] {
        let wanted = (404, r#"{"error":"Stream Not Found"}"#.to_string());
        assert_eq!(text_of(got).await, wanted);
    }
    assert_eq!(locked(&node.0.linked).len(), 1);
    // No answer from Node fails here: left to it, its route would make another link.
    *locked(&node.0.says) = Some("no answer in time");
    let (a, b) = tokio::join!(ask(), ask());
    assert_eq!((text_of(a).await.0, text_of(b).await.0), (500, 500));
    assert_eq!(locked(&node.0.linked).len(), 2);
    let past = format!("{link}&start_time=1&end_time=2");
    assert_eq!(text_of(viewer.ask(&node, &past).await).await.0, 500);
    // Unless it says that it is no longer a portal's.
    *locked(&node.0.says) = Some("409 Conflict");
    for link in [&link, &past] {
        let why = viewer.ask(&node, link).await.err();
        assert_eq!(why, Some("provider_changed"));
    }
}

/// A viewer who zaps on while the link is made, and comes back.
#[tokio::test]
async fn a_link_made_for_one_who_left_is_used() {
    let viewer = a_viewer(Duration::ZERO).await;
    viewer.pages(channel(2));
    let node = node(links_to(2), 300);
    let link = viewer.link(CMD);
    let left = Duration::from_millis(150);
    assert!(
        tokio::time::timeout(left, viewer.ask(&node, &link))
            .await
            .is_err()
    );
    assert!(viewer.asked().is_empty());
    assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 200);
    assert_eq!(locked(&node.0.linked).len(), 1);
    // The same when the link ran out.
    let refused = json!({ "status": 403, "text": "no" });
    let mut pages = channel(2);
    pages["cdn.invalid/a/m.m3u8?t=1"] = refused.clone();
    pages["cdn.invalid/a/v.m3u8?t=1"] = refused;
    viewer.pages(pages);
    let play = format!("{link}&play=1");
    assert!(
        tokio::time::timeout(left, viewer.ask(&node, &play))
            .await
            .is_err()
    );
    until("the link is made", || {
        locked(&slot_of(&viewer).held).unused.is_some()
    })
    .await;
    viewer.asked();
    assert_eq!(text_of(viewer.ask(&node, &play).await).await.0, 200);
    assert_eq!(locked(&node.0.linked).len(), 2);
}

/// Two find out at the same time that the link ran out, one by the channel, one by its playlist.
#[tokio::test]
async fn one_new_link_for_both_playlists() {
    let viewer = a_viewer(Duration::ZERO).await;
    viewer.pages(channel(1));
    let node = node(links_to(3), 20);
    let link = viewer.link(CMD);
    assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 200);
    let refused = json!({ "status": 403, "text": "no" });
    let mut pages = channel(3);
    pages["cdn.invalid/a/m.m3u8?t=1"] = refused.clone();
    pages["cdn.invalid/a/v.m3u8?t=1"] = refused;
    viewer.pages(pages);
    let play = format!("{link}&play=1");
    let (a, b) = tokio::join!(viewer.ask(&node, &link), viewer.ask(&node, &play));
    assert_eq!((text_of(a).await.0, text_of(b).await.0), (200, 200));
    assert_eq!(locked(&node.0.linked).len(), 2);
}

/// What Node fails on: a quality in its own folder, and an audio track beside it when the link ran
/// out.
#[tokio::test]
async fn a_quality_in_a_folder_of_its_own() {
    let viewer = a_viewer(Duration::ZERO).await;
    let master = |n: u32| {
        let text = format!(
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"a.m3u8?t={n}\"\n#EXT-X-STREAM-INF:BANDWIDTH=1\nhd/v.m3u8?t={n}\n"
        );
        json!({ "text": text })
    };
    let media = json!({ "text": "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:4,\ns1.ts\n" });
    let mut pages = json!({
        "cdn.invalid/a/m.m3u8?t=1": master(1), "cdn.invalid/a/m.m3u8?t=2": master(2),
        "cdn.invalid/a/hd/v.m3u8?t=1": media, "cdn.invalid/a/hd/v.m3u8?t=2": media,
        "cdn.invalid/a/hd/s1.ts": { "n": 100 },
    });
    viewer.pages(pages.clone());
    let node = node(links_to(2), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (status, text) = text_of(viewer.ask(&node, &play).await).await;
    assert_eq!(status, 200);
    let segment = &links_in(&text)[0];
    assert_eq!(text_of(viewer.ask(&node, segment).await).await.0, 200);
    pages["cdn.invalid/a/hd/v.m3u8?t=1"] = json!({ "status": 403 });
    viewer.pages(pages);
    viewer.asked();
    assert_eq!(text_of(viewer.ask(&node, &play).await).await, (200, text));
    let asked = [
        "GET cdn.invalid/a/hd/v.m3u8?t=1",
        "GET cdn.invalid/a/hd/v.m3u8?t=2",
        "GET cdn.invalid/a/m.m3u8?t=2",
    ];
    assert_eq!(viewer.asked(), asked);
    assert_eq!(locked(&node.0.linked).len(), 2);
}

/// A link that leads to the segments at once, by a redirect: it plays as the one quality, each playlist
/// is asked for once, and a new link is made as for any other channel.
#[tokio::test]
async fn a_link_to_the_segments_plays() {
    let mut viewer = a_viewer(Duration::ZERO).await;
    let media = |first: u32| {
        let text = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:{first}\n#EXTINF:4,\ns{first}.ts\n"
        );
        json!({ "text": text })
    };
    let moved = [["Location", "http://cdn2.invalid/e/71.m3u8?s=a/b"]];
    let mut pages = json!({
        "cdn.invalid/a/m.m3u8?t=1": { "status": 302, "headers": moved },
        "cdn2.invalid/e/71.m3u8?s=a/b": media(1), "cdn2.invalid/e/s1.ts": { "n": 10 },
        "cdn.invalid/a/m.m3u8?t=2": media(2), "cdn.invalid/a/s2.ts": { "n": 20 },
        "cdn.invalid/a/m.m3u8?t=3": media(3), "cdn.invalid/a/s3.ts": { "n": 30 },
    });
    viewer.pages(pages.clone());
    let node = node(links_to(3), 0);
    let link = viewer.link(CMD);
    let play = format!("{link}&play=1");
    let (status, text) = text_of(viewer.ask(&node, &link).await).await;
    assert_eq!((status, links_in(&text).len()), (200, 1), "{text}");
    assert!(text.contains("#EXT-X-MEDIA-SEQUENCE:1"), "{text}");
    for again in [&link, &play] {
        let same = text_of(viewer.ask(&node, again).await).await;
        assert_eq!(same, (200, text.clone()));
    }
    viewer.asked();
    let first = links_in(&text)[0].clone();
    let segment = text_of(viewer.ask(&node, &first).await).await;
    assert_eq!((segment.0, segment.1.len()), (200, 10));
    assert_eq!(viewer.asked(), ["GET cdn2.invalid/e/s1.ts"]);
    // The link ran out: asked for by the channel's address, then by its playlist's.
    for (n, asks) in [(2, &link), (3, &play)] {
        pages[format!("cdn.invalid/a/m.m3u8?t={}", n - 1)] = refused();
        viewer.pages(pages.clone());
        let (status, text) = text_of(viewer.ask(&node, asks).await).await;
        assert_eq!((status, links_in(&text).len()), (200, 1), "{text}");
        let asked = [n - 1, n].map(|n| format!("GET cdn.invalid/a/m.m3u8?t={n}"));
        assert_eq!(viewer.asked(), asked);
        let segment = text_of(viewer.ask(&node, &links_in(&text)[0]).await).await;
        assert_eq!((segment.0, segment.1.len()), (200, 10 * n));
        assert_eq!(viewer.asked(), [format!("GET cdn.invalid/a/s{n}.ts")]);
    }
    assert_eq!(locked(&node.0.linked).len(), 3);
    // Each stays where it was listed: not every server of a CDN has the others' segments.
    viewer.segments = Arc::default();
    viewer.asked();
    assert_eq!(text_of(viewer.ask(&node, &first).await).await.0, 200);
    let asked = viewer.asked();
    assert!(
        asked.contains(&"GET cdn2.invalid/e/s1.ts".into()),
        "{asked:?}"
    );
}

/// A channel that cannot be read here is Node's, its known segments and the others are not.
#[tokio::test]
async fn one_channel_does_not_move_the_others() {
    let viewer = a_viewer(Duration::ZERO).await;
    let mut pages = channel(1);
    viewer.pages(pages.clone());
    let mut links = links_to(1);
    links["other"] = json!(["http://cdn.invalid/a/m.m3u8?t=1"]);
    let node = node(links, 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    let brotli = json!({ "headers": [["Content-Encoding", "br"]], "text": "x" });
    pages["cdn.invalid/a/v.m3u8?t=1"] = brotli;
    viewer.pages(pages);
    assert_eq!(viewer.ask(&node, &play).await.err(), Some("encoding"));
    assert_eq!(viewer.ask(&node, &play).await.err(), Some("odd_channel"));
    let segment = &links_in(&text)[0];
    assert_eq!(text_of(viewer.ask(&node, segment).await).await.0, 200);
    viewer.pages(channel(1));
    let other = viewer.link("other");
    assert_eq!(text_of(viewer.ask(&node, &other).await).await.0, 200);
    assert_eq!(locked(&node.0.linked).len(), 2);
}

fn refused() -> Value {
    json!({ "status": 403, "text": "no" })
}

/// A channel nobody can watch, polled all the time: a link now and then, and the same answer.
#[tokio::test]
async fn a_dead_channel_gets_a_link_now_and_then() {
    let mut viewer = a_viewer(Duration::ZERO).await;
    viewer.portal.pause = Duration::from_millis(200);
    let mut pages = channel(1);
    pages["cdn.invalid/a/m.m3u8?t=1"] = refused();
    viewer.pages(pages);
    let node = node(links_to(1), 0);
    let link = viewer.link(CMD);
    let linked = || locked(&node.0.linked).len();
    for _ in 0..20 {
        let wanted = (403, r#"{"error":"Upstream Error"}"#.to_string());
        assert_eq!(text_of(viewer.ask(&node, &link).await).await, wanted);
    }
    assert_eq!(linked(), 1);
    assert_eq!(viewer.asked().len(), 1);
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 403);
    assert_eq!(linked(), 2);
    // Twice as long now.
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 403);
    assert_eq!(linked(), 2);
    viewer.pages(channel(1));
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 200);
    assert_eq!(linked(), 3);
    // It works: the next link is made at once.
    let mut pages = channel(1);
    pages["cdn.invalid/a/v.m3u8?t=1"] = refused();
    viewer.pages(pages);
    let play = format!("{link}&play=1");
    assert_eq!(text_of(viewer.ask(&node, &play).await).await.0, 500);
    assert_eq!(linked(), 4);
}

#[test]
fn a_pause_grows_to_half_a_minute() {
    let slot = Slot::default();
    let left = |slot: &Slot| {
        let until = locked(&slot.held).tries[MAIN].until.unwrap();
        until.saturating_duration_since(Instant::now()).as_millis()
    };
    for wanted in [3000, 6000, 12000, 24000, 30000, 30000] {
        slot.rests(MAIN, PAUSE);
        assert!((wanted - 500..=wanted).contains(&left(&slot)), "{wanted}");
    }
    assert!(slot.resting(MAIN).is_some());
    assert!(
        slot.resting("/en.m3u8").is_none(),
        "each playlist for itself"
    );
    slot.works(MAIN);
    assert!(slot.resting(MAIN).is_none());
}

/// The second connection that fails in a row: the link may lead to a server that is gone.
#[tokio::test]
async fn a_new_link_after_two_failed_connections() {
    let viewer = a_viewer(Duration::ZERO).await;
    viewer.pages(channel(1));
    let node = node(links_to(3), 0);
    let link = viewer.link(CMD);
    let play = format!("{link}&play=1");
    assert_eq!(text_of(viewer.ask(&node, &play).await).await.0, 200);
    for (n, url) in [(1, &play), (2, &link)] {
        let mut pages = channel(3);
        for name in ["m", "v"] {
            pages[format!("cdn.invalid/a/{name}.m3u8?t={n}")] = json!({ "frame": "none" });
        }
        viewer.pages(pages);
        assert_eq!(text_of(viewer.ask(&node, url).await).await.0, 500);
        assert_eq!(locked(&node.0.linked).len(), n);
        assert_eq!(text_of(viewer.ask(&node, url).await).await.0, 200);
        assert_eq!(locked(&node.0.linked).len(), n + 1);
    }
    // A playlist cut in the middle is asked for once, and is no reason for a link the first time.
    let mut pages = channel(3);
    pages["cdn.invalid/a/v.m3u8?t=3"] = json!({ "text": "#EXTM3U\n", "frame": "cut" });
    viewer.pages(pages);
    viewer.asked();
    assert_eq!(text_of(viewer.ask(&node, &play).await).await.0, 500);
    assert_eq!(viewer.asked(), ["GET cdn.invalid/a/v.m3u8?t=3"]);
}

/// Two profiles whose portals use the same commands.
#[tokio::test]
async fn another_profile_has_its_own_channels() {
    let mut viewer = a_viewer(FRESH).await;
    viewer.pages(channel(2));
    let node = node(links_to(2), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    let segment = links_in(&text)[0].clone();
    assert_eq!(text_of(viewer.ask(&node, &segment).await).await.0, 200);
    until("the next is here", || {
        viewer.setup.provider.asked.lock().unwrap().len() == 4
    })
    .await;
    viewer.asked();
    viewer.setup.facts.slot = Some(1);
    assert_eq!(text_of(viewer.ask(&node, &segment).await).await.0, 200);
    assert_eq!(locked(&node.0.linked).len(), 2);
    let asked = viewer.asked();
    assert!(
        asked.contains(&"GET cdn.invalid/a/s1.ts".to_string()),
        "{asked:?}"
    );
    viewer.setup.facts.slot = None;
    assert_eq!(viewer.ask(&node, &play).await.err(), Some("no_profile"));
}

/// The audio goes on by the new link, under the links the app has.
#[tokio::test]
async fn the_audio_follows_the_channel_to_a_new_link() {
    let viewer = a_viewer(Duration::ZERO).await;
    let pages = |refused_by: u32| {
        let mut pages =
            json!({ "cdn.invalid/a/en/s1.ts": { "n": 300 }, "cdn.invalid/a/s1.ts": { "n": 100 } });
        for n in 1..=2 {
            let master = format!(
                "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"en/a.m3u8?t={n}\"\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8?t={n}\n"
            );
            pages[format!("cdn.invalid/a/m.m3u8?t={n}")] = json!({ "text": master });
            let media = json!({ "text": "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:4,\ns1.ts\n" });
            for name in ["v", "en/a"] {
                let page = if n == refused_by {
                    refused()
                } else {
                    media.clone()
                };
                pages[format!("cdn.invalid/a/{name}.m3u8?t={n}")] = page;
            }
        }
        pages
    };
    viewer.pages(pages(0));
    let node = node(links_to(2), 0);
    let (_, master) = text_of(viewer.ask(&node, &viewer.link(CMD)).await).await;
    let audio = master.split('"').nth(1).unwrap().to_string();
    assert!(audio.starts_with("/live.m3u8?t="), "{master}");
    let (_, before) = text_of(viewer.ask(&node, &audio).await).await;
    let segment = links_in(&before)[0].clone();
    let (status, bytes) = text_of(viewer.ask(&node, &segment).await).await;
    assert_eq!(status, 200);
    let (_, main) = text_of(viewer.ask(&node, &links_in(&master)[0]).await).await;
    assert_ne!(links_in(&main)[0], segment, "each numbers its own");
    assert!(!bytes.is_empty());
    viewer.pages(pages(1));
    viewer.asked();
    let (play, same) = (links_in(&master)[0].clone(), before.clone());
    let (a, b) = tokio::join!(viewer.ask(&node, &audio), viewer.ask(&node, &play));
    assert_eq!(text_of(a).await, (200, same));
    assert_eq!(text_of(b).await, (200, main));
    assert_eq!(locked(&node.0.linked).len(), 2);
    let asked = viewer.asked();
    let masters = asked.iter().filter(|a| a.contains("/m.m3u8")).count();
    assert_eq!(masters, 1, "{asked:?}");
}

/// A track's segment is found also when the channel has to be looked at first.
#[tokio::test]
async fn a_tracks_segment_is_found_after_a_restart() {
    let viewer = a_viewer(Duration::ZERO).await;
    let master = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"en/a.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n";
    let media = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:4,\ns1.ts\n";
    viewer.pages(json!({
        "cdn.invalid/a/m.m3u8?t=1": { "text": master },
        "cdn.invalid/a/v.m3u8": { "text": media },
        "cdn.invalid/a/en/a.m3u8": { "text": media },
        "cdn.invalid/a/en/s1.ts": { "n": 300 },
    }));
    let node = node(links_to(1), 0);
    let (_, master) = text_of(viewer.ask(&node, &viewer.link(CMD)).await).await;
    let audio = master.split('"').nth(1).unwrap().to_string();
    let (_, track) = text_of(viewer.ask(&node, &audio).await).await;
    let segment = links_in(&track)[0].clone();
    // The channel is forgotten, the app's links are not.
    let slot = slot_of(&viewer);
    locked(&slot.held).record = None;
    assert_eq!(text_of(viewer.ask(&node, &segment).await).await.0, 200);
}

/// An answer by the old link that comes late changes nothing.
#[test]
fn a_renewed_link_is_not_undone() {
    let text = |n: u32| {
        let from = Url::parse("http://cdn.invalid/a/m.m3u8").unwrap();
        let text = format!("#EXTM3U\n#EXT-X-MEDIA:URI=\"en.m3u8?t={n}\"\nv.m3u8?t={n}\n");
        Text { text, from }
    };
    let link = |number: u64| Link {
        url: format!("http://cdn.invalid/a/m.m3u8?t={number}").into(),
        number,
    };
    let slot = Slot::default();
    locked(&slot.held).record = Some(Record::new(link(1), text(1)));
    assert!(slot.ready(Some(1)).is_none());
    slot.keep_link(link(1).url.to_string());
    slot.keep_link(link(2).url.to_string());
    // Whoever was refused with the first link gets the new one, and so does the next.
    for _ in 0..2 {
        assert_eq!(slot.ready(Some(1)).unwrap().number, 2);
    }
    assert_eq!(slot.with(|r| r.is_new), Some(true));
    slot.with(|r| r.reads(Arc::new(text(2))));
    let place = |list: &str| slot.with(|r| r.address(list).ok().unwrap().to_string());
    assert_eq!(place(MAIN).unwrap(), "http://cdn.invalid/a/v.m3u8?t=2");
    let now = "http://cdn.invalid/a/en.m3u8?t=2";
    assert_eq!(place("/a/en.m3u8").unwrap(), now);
    let list = slot.with(|r| r.list_of("http://cdn.invalid/a/en.m3u8?t=1"));
    assert_eq!(list.unwrap(), "/a/en.m3u8");
}

#[test]
fn segments_from_before_a_restart_are_dropped() {
    fn lines(first: u64, names: &[&'static str]) -> Vec<Line<'static>> {
        let lines = names.iter().enumerate();
        lines
            .map(|(at, name)| (*name, Some(first + at as u64)))
            .collect()
    }
    let known = |list: &List| {
        let mut known: Vec<u64> = list.segments.keys().copied().collect();
        known.sort_unstable();
        known
    };
    let mut list = List::default();
    let from = Arc::new(Url::parse("http://cdn.invalid/live.m3u8").unwrap());
    list.keep(&lines(50, &["a", "b", "c"]), &from);
    // Another server of the CDN's, one behind.
    list.keep(&lines(49, &["z", "a?t=2", "b"]), &from);
    assert_eq!(known(&list), [49, 50, 51, 52]);
    // Started again: from below, and among the same numbers.
    list.keep(&lines(40, &["q", "r"]), &from);
    assert_eq!(known(&list), [40, 41]);
    list.keep(&lines(42, &["s", "t", "u"]), &from);
    list.keep(&lines(42, &["v", "w"]), &from);
    assert_eq!(known(&list), [42, 43]);
}

/// Segments this side cannot read, known or not: Node's from then on, with the channel.
#[tokio::test]
async fn segments_only_node_reads_move_the_channel() {
    let viewer = a_viewer(Duration::ZERO).await;
    let mut pages = channel(1);
    let packed = json!({ "headers": [["Content-Encoding", "br"]], "text": "x" });
    pages["cdn.invalid/a/s1.ts"] = packed;
    viewer.pages(pages);
    let node = node(links_to(1), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    let segment = &links_in(&text)[0];
    assert_eq!(viewer.ask(&node, segment).await.err(), Some("encoding"));
    let since = || locked(&slot_of(&viewer).held).left.unwrap().since;
    let before = since();
    for url in [segment, &play] {
        assert_eq!(viewer.ask(&node, url).await.err(), Some("odd_channel"));
    }
    assert!(since() > before, "as long as it is watched");
}

/// A segment that fails is asked for again alone: what is read ahead beside it may hold the account's one
/// connection.
#[tokio::test]
async fn a_failed_segment_is_asked_for_again_alone() {
    let viewer = a_viewer(Duration::ZERO).await;
    let mut pages = channel(1);
    // Refused when the next one is on its way already, which takes a minute.
    pages["cdn.invalid/a/s1.ts"] = json!({ "status": 403, "text": "no", "wait": 300 });
    pages["cdn.invalid/a/s2.ts"] = json!({ "n": 40_000, "pause": 60_000 });
    viewer.pages(pages);
    let node = node(links_to(1), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    viewer.asked();
    let (status, _) = text_of(viewer.ask(&node, &links_in(&text)[0]).await).await;
    assert_eq!(status, 502);
    let asked = viewer.asked();
    let times = |name: &str| asked.iter().filter(|a| a.ends_with(name)).count();
    assert_eq!((times("/s1.ts"), times("/s2.ts")), (2, 1), "{asked:?}");
    assert_eq!(viewer.segments.room_taken(), 0, "still read ahead");
}

/// Unless another viewer waits for what is read ahead: that one gets it from the one request.
#[tokio::test]
async fn a_read_ahead_others_wait_for_goes_on() {
    let viewer = a_viewer(Duration::ZERO).await;
    let mut pages = channel(1);
    pages["cdn.invalid/a/s1.ts"] = json!({ "status": 403, "text": "no", "wait": 300 });
    pages["cdn.invalid/a/s2.ts"] = json!({ "n": 1000, "wait": 1500 });
    viewer.pages(pages);
    let node = node(links_to(1), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    viewer.asked();
    let links = links_in(&text);
    let other = async {
        until("the next is read ahead", || {
            let asked = viewer.setup.provider.asked.lock().unwrap();
            asked.iter().any(|(asked, _)| asked.ends_with("/s2.ts"))
        })
        .await;
        viewer.ask(&node, &links[1]).await
    };
    let (failed, other) = tokio::join!(viewer.ask(&node, &links[0]), other);
    assert_eq!(text_of(failed).await.0, 502);
    assert_eq!(text_of(other).await.0, 200);
    let asked = viewer.asked();
    let times = |name: &str| asked.iter().filter(|a| a.ends_with(name)).count();
    assert_eq!((times("/s1.ts"), times("/s2.ts")), (2, 1), "{asked:?}");
}

/// A segment in chunks that outgrows its room: the viewer gets it while it comes, from one request.
#[tokio::test]
async fn a_large_segment_of_unknown_length_comes_once() {
    const SIZE: usize = 20 * 1024 * 1024;
    let viewer = a_viewer(Duration::ZERO).await;
    let mut pages = channel(1);
    pages["cdn.invalid/a/s1.ts"] = json!({ "n": SIZE, "frame": "chunked", "pause": 2000 });
    viewer.pages(pages);
    let node = node(links_to(1), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    let before = viewer.setup.provider.written.load(Ordering::SeqCst);
    let answered = viewer.ask(&node, &links_in(&text)[0]).await;
    let response = answered.unwrap_or_else(|why| panic!("{why}")).response;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let (mut size, mut is_whole) = (0, true);
    while let Some(frame) = body.frame().await {
        let data = frame.unwrap().into_data().unwrap();
        if size == 0 {
            // With s2.ts, which is read ahead.
            let written = viewer.setup.provider.written.load(Ordering::SeqCst) - before;
            is_whole = written >= SIZE;
            assert!(viewer.segments.room_taken() > 0, "not counted");
        }
        assert!(
            data.iter()
                .zip(size..)
                .all(|(b, at)| usize::from(*b) == at % 251)
        );
        size += data.len();
    }
    assert_eq!(size, SIZE);
    assert!(!is_whole, "the first bytes waited for the last");
    until("the room is free", || viewer.segments.room_taken() == 0).await;
    let asked = viewer.asked();
    let times = asked.iter().filter(|a| a.ends_with("/s1.ts")).count();
    assert_eq!(times, 1, "{asked:?}");
}

/// The same, read ahead: it stops at its room, and the viewer who wants it asks for it.
#[tokio::test]
async fn a_large_segment_is_not_read_ahead_to_its_end() {
    const SIZE: usize = 20 * 1024 * 1024;
    let viewer = a_viewer(Duration::ZERO).await;
    let mut pages = channel(1);
    // Whoever reads it to its end waits for a minute.
    pages["cdn.invalid/a/s2.ts"] = json!({ "n": SIZE, "frame": "chunked", "pause": 60_000 });
    viewer.pages(pages.clone());
    let node = node(links_to(1), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    let links = links_in(&text);
    let small = text_of(viewer.ask(&node, &links[0]).await).await;
    assert_eq!(small.0, 200);
    let written = || viewer.setup.provider.written.load(Ordering::SeqCst);
    until("it is read ahead", || written() > 16 * 1024 * 1024).await;
    until("it stopped", || viewer.segments.room_taken() == 0).await;
    pages["cdn.invalid/a/s2.ts"]["pause"] = 0.into();
    viewer.pages(pages);
    let answered = viewer.ask(&node, &links[1]).await;
    let response = answered.unwrap_or_else(|why| panic!("{why}")).response;
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.len(), SIZE);
    let asked = viewer.asked();
    let times = asked.iter().filter(|a| a.ends_with("/s2.ts")).count();
    assert_eq!(times, 2, "{asked:?}");
}

/// A channel of such segments: once that is known nothing is read ahead, until one fits again.
#[tokio::test]
async fn large_segments_are_not_read_ahead() {
    const SIZE: usize = 17 * 1024 * 1024;
    let viewer = a_viewer(Duration::ZERO).await;
    let mut pages = channel(1);
    let mut list = String::from("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n");
    for n in 1..=6 {
        list += &format!("#EXTINF:4,\ns{n}.ts\n");
        pages[format!("cdn.invalid/a/s{n}.ts")] = json!({ "n": SIZE, "frame": "chunked" });
    }
    pages["cdn.invalid/a/s5.ts"] = json!({ "n": 1000 });
    pages["cdn.invalid/a/s6.ts"] = json!({ "n": 1000 });
    pages["cdn.invalid/a/v.m3u8?t=1"] = json!({ "text": list });
    viewer.pages(pages);
    let node = node(links_to(1), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    for (at, link) in links_in(&text)[..5].iter().enumerate() {
        let answered = viewer.ask(&node, link).await;
        let response = answered.unwrap_or_else(|why| panic!("{why}")).response;
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.len(), if at < 4 { SIZE } else { 1000 });
    }
    let asked = viewer.asked();
    let times = |n: u32| {
        let name = format!("/s{n}.ts");
        asked.iter().filter(|a| a.ends_with(&name)).count()
    };
    // The second was on its way beside the first, before anything was known.
    assert!(times(2) <= 2, "{asked:?}");
    assert_eq!([1, 3, 4, 5, 6].map(times), [1, 1, 1, 1, 0], "{asked:?}");
    // The fifth fitted.
    assert_eq!(
        text_of(viewer.ask(&node, &links_in(&text)[4]).await)
            .await
            .0,
        200
    );
    until("the sixth is read ahead", || {
        viewer.asked().iter().any(|a| a.ends_with("/s6.ts"))
    })
    .await;
}

#[tokio::test]
async fn a_part_is_cut_out_of_a_segment_that_is_here() {
    let mut viewer = a_viewer(Duration::ZERO).await;
    viewer.pages(channel(1));
    let node = node(links_to(1), 0);
    let play = format!("{}&play=1", viewer.link(CMD));
    let (_, text) = text_of(viewer.ask(&node, &play).await).await;
    let segment = links_in(&text)[0].clone();
    text_of(viewer.ask(&node, &segment).await).await;
    until("the next is here", || {
        viewer.setup.provider.asked.lock().unwrap().len() == 5
    })
    .await;
    viewer.asked();
    viewer
        .headers
        .insert(header::RANGE, "bytes=5-9".parse().unwrap());
    let answered = viewer.ask(&node, &segment).await.ok().unwrap();
    let place = &answered.response.headers()[header::CONTENT_RANGE];
    assert_eq!(place, "bytes 5-9/1000");
    assert_eq!(
        text_of(Ok(answered)).await,
        (206, "\u{5}\u{6}\u{7}\u{8}\t".into())
    );
    assert!(viewer.asked().is_empty());
}

#[test]
fn a_playlist_is_known_by_its_first_bytes() {
    for (bytes, may_be) in [
        ("", true),
        ("#EX", true),
        ("\u{feff}#EXTM3U\n", true),
        ("\r\n #EXTM3U8", true),
        ("<html>", false),
        ("{\"error\":1}", false),
        ("G@\u{11}\u{10}", false),
    ] {
        assert_eq!(may_be_playlist(bytes.as_bytes()), may_be, "{bytes}");
    }
    assert_eq!(playlist_of(b"#EX"), None);
    assert_eq!(playlist_of(b""), None);
    let read = playlist_of("\u{feff}#EXTM3U\n".as_bytes());
    assert_eq!(read.as_deref(), Some("#EXTM3U\n"));
}

#[tokio::test]
async fn a_list_longer_than_any_playlist_is_none() {
    let viewer = a_viewer(Duration::ZERO).await;
    let text = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n{}",
        "#EXTINF:1,\na\n".repeat(100_001)
    );
    viewer.pages(json!({ "cdn.invalid/a/m.m3u8?t=1": { "text": text } }));
    let node = node(links_to(1), 0);
    let link = viewer.link(CMD);
    assert_eq!(text_of(viewer.ask(&node, &link).await).await.0, 500);
}

/// A link that leads to the stream itself, which never ends.
#[tokio::test]
async fn a_stream_is_let_go_at_once() {
    let viewer = a_viewer(Duration::ZERO).await;
    viewer.pages(json!({ "cdn.invalid/a/m.m3u8?t=1": { "n": 64 * 1024 * 1024 } }));
    let node = node(links_to(1), 0);
    let link = viewer.link(CMD);
    let got = viewer.ask(&node, &link);
    let got = tokio::time::timeout(Duration::from_secs(2), got).await;
    assert_eq!(text_of(got.unwrap()).await.0, 500);
    let provider = &viewer.setup.provider;
    let open = || provider.open.load(std::sync::atomic::Ordering::SeqCst);
    until("the connection is closed", || open() == 0).await;
}

#[tokio::test]
async fn only_the_last_channel_is_told() {
    let (watched, node) = (Arc::<Watched>::default(), node(Value::Null, 30));
    for id in ["1", "2", "3"] {
        watched.is_now(&node, id.into());
        tokio::task::yield_now().await;
    }
    let told = || locked(&node.0.active).clone();
    until("the last one is told", || {
        told().last().is_some_and(|id| id == "3")
    })
    .await;
    assert_eq!(told(), ["1", "3"]);
    until("it is over", || !locked(&watched.0).is_under_way).await;
    watched.is_now(&node, "4".into());
    until("the next is told", || told().len() == 3).await;
}

/// What is read ahead goes on when the segment was sent, and ends when the viewer leaves before.
#[tokio::test]
async fn a_viewer_who_leaves_ends_what_is_read_ahead() {
    const SIZE: usize = 5 * SLICE + 7;
    for (frames, is_head, goes_on) in [
        (0, false, false),
        (2, false, false),
        (6, false, true),
        (0, true, true),
    ] {
        let running = tokio::spawn(std::future::pending::<()>());
        let task = running.abort_handle();
        let body = Slices(Bytes::from(vec![7; SIZE])).boxed_unsync();
        let mut response = Response::new(body);
        let length = HeaderValue::from(SIZE);
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, length);
        let ahead = Ahead(Some(running));
        let mut body = with_ahead(response, is_head, Some(ahead)).into_body();
        let mut size = 0;
        for _ in 0..frames {
            let frame = body.frame().await.unwrap().unwrap();
            size += frame.into_data().unwrap().len();
        }
        assert_eq!(size == SIZE, frames == 6);
        drop(body);
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(!task.is_finished(), goes_on, "{frames} {is_head}");
        task.abort();
    }
}

#[test]
fn what_is_asked_is_read_as_node_reads_it() {
    let read = |query: &str| Asked::read(Some(query));
    let asked = |plays, id: Option<&str>, times| {
        let id = id.map(String::from);
        Ok(Asked { plays, id, times })
    };
    assert_eq!(Asked::read(None), asked(false, None, None));
    assert_eq!(read("t=a&id=7&play=1"), asked(true, Some("7"), None));
    assert_eq!(read("id=&play=01&end_time=5"), asked(false, None, None));
    let times = Some((5, 60));
    assert_eq!(read("start_time=5&end_time=60"), asked(false, None, times));
    for odd in ["0", "-1", "1e3", "x", "1.5", "1234567890123456"] {
        let query = format!("start_time={odd}&end_time=60");
        assert_eq!(read(&query), Err("times"), "{odd}");
    }
    assert_eq!(read("id=1&id=1"), Err("shape"));
}

#[test]
fn a_token_names_a_segment() {
    for (resource, named) in [
        ("a<_>7", Named::Segment("a", 7, MAIN)),
        ("a<_>7<_>/x/en.m3u8", Named::Segment("a", 7, "/x/en.m3u8")),
        (
            "a<_>9007199254740991",
            Named::Segment("a", MAX_SEQUENCE, MAIN),
        ),
        ("a<_>9007199254740992", Named::Unsure),
        ("a<_>", Named::Unsure),
        ("a<_>x", Named::Not("Invalid sequence ID")),
        ("a", Named::Not("Invalid resource ID format")),
    ] {
        assert_eq!(read_name(resource), named, "{resource}");
    }
}

#[test]
fn the_log_gets_a_host_only() {
    for (address, label) in [
        ("ffrt http://tv.invalid:8080/a/b?token=1", "tv.invalid:8080"),
        ("HTTPS://TV.invalid/x", "tv.invalid"),
        ("/ch/71_", "a portal link"),
        ("", "a portal link"),
    ] {
        assert_eq!(host_label(address), label);
    }
}
