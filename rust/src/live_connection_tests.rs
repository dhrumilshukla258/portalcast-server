//! live_connection.rs against rust/tests/cases/sockets.json (every recorded step, in its order), and what
//! Node does not do: limits, hanging up, an admin's feeds after the admin is gone.
//!
//! Changes of the devices, which `keep` tells a moment later, are told at each step here (`heard`). Where
//! Rust differs from the recording on purpose:
//! - a session Node has given up (`closing`: its next GET is told so) is forgotten at once;
//! - an app whose account was just switched off is not told the devices once more;
//! - an id is only taken over from the same account or address: all apps of a case come from one.

use super::*;
use std::collections::HashMap;
use std::path::Path;
use tokio::task::JoinHandle;

const SECRET: &str = "a secret of the tests, for tokens they make themselves";
const POLL: &str = "?EIO=4&transport=polling";
const UNKNOWN: &str = r#"{"code":1,"message":"Session ID unknown"}"#;

fn recorded() -> Value {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
    serde_json::from_str(&std::fs::read_to_string(folder.join("sockets.json")).unwrap()).unwrap()
}

/// A database with the recording's accounts.
fn database(accounts: &Value) -> Arc<Mutex<Connection>> {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../schema/schema.sql"))
        .unwrap();
    for account in accounts.as_array().unwrap() {
        conn.execute(
            "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (?1, ?1, ?2, ?3, '', '')",
            rusqlite::params![
                account["id"].as_i64(),
                account["role"].as_str(),
                account["active"].as_bool()
            ],
        )
        .unwrap();
    }
    Arc::new(Mutex::new(conn))
}

struct Said {
    status: u16,
    headers: HeaderMap,
    text: String,
}

/// The server and the apps of one case.
struct Stage {
    live: Arc<LiveConnection>,
    conn: Arc<Mutex<Connection>>,
    tokens: HashMap<String, String>,
    sids: Vec<(String, String)>,
    /// Ids and tokens, and how the recording writes them.
    labels: Vec<(String, String)>,
    waiting: HashMap<String, JoinHandle<Said>>,
    /// The address all come from, whoever connects; None: that one.
    client: Option<String>,
    is_banned: bool,
}

impl Stage {
    fn new(data: &Value, origins: Vec<String>, limits: Limits) -> Stage {
        let secret = Secret::from_value(SECRET);
        let now = crate::time::now_ms() / 1000;
        let mut tokens = HashMap::new();
        for (who, token) in data["tokens"].as_object().unwrap() {
            let fields: Vec<(&str, Value)> = token["fields"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, value)| (name.as_str(), value.clone()))
                .collect();
            let lasts = token["expiresIn"].as_i64().unwrap();
            let signed = match u64::try_from(lasts) {
                Ok(lasts) => secret.sign(&fields, lasts, now),
                Err(_) => secret.sign(&fields, 0, now - lasts.unsigned_abs()),
            };
            tokens.insert(who.clone(), signed);
        }
        let conn = database(&data["accounts"]);
        let slot = Arc::new(OnceLock::new());
        assert!(slot.set(secret).is_ok());
        let of_live = conn.clone();
        let live = LiveConnection::with(
            slot,
            Arc::default(),
            Box::new(move || Some(of_live.clone())),
            origins,
            limits,
        );
        Stage {
            live: Arc::new(live),
            conn,
            tokens,
            sids: Vec::new(),
            labels: Vec::new(),
            waiting: HashMap::new(),
            client: None,
            is_banned: false,
        }
    }

    fn sid(&self, who: &str) -> &str {
        let found = self.sids.iter().find(|(name, _)| name == who);
        found.map_or("unknown", |(_, sid)| sid)
    }

    fn id(&self, who: &str) -> Id {
        Id::read(self.sid(who)).unwrap()
    }

    /// The recording's text with this run's ids and tokens.
    fn fill(&self, text: &str) -> String {
        let mut text = text.to_string();
        for (who, token) in &self.tokens {
            text = text.replace(&format!("{{token:{who}}}"), token);
        }
        for (who, sid) in &self.sids {
            text = text.replace(&format!("{{sid:{who}}}"), sid);
        }
        text
    }

    /// The other way: what was said as the recording writes it. New socket ids are named after `who`.
    fn shown(&mut self, who: &str, text: &str) -> String {
        for packet in text.split('\u{1e}') {
            let id = packet
                .strip_prefix("40{\"sid\":\"")
                .and_then(|rest| rest.strip_suffix("\"}"));
            if let Some(id) = id {
                let mut label = format!("{{socket:{who}}}");
                let mut count = 1;
                while self.labels.iter().any(|(_, known)| *known == label) {
                    count += 1;
                    label = format!("{{socket:{who}{count}}}");
                }
                self.labels.push((id.to_string(), label));
            }
        }
        let mut text = text.to_string();
        for (id, label) in &self.labels {
            text = text.replace(id, label);
        }
        text
    }

    fn ask(
        &self,
        method: &str,
        query: &str,
        headers: &Value,
        body: &str,
        peer: &str,
    ) -> JoinHandle<Said> {
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(format!("/socket.io/{query}"));
        for (name, value) in headers.as_object().into_iter().flatten() {
            request = request.header(name, value.as_str().unwrap());
        }
        let parts = request.body(()).unwrap().into_parts().0;
        let live = self.live.clone();
        let body = Full::new(Bytes::from(body.to_string()))
            .map_err(|never| match never {})
            .boxed_unsync();
        let peer: IpAddr = peer.parse().unwrap();
        let client = self.client.clone().unwrap_or_else(|| peer.to_string());
        let is_banned = self.is_banned;
        tokio::spawn(async move {
            let from = Asker {
                peer,
                client: &client,
                is_banned,
            };
            let answer = live.answer(&parts, body, from).await;
            let (parts, body) = answer.into_parts();
            let bytes = body.collect().await.unwrap().to_bytes();
            Said {
                status: parts.status.as_u16(),
                headers: parts.headers,
                text: String::from_utf8(bytes.to_vec()).unwrap(),
            }
        })
    }

    async fn open(&mut self, who: &str, peer: &str) -> Said {
        let said = self.ask("GET", POLL, &Value::Null, "", peer).await.unwrap();
        if said.status == 200 {
            let told: Value = serde_json::from_str(&said.text[1..]).unwrap();
            let sid = told["sid"].as_str().unwrap().to_string();
            self.labels.push((sid.clone(), format!("{{sid:{who}}}")));
            self.sids.push((who.into(), sid));
        }
        said
    }

    fn start_get(&self, who: &str) -> JoinHandle<Said> {
        let query = format!("{POLL}&sid={}", self.sid(who));
        self.ask("GET", &query, &Value::Null, "", "192.0.2.1")
    }

    async fn post(&self, who: &str, body: &str) -> (u16, String) {
        let query = format!("{POLL}&sid={}", self.sid(who));
        let asked = self.ask("POST", &query, &Value::Null, &self.fill(body), "192.0.2.1");
        let said = asked.await.unwrap();
        (said.status, said.text)
    }

    fn is_alive(&self, who: &str) -> bool {
        let id = self.id(who);
        self.live.hall().sessions.seat(&id).is_some()
    }

    /// Joins and signs in, and forgets what it was told.
    async fn enter(&mut self, who: &str, token: &str) {
        assert_eq!(self.open(who, "192.0.2.1").await.status, 200);
        assert_eq!(self.post(who, "40").await.0, 200);
        let body = format!("42[\"join_user_room\",{{\"token\":\"{{token:{token}}}\"}}]");
        assert_eq!(self.post(who, &body).await.0, 200);
        self.heard().await;
    }

    /// What each app is told since the last call.
    async fn heard(&mut self) -> HashMap<String, String> {
        self.live.hall().tell_devices();
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        let mut heard = HashMap::new();
        for who in self
            .sids
            .iter()
            .map(|(who, _)| who.clone())
            .collect::<Vec<_>>()
        {
            let mut told = Vec::new();
            if let Some(waiting) = self.waiting.remove(&who) {
                if !waiting.is_finished() {
                    self.waiting.insert(who, waiting);
                    continue;
                }
                told.push(waiting.await.unwrap().text);
            }
            let id = self.id(&who);
            let more = self.live.hall().sessions.taken(&id);
            told.extend(more);
            if !told.is_empty() {
                let shown = self.shown(&who, &told.join("\u{1e}"));
                heard.insert(who, shown);
            }
        }
        heard
    }
}

fn strings(list: &Value) -> Vec<String> {
    let items = list.as_array().into_iter().flatten();
    items.map(|item| item.as_str().unwrap().into()).collect()
}

fn same_headers(want: &Value, got: &HeaderMap, what: &str) {
    for (name, value) in want.as_object().unwrap() {
        // Hyper writes it.
        if name != "content-length" {
            let got = got.get(name).map(|value| value.to_str().unwrap());
            assert_eq!(got, value.as_str(), "{what}: {name}");
        }
    }
    for name in got.keys() {
        assert!(want.get(name.as_str()).is_some(), "{what}: {name} is new");
    }
}

#[tokio::test]
async fn every_recorded_step_is_answered_as_node_does() {
    let data = recorded();
    let mut steps = 0;
    for case in data["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut stage = Stage::new(&data, strings(&case["origins"]), Limits::default());
        stage.client = Some("192.0.2.1".into());
        let mut closing: Vec<String> = Vec::new();
        for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            steps += 1;
            let what = format!("{name}, step {i}");
            let mut is_recheck = false;
            if let Some(who) = step["open"].as_str() {
                let said = stage.open(who, step["peer"].as_str().unwrap()).await;
                let shown = stage.shown(who, &said.text);
                if let Some(says) = step["says"].as_str() {
                    assert_eq!((said.status, shown.as_str()), (200, says), "{what}");
                    same_headers(&step["headers"], &said.headers, &what);
                }
            } else if let Some(who) = step["post"].as_str() {
                let said = step["said"].as_array().unwrap();
                for (body, said) in strings(&step["bodies"]).iter().zip(said) {
                    let want = if !stage.is_alive(who) && closing.iter().any(|c| c == who) {
                        (400, UNKNOWN.to_string())
                    } else {
                        let status = u16::try_from(said[0].as_u64().unwrap()).unwrap();
                        (status, said[1].as_str().unwrap().to_string())
                    };
                    assert_eq!(stage.post(who, body).await, want, "{what}");
                }
            } else if let Some(who) = step["wait"].as_str() {
                let waiting = stage.start_get(who);
                assert!(stage.waiting.insert(who.into(), waiting).is_none());
            } else if let Some(ask) = step["ask"].as_object() {
                let text = |name: &str| ask.get(name).and_then(Value::as_str).unwrap_or("");
                let headers = ask.get("headers").unwrap_or(&Value::Null);
                let query = stage.fill(text("query"));
                let asked = stage.ask(text("method"), &query, headers, text("body"), "192.0.2.1");
                let said = asked.await.unwrap();
                let shown = stage.shown("a", &said.text);
                assert_eq!(
                    Some(u64::from(said.status)),
                    step["status"].as_u64(),
                    "{what}"
                );
                assert_eq!(Some(shown.as_str()), step["says"].as_str(), "{what}");
                same_headers(&step["headers"], &said.headers, &what);
            } else if step["push"].is_object() {
                assert!(
                    stage.live.push(step["push"].to_string().as_bytes()),
                    "{what}"
                );
            } else if step["account"].is_object() {
                let account = &step["account"];
                let id = account["id"].as_i64().unwrap();
                let (role, active) = (account["role"].as_str(), account["active"].as_bool());
                let sql = "UPDATE users SET role = ?2, isActive = ?3 WHERE id = ?1";
                let conn = stage.conn.clone();
                conn.lock()
                    .unwrap()
                    .execute(sql, rusqlite::params![id, role, active])
                    .unwrap();
                stage.live.accounts.forget(id);
            } else {
                assert_eq!(step["recheck"], true, "{what}");
                is_recheck = true;
                stage.live.recheck().await;
            }

            let heard = stage.heard().await;
            let mut want: HashMap<String, String> = step["heard"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(who, text)| (who.clone(), in_order_of(text.as_str().unwrap())))
                .collect();
            if is_recheck {
                let hall = &mut stage.live.hall();
                let mut is_in = |who: &String| {
                    let id = Id::read(&stage.sids.iter().find(|(w, _)| w == who).unwrap().1);
                    hall.sessions.seat(&id.unwrap()).unwrap().caller.is_some()
                };
                want.retain(|who, _| is_in(who));
            }
            let heard: HashMap<String, String> = heard
                .into_iter()
                .map(|(who, text)| (who, in_order_of(&text)))
                .collect();
            assert_eq!(heard, want, "{what}");

            closing = strings(&step["closing"]);
            for (who, _) in &stage.sids {
                let is_alive = strings(&step["alive"]).contains(who) && !closing.contains(who);
                assert_eq!(stage.is_alive(who), is_alive, "{what}: {who}");
            }
        }
    }
    assert!(steps >= 550, "only {steps} steps");
}

/// A message to push is made anew from the recording, whose members serde_json sorts by name: the
/// events that carry one are compared by value, all others as text.
fn in_order_of(text: &str) -> String {
    let packets = text.split('\u{1e}').map(|packet| {
        let pushed = [
            "42[\"config_changed\"",
            "42[\"preferences_changed\"",
            "42[\"server_log\"",
            "42[\"portal_request\"",
        ];
        if pushed.iter().any(|start| packet.starts_with(start)) {
            let value: Value = serde_json::from_str(&packet[2..]).unwrap();
            format!("42{value}")
        } else {
            packet.to_string()
        }
    });
    packets.collect::<Vec<_>>().join("\u{1e}")
}

fn stage(limits: Limits) -> Stage {
    Stage::new(&recorded(), Vec::new(), limits)
}

#[tokio::test]
async fn what_node_sends_is_passed_on_as_it_is_and_only_where_it_belongs() {
    let mut stage = stage(Limits::default());
    stage.enter("viewer", "viewer").await;
    stage.enter("other", "other").await;
    let data = r#"{"z":1,"a":[1.50,"\ud83d"],"10":null}"#;
    let own = format!(r#"{{"room":"user:1","event":"preferences_changed","data":{data}}}"#);
    let all = r#"{"room":"signed-in","event":"config_changed","data":{"timestamp":1,"hash":"x"}}"#;
    assert!(stage.live.push(format!("[{own},{all}]").as_bytes()));
    let heard = stage.heard().await;
    let config = r#"42["config_changed",{"timestamp":1,"hash":"x"}]"#;
    assert_eq!(
        heard["viewer"],
        format!("42[\"preferences_changed\",{data}]\u{1e}{config}")
    );
    assert_eq!(heard["other"], config);
    for bad in [
        r#"{"room":"signed-in","event":"preferences_changed","data":{}}"#.to_string(),
        r#"{"room":"signed-in","event":"server_log","data":{}}"#.into(),
        r#"{"room":"user:","event":"preferences_changed","data":{}}"#.into(),
        r#"{"room":"user:1","event":"config_changed","data":{}}"#.into(),
        r#"{"room":"signed-in","event":"config_changed"}"#.into(),
        r#"{"event":"config_changed","data":1}"#.into(),
        "5".into(),
        "[5]".into(),
        "{".into(),
        // One that is wrong: none is sent.
        format!("[{all},{{}}]"),
    ] {
        assert!(!stage.live.push(bad.as_bytes()), "{bad}");
    }
    assert!(stage.heard().await.is_empty());
    assert!(stage.live.push(b"[]"));
}

#[tokio::test]
async fn an_admins_feeds_end_with_the_admin() {
    let mut stage = stage(Limits::default());
    let line = br#"{"room":"logging","event":"server_log","data":"line"}"#;
    let follow = "42[\"start_logging\",{\"token\":\"{token:admin}\"}]";
    // Never signed in itself: Node would go on telling it.
    stage.open("log", "192.0.2.1").await;
    stage.post("log", "40").await;
    stage.post("log", follow).await;
    stage.enter("desk", "admin").await;
    stage.post("desk", follow).await;
    assert_eq!(stage.live.devices()["logging"], true);
    assert_eq!(stage.live.devices()["portalMetrics"], false);
    stage.heard().await;
    assert!(stage.live.push(line));
    assert_eq!(stage.heard().await.len(), 2);
    // Someone else signs in where the admin was.
    stage
        .post(
            "desk",
            "42[\"join_user_room\",{\"token\":\"{token:viewer}\"}]",
        )
        .await;
    assert!(stage.live.push(line));
    assert_eq!(stage.heard().await.into_keys().collect::<Vec<_>>(), ["log"]);
    // Switched off.
    let sql = "UPDATE users SET isActive = 0 WHERE id = 2";
    stage.conn.lock().unwrap().execute(sql, []).unwrap();
    stage.live.accounts.forget(2);
    stage.live.recheck().await;
    assert!(stage.live.push(line));
    assert!(stage.heard().await.is_empty());
    assert_eq!(stage.live.devices()["logging"], false);
    // Started and stopped in one POST.
    let both = "42[\"start_logging\",{\"token\":\"{token:admin2}\"}]\u{1e}42[\"stop_logging\"]";
    stage.post("log", both).await;
    assert_eq!(stage.live.devices()["logging"], false);
}

#[tokio::test]
async fn hanging_up_ends_the_session() {
    let mut stage = stage(Limits::default());
    stage.enter("tv", "viewer").await;
    stage.enter("phone", "other").await;
    let tv = "42[\"register\",{\"id\":\"tv\",\"name\":\"TV\",\"type\":\"receiver\"}]";
    stage.post("tv", tv).await;
    stage.heard().await;
    assert_eq!(stage.live.devices()["devices"], 1);
    let waiting = stage.start_get("tv");
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    waiting.abort();
    assert!(waiting.await.is_err());
    assert!(!stage.is_alive("tv"));
    assert!(stage.heard().await["phone"].ends_with("42[\"active_user_count\",0]"));
    assert_eq!(stage.post("tv", "3").await, (400, UNKNOWN.into()));
}

#[tokio::test]
async fn a_restart_leads_to_a_new_session() {
    let mut before = stage(Limits::default());
    before.enter("web", "viewer").await;
    let mut after = stage(Limits::default());
    after.sids.push(("old".into(), before.sid("web").into()));
    let said = after.start_get("old").await.unwrap();
    assert_eq!((said.status, said.text.as_str()), (400, UNKNOWN));
    assert_eq!(after.post("old", "3").await, (400, UNKNOWN.into()));
    after.sids.clear();
    after.enter("web", "viewer").await;
    assert!(after.is_alive("web"));
}

#[tokio::test]
async fn bodies_have_a_limit_a_smaller_one_before_signing_in() {
    let mut stage = stage(Limits::default());
    stage.open("app", "192.0.2.1").await;
    stage.post("app", "40").await;
    let filled = |size: usize| format!("42[\"x\",\"{}\"]", "a".repeat(size));
    assert_eq!(stage.post("app", &filled(MAX_UNSIGNED - 100)).await.0, 200);
    assert_eq!(
        stage.post("app", &filled(MAX_UNSIGNED)).await,
        (413, String::new())
    );
    assert_eq!(stage.post("app", "3").await.0, 200);
    stage.enter("in", "viewer").await;
    assert_eq!(stage.post("in", &filled(MAX_PAYLOAD - 100)).await.0, 200);
    assert_eq!(stage.post("in", &filled(MAX_PAYLOAD)).await.0, 413);
}

#[tokio::test]
async fn slow_flooding_and_too_many_apps_are_dropped() {
    let limits = Limits {
        in_all: 10,
        per_address: 3,
        queued_packets: 10,
        queued_bytes: 100_000,
        sent: 20,
    };
    let mut stage = stage(limits);
    stage.enter("slow", "viewer").await;
    let slow = "42[\"register\",{\"id\":\"slow\",\"name\":\"\"}]";
    stage.post("slow", slow).await;
    stage.enter("quick", "other").await;
    let news = br#"{"room":"signed-in","event":"config_changed","data":1}"#;
    let quick = stage.id("quick");
    stage.heard().await;
    for _ in 0..11 {
        assert!(stage.is_alive("slow"));
        assert!(stage.live.push(news));
        assert!(stage.live.hall().sessions.taken(&quick).is_some());
    }
    assert!(!stage.is_alive("slow"));
    // The others hear that its device is gone.
    assert!(stage.heard().await["quick"].ends_with("42[\"active_user_count\",0]"));

    let flood = ["3"; 21].join("\u{1e}");
    assert_eq!(stage.post("quick", &flood).await.0, 200);
    assert!(!stage.is_alive("quick"));

    for (who, status) in [("a", 200), ("b", 200), ("c", 200), ("d", 503)] {
        assert_eq!(stage.open(who, "192.0.2.50").await.status, status);
    }
}

#[tokio::test]
async fn one_account_has_so_many_devices() {
    let mut stage = stage(Limits::default());
    for i in 0..=DEVICES_OF_ONE {
        let who = format!("w{i}");
        stage.enter(&who, "viewer").await;
        let device = format!("42[\"register\",{{\"id\":\"{who}\",\"name\":\"\"}}]");
        stage.post(&who, &device).await;
    }
    assert_eq!(stage.live.devices()["devices"], DEVICES_OF_ONE);
    stage.enter("else", "other").await;
    stage
        .post("else", "42[\"register\",{\"id\":\"else\",\"name\":\"\"}]")
        .await;
    assert_eq!(stage.live.devices()["devices"], DEVICES_OF_ONE + 1);
}

#[tokio::test]
async fn silence_ends_a_session_and_its_device() {
    let mut stage = stage(Limits::default());
    stage.enter("tv", "viewer").await;
    stage
        .post("tv", "42[\"register\",{\"id\":\"tv\",\"name\":\"\"}]")
        .await;
    stage.heard().await;
    let start = stage.live.now();
    stage.live.hall().sweep(start + engine::PING_EVERY);
    assert_eq!(stage.heard().await["tv"], "2");
    let over = start + engine::PING_EVERY + engine::PONG_WITHIN;
    stage.live.hall().sweep(over - 1);
    assert!(stage.is_alive("tv"));
    stage.live.hall().sweep(over);
    assert!(!stage.is_alive("tv"));
    assert_eq!(stage.live.devices()["devices"], 0);
}

#[test]
fn names_are_cut_as_javascript_counts() {
    assert_eq!(cut("abc", 2), "ab");
    assert_eq!(cut("\u{1f600}\u{1f600}", 3), "\u{1f600}");
    assert_eq!(cut("é", 5), "é");
}

/// A session costs less than a third of a kilobyte here, and a device its texts more (the waiting GET's
/// connection costs what any connection does).
#[test]
fn a_session_is_small() {
    let size = engine::size_of_one::<Seat>();
    assert!(size <= 320, "{size} bytes");
}

fn device(id: &str, name: &str) -> String {
    format!("42[\"register\",{{\"id\":\"{id}\",\"name\":\"{name}\",\"type\":\"receiver\"}}]")
}

fn cast(target: &str, payload: &str) -> String {
    format!(
        "42[\"cast_command\",{{\"targetDeviceId\":\"{target}\",\"command\":\"play\",\"payload\":\"{payload}\"}}]"
    )
}

fn count(text: &str, event: &str) -> usize {
    text.split('\u{1e}')
        .filter(|packet| packet.starts_with(&start_of(event)))
        .count()
}

#[tokio::test]
async fn many_changes_are_told_as_one_list() {
    let mut stage = stage(Limits::default());
    stage.enter("a", "viewer").await;
    stage.enter("b", "other").await;
    stage.heard().await;
    let renamed: Vec<String> = (0..100).map(|i| device("a", &format!("A{i}"))).collect();
    assert_eq!(stage.post("a", &renamed.join("\u{1e}")).await.0, 200);
    // Nothing is queued for anyone until it is told.
    let b = stage.id("b");
    assert!(stage.live.hall().sessions.taken(&b).is_none());
    // Told twice before it is fetched: only the newest is kept.
    stage.live.hall().tell_devices();
    stage.post("a", &device("a", "last")).await;
    let heard = stage.heard().await;
    for event in [
        "receivers_updated",
        "active_devices_updated",
        "active_user_count",
    ] {
        assert_eq!(count(&heard["b"], event), 1, "{event}");
    }
    assert!(heard["b"].contains("\"last\"") && !heard["b"].contains("\"A99\""));
    // The same again is no change.
    stage.post("a", &device("a", "last")).await;
    assert!(!stage.live.hall().is_changed);
    assert!(stage.heard().await.is_empty());
    // Asked for many times in one POST: answered once.
    let asked = ["42[\"get_active_devices\"]"; 50].join("\u{1e}");
    stage.post("b", &asked).await;
    assert_eq!(count(&stage.heard().await["b"], "active_devices_list"), 1);
}

#[tokio::test]
async fn the_task_tells_changes_by_itself() {
    let mut stage = stage(Limits::default());
    let keeping = tokio::spawn(stage.live.clone().keep());
    stage.enter("a", "viewer").await;
    let waiting = stage.start_get("a");
    stage.post("a", &device("a", "A")).await;
    let said = tokio::time::timeout(Duration::from_secs(5), waiting).await;
    let text = said.unwrap().unwrap().text;
    assert_eq!(count(&text, "active_devices_updated"), 1, "{text}");
    keeping.abort();
}

#[tokio::test]
async fn unsigned_apps_make_room_and_must_join_again_after_leaving() {
    let limits = Limits {
        in_all: 3,
        per_address: 3,
        ..Limits::default()
    };
    let mut stage = stage(limits);
    stage.enter("in", "viewer").await;
    for who in ["old", "young"] {
        stage.open(who, "192.0.2.7").await;
        stage.post(who, "40").await;
    }
    let peer: IpAddr = "192.0.2.8".parse().unwrap();
    // All of them are young.
    assert_eq!(stage.open("early", "192.0.2.8").await.status, 503);
    let later = stage.live.now() + 11_000;
    assert!(stage.live.hall().open(peer, peer, later).is_ok());
    assert!(stage.is_alive("in"));
    assert!(stage.is_alive("old") != stage.is_alive("young"));
    assert!(stage.live.hall().open(peer, peer, later).is_ok());
    assert!(!stage.is_alive("old") && !stage.is_alive("young"));
    // Those two have only just come, and who is signed in stays.
    assert!(stage.live.hall().open(peer, peer, later).is_err());
    assert!(stage.is_alive("in"));

    assert_eq!(stage.post("in", "41").await.0, 200);
    let gone = stage.live.now() + engine::JOIN_WITHIN;
    stage.live.hall().sweep(gone);
    assert!(!stage.is_alive("in"));
}

#[tokio::test]
async fn an_answer_that_is_not_read_ends_the_session_and_frees_it() {
    let mut stage = stage(Limits::default());
    stage.enter("tv", "viewer").await;
    let tv = stage.id("tv");
    let large = format!("4{}", "x".repeat(500_000));
    let parcel = {
        let mut hall = stage.live.hall();
        hall.sessions.push(&tv, large.into());
        match hall.sessions.get(&tv) {
            Got::Now(parcel) => parcel,
            _ => panic!("not answered"),
        }
    };
    let now = stage.live.now();
    stage.live.hall().sweep(now);
    assert!(stage.is_alive("tv"));
    stage.live.hall().sweep(now + 31_000);
    assert!(!stage.is_alive("tv"));
    // The connection is broken off, not ended as if that were all.
    assert!(parcel.collect().await.is_err());
}

#[tokio::test]
async fn a_cast_never_ends_the_session_it_is_for() {
    let limits = Limits {
        queued_packets: 10,
        ..Limits::default()
    };
    let mut stage = stage(limits);
    stage.enter("tv", "viewer").await;
    stage.enter("phone", "other").await;
    stage.post("tv", &device("tv", "TV")).await;
    stage.heard().await;
    for _ in 0..15 {
        assert_eq!(stage.post("phone", &cast("tv", "x")).await.0, 200);
    }
    assert!(stage.is_alive("tv"));
    let heard = stage.heard().await;
    assert_eq!(count(&heard["tv"], "receive_cast_command"), 5);
    // Fetched each time: as many as one app may send.
    for _ in 0..15 {
        stage.post("phone", &cast("tv", "x")).await;
        stage.heard().await;
    }
    stage.post("phone", &cast("tv", "x")).await;
    assert!(stage.heard().await.is_empty());
    let phone = stage.id("phone");
    let hall = &mut stage.live.hall();
    assert_eq!(hall.sessions.seat(&phone).unwrap().casts, MAX_CASTS);
}

#[tokio::test]
async fn a_cast_has_a_size() {
    let mut stage = stage(Limits::default());
    stage.enter("tv", "viewer").await;
    stage.post("tv", &device("tv", "TV")).await;
    stage.heard().await;
    stage.post("tv", &cast("tv", &"x".repeat(MAX_CAST))).await;
    assert!(stage.heard().await.is_empty());
    stage
        .post("tv", &cast("tv", &"x".repeat(MAX_CAST - 200)))
        .await;
    assert_eq!(stage.heard().await.len(), 1);
}

#[tokio::test]
async fn a_device_is_only_taken_over_by_its_own() {
    let mut stage = stage(Limits::default());
    let sign_in =
        |token: &str| format!("42[\"join_user_room\",{{\"token\":\"{{token:{token}}}\"}}]");
    for (who, token, address) in [
        ("tv", "viewer", "192.0.2.1"),
        ("thief", "other", "192.0.2.2"),
        ("guest", "admin", "192.0.2.3"),
        ("phone", "viewer", "192.0.2.4"),
    ] {
        stage.open(who, address).await;
        stage.post(who, "40").await;
        stage.post(who, &sign_in(token)).await;
    }
    stage.post("tv", &device("tv", "TV")).await;
    stage.post("thief", &device("tv", "Thief")).await;
    assert_eq!(stage.live.devices()["devices"], 2);
    // A new name puts it at the end of the list, but it is still the older one.
    stage.post("tv", &device("tv", "TV 2")).await;
    stage.heard().await;
    let told = |heard: HashMap<String, String>| {
        let mut who: Vec<String> = heard.into_keys().collect();
        who.sort();
        who
    };
    // One's own account first, then the older one.
    for (from, to) in [("phone", "tv"), ("guest", "tv"), ("thief", "thief")] {
        stage.post(from, &cast("tv", "x")).await;
        assert_eq!(told(stage.heard().await), [to], "{from}");
    }
    // The same account, elsewhere: the TV after a reconnect.
    stage.post("phone", &device("tv", "TV 3")).await;
    assert_eq!(stage.live.devices()["devices"], 2);
    stage.heard().await;
    stage.post("phone", &cast("tv", "x")).await;
    assert_eq!(told(stage.heard().await), ["phone"]);
    // Another account at the same address: someone else signed in on that TV.
    stage.open("next", "192.0.2.4").await;
    stage.post("next", "40").await;
    stage.post("next", &sign_in("admin2")).await;
    stage.post("next", &device("tv", "TV 4")).await;
    assert_eq!(stage.live.devices()["devices"], 2);
}

#[tokio::test]
async fn the_admin_passwords_rights_end_with_its_token() {
    let mut stage = stage(Limits::default());
    stage.enter("owner", "password").await;
    stage.enter("admin", "admin").await;
    stage.enter("viewer", "viewer").await;
    stage.post("owner", &device("owner", "Owner")).await;
    for (who, token) in [("owner", "password"), ("admin", "admin")] {
        let follow = format!("42[\"start_logging\",{{\"token\":\"{{token:{token}}}\"}}]");
        stage.post(who, &follow).await;
    }
    stage.heard().await;
    let now_s = crate::time::now_ms() / 1000;
    let line = br#"{"room":"logging","event":"server_log","data":1}"#;
    stage.live.hall().expire(now_s + 3000);
    assert!(stage.live.push(line));
    assert_eq!(stage.heard().await.len(), 2);

    stage.live.hall().expire(now_s + 3700);
    assert_eq!(stage.live.devices()["devices"], 0);
    let heard = stage.heard().await;
    assert!(!heard.contains_key("owner"));
    // Accounts stay signed in, the admin's as an admin, who goes on following the log.
    assert!(heard.contains_key("viewer"));
    assert!(stage.live.push(line));
    let heard = stage.heard().await;
    assert_eq!(heard.into_keys().collect::<Vec<_>>(), ["admin"]);
    let admin = stage.id("admin");
    let hall = &mut stage.live.hall();
    assert!(hall.sessions.seat(&admin).unwrap().caller.unwrap().admin);
}

#[tokio::test]
async fn a_banned_address_opens_nothing_new() {
    let origin = "https://a.example";
    let mut stage = Stage::new(&recorded(), vec![origin.into()], Limits::default());
    stage.enter("app", "viewer").await;
    stage.is_banned = true;
    let headers = serde_json::json!({ "origin": origin });
    let said = stage.ask("GET", POLL, &headers, "", "192.0.2.1");
    let said = said.await.unwrap();
    assert_eq!(said.status, 429);
    assert_eq!(said.headers["access-control-allow-origin"], origin);
    assert_eq!(stage.post("app", "3").await.0, 200);
    // An upgrade is refused like any other transport.
    let socket = "?EIO=4&transport=websocket";
    let asked = stage.ask(
        "GET",
        socket,
        &serde_json::json!({ "upgrade": "websocket" }),
        "",
        "192.0.2.1",
    );
    assert_eq!(asked.await.unwrap().status, 400);
}

/// A new password ends what older tokens opened, and lets one from after it in.
#[tokio::test]
async fn sign_ins_that_were_ended_open_nothing() {
    let secret = Secret::from_value(SECRET);
    let now = crate::time::now_ms() / 1000;
    let fields = [("userId", Value::from(1)), ("role", Value::from("user"))];
    let old = secret.sign(&fields, 3600, now - 10);
    let new = secret.sign(&fields, 3600, now + 1);
    let accounts = serde_json::json!([{ "id": 1, "role": "user", "active": true }]);
    let conn = database(&accounts);
    let slot = Arc::new(OnceLock::new());
    assert!(slot.set(secret).is_ok());
    let kept: Arc<Accounts> = Arc::default();
    let of_live = conn.clone();
    let database = Box::new(move || Some(of_live.clone()));
    let live = LiveConnection::with(slot, kept.clone(), database, Vec::new(), Limits::default());
    assert!(live.identify(&old).await.is_some());
    let ended = crate::time::sequelize_date(now * 1000);
    let sql = "UPDATE users SET signInsEndedAt = ?1";
    conn.lock().unwrap().execute(sql, [ended]).unwrap();
    kept.forget(1);
    assert!(live.identify(&old).await.is_none());
    assert!(live.identify(&new).await.is_some());
}
