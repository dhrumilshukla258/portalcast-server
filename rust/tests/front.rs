//! The front door end to end: the real binary, with tests/fake-node.mjs standing in for the
//! Node server. Needs `node` on PATH (or `NODE`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Front {
    child: Child,
    port: u16,
    /// This test's data folder (database, secret.key), removed afterwards.
    data: std::path::PathBuf,
}

impl Drop for Front {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

/// Whether a server listens there. While nobody does, Linux can give the waiting connection the very
/// port it asks for: it is then connected to itself.
fn is_up(port: u16) -> bool {
    TcpStream::connect(("127.0.0.1", port))
        .is_ok_and(|stream| stream.local_addr().ok() != stream.peer_addr().ok())
}

/// A free port, another for each server of this run.
fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    (0..10_000)
        .map(|_| {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            u16::try_from(20_000 + (std::process::id() % 1000 * 64 + n) % 12_000).unwrap()
        })
        .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("a free port")
}

fn start() -> Front {
    start_with(&[])
}

fn start_with(env: &[(&str, &str)]) -> Front {
    start_prepared(env, |_| Stdio::inherit())
}

/// `prepare` is given the data folder before the start, and says where the log goes.
fn start_prepared(env: &[(&str, &str)], prepare: impl FnOnce(&std::path::Path) -> Stdio) -> Front {
    let port = free_port();
    let entry = concat!(env!("CARGO_MANIFEST_DIR"), "/rust/tests/fake-node.mjs");
    // In memory where there is such a place: every server makes a database of its own.
    let memory = std::path::Path::new("/dev/shm");
    let folder = if memory.is_dir() {
        memory.to_path_buf()
    } else {
        std::env::temp_dir()
    };
    let data = folder.join(format!("pc-front-data-{port}"));
    std::fs::create_dir_all(&data).expect("test data folder");
    let log = prepare(&data);
    let child = Command::new(env!("CARGO_BIN_EXE_portalcast"))
        .env("PORT", port.to_string())
        .env(
            "PORTALCAST_NODE",
            std::env::var("NODE").unwrap_or_else(|_| "node".into()),
        )
        .env("PORTALCAST_NODE_ENTRY", entry)
        .env_remove("TLS_CERT_PATH")
        .env_remove("TLS_KEY_PATH")
        .env_remove("TRUSTED_PROXIES")
        // No web app unless a test gives one: the stand-in answers every path.
        .env(
            "PORTALCAST_PUBLIC",
            std::env::temp_dir().join("pc-front-no-web-app"),
        )
        .env("SQLITE_DB_PATH", &data)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .expect("start the front door");
    let front = Front { child, port, data };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !is_up(port) {
        assert!(
            Instant::now() < deadline,
            "the front door did not listen within 60 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    front
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

/// Sends one raw HTTP/1.1 request with `Connection: close` and returns the whole answer.
fn exchange(port: u16, head: &str, body: &str) -> String {
    let mut stream = connect(port);
    let request = format!(
        "{head}Host: localhost\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

fn json_body(answer: &str) -> serde_json::Value {
    let body = answer.split_once("\r\n\r\n").expect("a body").1;
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

#[test]
fn requests_reach_node_with_the_real_address_and_no_forged_one() {
    let front = start();
    let answer = exchange(
        front.port,
        "GET /api/v2/echo?a=1&b=two HTTP/1.1\r\nX-Portalcast-Peer: 10.9.9.9\r\nX-Portalcast-Front: forged\r\nX-Forwarded-For: 198.51.100.7\r\nAuthorization: Bearer abc\r\n",
        "",
    );
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(
        answer.to_ascii_lowercase().contains("x-from: fake-node"),
        "{answer}"
    );
    let echo = json_body(&answer);
    assert_eq!(echo["url"], "/api/v2/echo?a=1&b=two");
    let headers = &echo["headers"];
    assert_eq!(headers["x-portalcast-peer"], "127.0.0.1");
    let token = headers["x-portalcast-front"].as_str().unwrap();
    assert_eq!(token.len(), 64);
    assert_ne!(token, "forged");
    assert_eq!(headers["x-forwarded-for"], "198.51.100.7");
    assert_eq!(headers["authorization"], "Bearer abc");
    assert_eq!(headers["host"], "localhost");
}

#[test]
fn request_bodies_are_forwarded() {
    let front = start();
    let answer = exchange(
        front.port,
        "POST /api/auth/login HTTP/1.1\r\nContent-Type: application/json\r\n",
        "{\"a\":1}",
    );
    let echo = json_body(&answer);
    assert_eq!(echo["method"], "POST");
    assert_eq!(echo["body"], "{\"a\":1}");
}

#[test]
fn responses_stream_as_node_sends_them() {
    let front = start();
    let answer = exchange(front.port, "GET /stream HTTP/1.1\r\n", "");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    for part in ["part1", "part2", "part3"] {
        assert!(answer.contains(part), "{answer}");
    }
}

#[test]
fn websocket_upgrades_become_a_byte_pipe() {
    // The live connection left to Node: its upgrades are the only ones there are.
    let front = start_with(&[("RUST_LEAVE", "sockets")]);
    let mut stream = connect(front.port);
    stream
        .write_all(b"GET /socket.io/?EIO=4&transport=websocket HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
        .unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(head.contains("upgrade: websocket"), "{head}");
    assert!(head.contains("x-peer: 127.0.0.1"), "{head}");
    stream.write_all(b"ping").unwrap();
    let mut echo = [0u8; 4];
    stream.read_exact(&mut echo).unwrap();
    assert_eq!(&echo, b"ping");
}

const LIVE: &str = "/socket.io/?EIO=4&transport=polling";

/// The body of an answer, which must be a 200.
fn live_body(answer: &str) -> &str {
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    answer.split_once("\r\n\r\n").expect("a body").1
}

#[test]
fn the_live_connection_is_held_here() {
    // A fresh secret for this run only.
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("TRUSTED_PROXIES", "private"),
    ]);
    let from = |request: &str, address: &str, body: &str| {
        let head = format!("{request} HTTP/1.1\r\nX-Forwarded-For: {address}\r\n");
        exchange(front.port, &head, body)
    };
    let ask = |request: &str, body: &str| from(request, "203.0.113.9", body);

    // Handshake: no upgrade is offered.
    let hello = ask(&format!("GET {LIVE}"), "");
    let hello: serde_json::Value = serde_json::from_str(&live_body(&hello)[1..]).unwrap();
    assert_eq!(hello["upgrades"], serde_json::json!([]));
    let session = format!("{LIVE}&sid={}", hello["sid"].as_str().unwrap());
    let get = || {
        let answer = ask(&format!("GET {session}"), "");
        live_body(&answer).to_string()
    };
    let post = |body: &str| {
        let answer = ask(&format!("POST {session}"), body);
        assert_eq!(live_body(&answer), "ok");
    };
    post("40");
    assert!(get().starts_with("40{\"sid\":\""));

    // Signed in with the admin password's token: what Node pushes arrives.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let payload = format!(r#"{{"role":"admin","exp":{}}}"#, now.as_secs() + 3600);
    let signed = token(&secret, &payload);
    post(&format!(
        "42[\"register\",{{\"id\":\"tv\",\"name\":\"TV\",\"type\":\"receiver\"}}]\u{1e}42[\"join_user_room\",{{\"token\":\"{signed}\"}}]"
    ));
    // The peer, as in Node, not the forwarded address.
    let told = get();
    assert!(told.contains("\"name\":\"TV\""), "{told}");
    assert!(told.contains("\"ip\":\"127.0.0.1\""), "{told}");
    let pushed = json_body(&ask("GET /test/live", ""));
    assert_eq!(pushed["live"], "rust");
    assert_eq!(pushed["pushed"], 204);
    let devices: serde_json::Value =
        serde_json::from_str(pushed["devices"].as_str().unwrap()).unwrap();
    assert_eq!(devices["devices"], 1);
    assert_eq!(
        get(),
        "42[\"config_changed\",{\"timestamp\":1,\"hash\":\"x\"}]"
    );

    // An upgrade is refused here (the stand-in Node would accept it), however its path is written.
    for path in ["/socket.io/", "/x/../socket.io/"] {
        let mut stream = connect(front.port);
        let upgrade = format!(
            "GET {path}?EIO=4&transport=websocket HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade, close\r\nUpgrade: websocket\r\n\r\n"
        );
        stream.write_all(upgrade.as_bytes()).unwrap();
        let mut answer = [0u8; 12];
        stream.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"HTTP/1.1 400", "{path}");
    }

    // A banned address opens nothing new; what it has goes on.
    ask("GET /test/report?ip=203.0.113.9", "");
    let refused = ask(&format!("GET {LIVE}"), "");
    assert!(refused.starts_with("HTTP/1.1 429"), "{refused}");
    post("3");
    live_body(&from(&format!("GET {LIVE}"), "198.51.100.4", ""));

    // Nothing of it is in the access log, which would show the session's id.
    std::thread::sleep(Duration::from_millis(300));
    let lines = from("GET /api/test/access-log", "198.51.100.4", "");
    assert!(json_body(&lines).is_array());
    assert!(!lines.contains("socket.io"), "{lines}");
}

#[test]
fn the_live_connection_can_be_left_to_node() {
    let front = start_with(&[("RUST_LEAVE", "sockets")]);
    let echo = json_body(&exchange(
        front.port,
        &format!("GET {LIVE} HTTP/1.1\r\n"),
        "",
    ));
    assert_eq!(echo["url"], LIVE);
    let pushed = json_body(&exchange(front.port, "GET /test/live HTTP/1.1\r\n", ""));
    assert_eq!(pushed["live"], "node");
    assert_eq!(pushed["pushed"], 404);
}

#[test]
fn the_gate_marks_hostile_requests_and_bans_after_reported_failures() {
    // Behind a trusted proxy (loopback here), the forwarded address is the client's.
    let front = start_with(&[("TRUSTED_PROXIES", "private")]);
    let get = |path: &str| {
        exchange(
            front.port,
            &format!(
                "GET {path} HTTP/1.1
X-Forwarded-For: 203.0.113.9
"
            ),
            "",
        )
    };

    let echo = json_body(&get("/wp-login.php"));
    assert_eq!(echo["headers"]["x-portalcast-gate"], "suspicious");
    let echo = json_body(&get("/api/v2/movies"));
    assert!(echo["headers"].get("x-portalcast-gate").is_none(), "{echo}");

    // Node reports 20 failed sign-ins from that address (one already counted: the scanner path).
    let answer = get("/test/report?ip=203.0.113.9");
    assert!(
        answer.ends_with("reported 403"),
        "a forged control call must be refused: {answer}"
    );
    let echo = json_body(&get("/api/v2/movies"));
    assert_eq!(echo["headers"]["x-portalcast-gate"], "banned");
    // Bans cover the API only; another address is not affected.
    let echo = json_body(&get("/"));
    assert!(echo["headers"].get("x-portalcast-gate").is_none(), "{echo}");
    let other = exchange(
        front.port,
        "GET /api/v2/movies HTTP/1.1
X-Forwarded-For: 198.51.100.4
",
        "",
    );
    assert!(
        json_body(&other)["headers"]
            .get("x-portalcast-gate")
            .is_none()
    );

    let bans: serde_json::Value = json_body(&get("/test/bans"));
    assert_eq!(bans[0]["ip"], "203.0.113.9");
    assert!(
        bans[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("20 failures in 15 min"),
        "{bans}"
    );
}

#[test]
fn a_client_cannot_send_its_own_gate_decision() {
    let front = start();
    let answer = exchange(
        front.port,
        "GET /api/v2/movies HTTP/1.1
X-Portalcast-Gate: banned
",
        "",
    );
    assert!(
        json_body(&answer)["headers"]
            .get("x-portalcast-gate")
            .is_none()
    );
}

#[test]
fn the_web_app_is_answered_here_and_logged_to_node() {
    let public = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/public");
    let front = start_with(&[("PORTALCAST_PUBLIC", public.to_str().unwrap())]);
    let page = exchange(
        front.port,
        "GET /movies/1?password=secret HTTP/1.1
",
        "",
    );
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("content-security-policy:"), "{page}");
    assert!(page.contains("<div id=\"root\">"), "{page}");
    let file = exchange(
        front.port,
        "GET /assets/index-AbCdEf12.js HTTP/1.1
",
        "",
    );
    assert!(
        file.contains("cache-control: public, max-age=31536000, immutable"),
        "{file}"
    );
    // Node still answers its own routes, missing files and other methods.
    for request in [
        "GET /api/v2/movies HTTP/1.1
",
        "GET /missing.js HTTP/1.1
",
        "POST / HTTP/1.1
",
    ] {
        let echo = json_body(&exchange(front.port, request, ""));
        assert!(
            echo["headers"]["x-portalcast-front"].is_string(),
            "{request}: {echo}"
        );
    }
    // Node logs what the front door answered, password masked.
    let mut lines = serde_json::Value::Null;
    for _ in 0..50 {
        lines = json_body(&exchange(
            front.port,
            "GET /api/test/access-log HTTP/1.1
",
            "",
        ));
        if lines.as_array().is_some_and(|l| l.len() >= 2) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let lines: Vec<&str> = lines
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        lines[0].starts_with("127.0.0.1: GET /movies/1?password=*** --> 200 ("),
        "{lines:?}"
    );
    assert!(
        lines[1].starts_with("127.0.0.1: GET /assets/index-AbCdEf12.js --> 200 ("),
        "{lines:?}"
    );
}

/// Node is told which side asks the provider, in so many words. There is no profile here, so there is no
/// provider either.
#[test]
fn one_side_asks_the_provider() {
    let ask = |front: &Front| {
        let answer = exchange(front.port, "GET /test/provider HTTP/1.1\r\n", "");
        json_body(&answer)
    };
    let said = ask(&start());
    assert_eq!(said["side"], "node");
    assert_eq!(said["took"]["status"], 404);
    assert_eq!(said["asked"]["status"], 404);
    let said = ask(&start_with(&[("PORTALCAST_PROVIDER", "rust")]));
    assert_eq!(said["side"], "rust");
    assert_eq!(said["took"]["text"], r#"{"now":"node","ok":true}"#);
    assert_eq!(said["asked"]["text"], r#"{"down":true}"#);
}

#[test]
fn node_asks_for_the_nightly_backup_and_gets_a_checked_copy() {
    let front = start();
    let folder = front.data.join("backups");
    let request = format!(
        "GET /api/test/backup?folder={} HTTP/1.1\r\n",
        folder.display().to_string().replace('\\', "/")
    );
    let answer = json_body(&exchange(front.port, &request, ""));
    let summary = answer["summary"]
        .as_str()
        .unwrap_or_else(|| panic!("{answer}"));
    assert!(
        summary.contains("checked, 0 old backup(s) removed"),
        "{summary}"
    );
    assert!(folder.join("portalcast-2026-12-04.db").is_file());
}

#[cfg(unix)]
#[test]
fn the_online_lists_are_fetched_here_and_node_hears_which() {
    // As the last run kept them: current ones, so nothing is asked of anyone.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let at = u64::try_from(now.as_millis()).unwrap() - 60_000;
    let chart = serde_json::json!({ "key": "netflix:US", "title": "T", "tmdb": [], "names": [["movie", "N"]] });
    let kept = serde_json::json!({
        "tzOffsetMin": 0,
        "chartCountry": "US",
        "trending": { "at": at, "value": { "movie": [1, 2], "series": [3] } },
        "netflix": { "at": at, "lists": { "US": chart } },
        "countries": {},
        "onAir": null,
    });
    let front = start_prepared(&[("TZ", "UTC")], |data| {
        std::fs::write(data.join("online-lists.json"), kept.to_string()).unwrap();
        Stdio::inherit()
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let told = loop {
        let told = json_body(&exchange(front.port, "GET /test/online HTTP/1.1\r\n", ""));
        if told["stamps"].is_object() {
            break told;
        }
        assert!(Instant::now() < deadline, "{told}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(told["online"], "rust");
    assert_eq!(told["stamps"]["trending"], at.to_string());
    let charts = told["stamps"]["charts"].as_str().unwrap();
    assert!(charts.starts_with(&at.to_string()), "{charts}");
}

#[test]
fn the_online_lists_can_be_left_to_node() {
    let front = start_with(&[("RUST_LEAVE", "online")]);
    let told = json_body(&exchange(front.port, "GET /test/online HTTP/1.1\r\n", ""));
    assert_eq!(told["online"], "node");
    let want = jobs_call(&front, "POST", "/home/want", r#"{"countries":["US"]}"#);
    assert_eq!(want["status"], 404);
}

#[cfg(unix)]
#[test]
fn without_the_saved_settings_node_keeps_the_jobs_and_the_lists() {
    let front = start_prepared(&[("TZ", "UTC")], |data| {
        let text = "this is no database, however long it goes on".repeat(100);
        std::fs::write(data.join("database.db"), text).unwrap();
        Stdio::inherit()
    });
    let told = json_body(&exchange(front.port, "GET /test/online HTTP/1.1\r\n", ""));
    assert_eq!(told["online"], "node");
    assert_eq!(
        jobs_call(&front, "POST", "/jobs/hello", "{}")["jobs"],
        "node"
    );
}

#[cfg(unix)]
#[test]
fn what_only_nodes_env_file_says_leaves_them_to_node() {
    let file = std::env::temp_dir().join(format!("pc-front-env-{}", std::process::id()));
    std::fs::write(&file, "TMDB_API_READ_TOKEN=x\n").unwrap();
    let front = start_with(&[
        ("TZ", "UTC"),
        ("DOTENV_CONFIG_PATH", file.to_str().unwrap()),
    ]);
    let told = json_body(&exchange(front.port, "GET /test/online HTTP/1.1\r\n", ""));
    assert_eq!(told["online"], "node");
    // The jobs do not go by that key.
    assert_eq!(
        jobs_call(&front, "POST", "/jobs/hello", "{}")["jobs"],
        "rust"
    );
    let _ = std::fs::remove_file(file);
}

#[cfg(unix)]
#[test]
fn everything_on_starts_without_a_line_about_a_failure() {
    let front = start_prepared(&[("TZ", "UTC"), ("PORTALCAST_PROVIDER", "rust")], |data| {
        std::fs::File::create(data.join("front.log"))
            .unwrap()
            .into()
    });
    for path in ["/test/online", "/api/v2/movies"] {
        exchange(front.port, &format!("GET {path} HTTP/1.1\r\n"), "");
    }
    std::thread::sleep(Duration::from_secs(3));
    let log = std::fs::read_to_string(front.data.join("front.log")).unwrap();
    assert!(log.contains("front_listening"), "{log}");
    for line in log.lines() {
        // Every line is an event; a panic is none.
        let event: serde_json::Value =
            serde_json::from_str(line).unwrap_or_else(|_| panic!("{line}"));
        let name = event["event"].as_str().unwrap_or("");
        let is_bad = [
            "_failed",
            "_unavailable",
            "_unreadable",
            "_unusable",
            "_left_to_node",
            "_not_told",
        ]
        .iter()
        .any(|end| name.ends_with(end));
        assert!(!is_bad && event.get("error").is_none(), "{line}");
    }
}

/// One of Node's calls about the jobs: who has them, the status and the answer.
fn jobs_call(front: &Front, method: &str, path: &str, body: &str) -> serde_json::Value {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("method", method)
        .append_pair("path", path)
        .append_pair("body", body)
        .finish();
    let request = format!("GET /test/jobs?{query} HTTP/1.1\r\n");
    json_body(&exchange(front.port, &request, ""))
}

#[cfg(unix)]
#[test]
fn the_nightly_jobs_run_here_in_one_queue_with_nodes() {
    let front = start_with(&[("TZ", "UTC")]);
    let call = |method: &str, path: &str, body: &str| jobs_call(&front, method, path, body);
    let hello = call("POST", "/jobs/hello", "{}");
    assert_eq!(hello["jobs"], "rust");
    assert_eq!(hello["said"]["rust"], true);
    let job = |name: &str| {
        let list = call("GET", "/jobs/list", "");
        let items = list["said"]["items"].as_array().unwrap().clone();
        let found = items.into_iter().find(|item| item["name"] == name);
        found.expect("the job")
    };
    assert_eq!(job("backup")["schedule"], "daily at 04:00");

    // Node has the turn: what an admin starts here waits for it.
    let turn = call("POST", "/jobs/turn", r#"{"ticket":7}"#);
    assert_eq!(turn["said"]["granted"], true);
    let started = call("POST", "/jobs/run", r#"{"name":"backup"}"#);
    assert_eq!(started["said"]["started"], true);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(job("backup")["queued"], true);
    call("POST", "/jobs/done", r#"{"ticket":7}"#);
    let ended = |name: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let item = job(name);
            if item["lastEnd"].is_string() {
                return item;
            }
            assert!(Instant::now() < deadline, "{item}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let backup = ended("backup");
    assert!(
        backup["lastResult"].as_str().unwrap().contains("checked"),
        "{backup}"
    );
    let copies = std::fs::read_dir(front.data.join("backups")).unwrap();
    assert_eq!(copies.count(), 1);

    // The integrity job has Node repair its tables, with this start's token.
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF; INSERT INTO content_genres (contentId, value) VALUES ('gone', 'Drama');",
    )
    .unwrap();
    call("POST", "/jobs/run", r#"{"name":"integrity"}"#);
    let integrity = ended("integrity");
    assert_eq!(integrity["lastError"], serde_json::Value::Null);
    let report = call("GET", "/jobs/list", "")["said"]["integrity"].clone();
    assert_eq!(report["repaired"]["orphanTags"], 3, "{integrity}");
    // Anybody else who asks for it is refused.
    let outside = exchange(
        front.port,
        "POST /__front/jobs-repair HTTP/1.1\r\nX-Portalcast-Call: guess\r\n",
        "{}",
    );
    assert!(outside.starts_with("HTTP/1.1 404"), "{outside}");
    let other = call("POST", "/jobs/run", r#"{"name":"people"}"#);
    assert_eq!(other["status"], 404);
}

#[test]
fn the_nightly_jobs_can_be_left_to_node() {
    let front = start_with(&[("RUST_LEAVE", "jobs")]);
    let hello = jobs_call(&front, "POST", "/jobs/hello", "{}");
    assert_eq!(hello["jobs"], "node");
    assert_eq!(hello["said"]["rust"], false);
    let list = jobs_call(&front, "GET", "/jobs/list", "");
    assert_eq!(list["status"], 404);
}

/// An HS256 token as src/auth/jwt.ts signs it.
fn token(secret: &str, payload: &str) -> String {
    use hmac::{KeyInit, Mac};
    fn b64(bytes: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..=chunk.len() {
                out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }
    let signed = format!(
        "{}.{}",
        b64(br#"{"alg":"HS256","typ":"JWT"}"#),
        b64(payload.as_bytes())
    );
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(signed.as_bytes());
    format!("{signed}.{}", b64(&mac.finalize().into_bytes()))
}

#[test]
fn the_route_gate_decides_with_the_live_account() {
    // A fresh secret for this run only.
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let secret = secret.as_str();
    let front = start_with(&[("JWT_SECRET", secret)]);
    // The schema is set up before Node starts: the users table is there.
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch(
        "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES
           (1, 'a@example.com', 'admin', 1, '', ''), (2, 'u@example.com', 'user', 1, '', ''), (3, 'd@example.com', 'user', 0, '', '');",
    )
    .unwrap();
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let bearer = |id: u32, role: &str| {
        format!(
            "Authorization: Bearer {}\r\n",
            token(
                secret,
                &format!(r#"{{"userId":{id},"role":"{role}","exp":{exp}}}"#)
            )
        )
    };
    let access = |request: String| {
        let echo = json_body(&exchange(front.port, &request, ""));
        (
            echo["headers"]["x-portalcast-access"]
                .as_str()
                .map(String::from),
            echo["headers"]["x-portalcast-role"]
                .as_str()
                .map(String::from),
        )
    };
    assert_eq!(
        access("GET /api/v2/movies HTTP/1.1\r\n".into())
            .0
            .as_deref(),
        Some("unauthorized")
    );
    assert_eq!(
        access("GET /api/auth/x HTTP/1.1\r\n".into()).0.as_deref(),
        Some("open")
    );
    assert_eq!(
        access(format!(
            "GET /api/v2/movies HTTP/1.1\r\n{}",
            bearer(1, "admin")
        )),
        (Some("allowed".into()), Some("admin".into()))
    );
    // A user's token claiming admin gets the account's role, and a change needs admin.
    assert_eq!(
        access(format!(
            "GET /api/v2/movies HTTP/1.1\r\n{}",
            bearer(2, "admin")
        )),
        (Some("allowed".into()), Some("user".into()))
    );
    assert_eq!(
        access(format!("POST /api/v2/x HTTP/1.1\r\n{}", bearer(2, "user")))
            .0
            .as_deref(),
        Some("forbidden")
    );
    assert_eq!(
        access(format!(
            "GET /api/v2/movies HTTP/1.1\r\n{}",
            bearer(3, "user")
        ))
        .0
        .as_deref(),
        Some("unauthorized")
    );
    // A client cannot send its own decision; preflights are left to Node.
    assert_eq!(
        access("GET /api/v2/movies HTTP/1.1\r\nX-Portalcast-Access: allowed\r\nX-Portalcast-Role: admin\r\n".into()),
        (Some("unauthorized".into()), None)
    );
    assert_eq!(
        access("OPTIONS /api/v2/movies HTTP/1.1\r\n".into()),
        (None, None)
    );
}

#[test]
fn the_sign_in_routes_are_answered_here_with_nodes_stamp() {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let secret = secret.as_str();
    let front = start_with(&[("JWT_SECRET", secret)]);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.com', 'user', 1, '', '');").unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let refresh = token(
        secret,
        &format!(
            r#"{{"userId":1,"type":"refresh","jti":"j1","fam":"famA","exp":{}}}"#,
            now + 86400
        ),
    );
    let hash = {
        use sha2::Digest;
        sha2::Sha256::digest(refresh.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    conn.execute(
        "INSERT INTO refresh_tokens (tokenHash, userId, family, expiresAt, createdAt, updatedAt) VALUES (?1, 1, 'famA', '2099-01-01 00:00:00.000 +00:00', '', '')",
        [&hash],
    )
    .unwrap();
    let post = |path: &str, extra: &str, body: &str| {
        exchange(
            front.port,
            &format!("POST {path} HTTP/1.1\r\nContent-Type: application/json\r\n{extra}"),
            body,
        )
    };
    // Before Node's stamp has arrived, Node answers.
    assert!(post("/api/auth/logout", "", "{}").contains("x-from: fake-node"));
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );

    // What the sign-in page asks: answered here, signed out or in; with a query, Node.
    for (path, starts) in [
        ("/api/auth/google/client-id", r#"{"clientId":"#),
        ("/api/auth/jellyfin/enabled", r#"{"enabled":false}"#),
        ("/api/auth/setup/status", r#"{"needsSetup":"#),
    ] {
        let answer = exchange(front.port, &format!("GET {path} HTTP/1.1\r\n"), "");
        assert!(
            answer.starts_with("HTTP/1.1 200") && !answer.contains("x-from: fake-node"),
            "{answer}"
        );
        assert!(
            answer.contains("x-catalog-version: boot.7.0.0.1"),
            "{answer}"
        );
        assert!(
            answer.split_once("\r\n\r\n").unwrap().1.starts_with(starts),
            "{answer}"
        );
        let odd = exchange(front.port, &format!("GET {path}?x=1 HTTP/1.1\r\n"), "");
        assert!(odd.contains("x-from: fake-node"), "{odd}");
    }

    let answer = post(
        "/api/auth/refresh",
        "Origin: https://app.example.org\r\n",
        &format!(r#"{{"refreshToken":"{refresh}"}}"#),
    );
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(!answer.contains("x-from: fake-node"), "{answer}");
    for header in [
        "x-iptv: online",
        "x-catalog-version: boot.7.0.0.1",
        "x-home-version: boot.7.0.0.1.3",
        "access-control-allow-origin: https://app.example.org",
        "content-type: application/json; charset=utf-8",
    ] {
        assert!(answer.contains(header), "{header}: {answer}");
    }
    let tokens = json_body(&answer);
    let next = tokens["refreshToken"].as_str().unwrap().to_string();
    assert!(tokens["accessToken"].as_str().unwrap().split('.').count() == 3);
    let reason: Option<String> = conn
        .query_row(
            "SELECT revokedReason FROM refresh_tokens WHERE tokenHash = ?1",
            [&hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(reason.as_deref(), Some("rotated"));
    // The same token again, half a minute and more after its rotation, is a replay: refused, and recorded.
    conn.execute(
        "UPDATE refresh_tokens SET revokedAt = '2020-01-01 00:00:00.000 +00:00' WHERE tokenHash = ?1",
        [&hash],
    )
    .unwrap();
    assert!(
        post(
            "/api/auth/refresh",
            "",
            &format!(r#"{{"refreshToken":"{refresh}"}}"#)
        )
        .starts_with("HTTP/1.1 401")
    );

    // A signed-in caller is answered here with their own Home version (the stamp's parts).
    let access = tokens["accessToken"].as_str().unwrap();
    let signed_in = post(
        "/api/auth/logout",
        &format!("Authorization: Bearer {access}\r\n"),
        "{}",
    );
    assert!(!signed_in.contains("x-from: fake-node"), "{signed_in}");
    assert!(
        signed_in.contains("x-home-version: boot.7.0.0.1.2.5.0.1.0.20426.1.c"),
        "{signed_in}"
    );
    // Left to Node: a body hapi reads otherwise.
    assert!(post("/api/auth/logout", "", "[1]").contains("x-from: fake-node"));
    assert!(post("/api/auth/logout", "", r#"{"__proto__":{}}"#).contains("x-from: fake-node"));
    assert!(
        exchange(
            front.port,
            "POST /api/auth/logout HTTP/1.1\r\nContent-Type: text/plain\r\n",
            "x"
        )
        .contains("x-from: fake-node")
    );

    let out = post(
        "/api/auth/logout",
        "",
        &format!(r#"{{"refreshToken":"{next}"}}"#),
    );
    assert_eq!(json_body(&out), serde_json::json!({ "success": true }));
    assert!(!out.contains("x-from: fake-node"));
    let open: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM refresh_tokens WHERE revokedAt IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(open, 0);
}

#[test]
fn password_sign_in_is_answered_here() {
    use hmac::{KeyInit, Mac};
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    // A stored hash as password.ts writes it ("iterations$hex"), at a low count for the test.
    let salt = "e2e-salt";
    let pbkdf2 = |password: &str, n: u32| {
        let prf = hmac::Hmac::<sha2::Sha512>::new_from_slice(password.as_bytes()).unwrap();
        let mut m = prf.clone();
        m.update(salt.as_bytes());
        m.update(&1u32.to_be_bytes());
        let mut u: Vec<u8> = m.finalize().into_bytes().to_vec();
        let mut out = u.clone();
        for _ in 1..n {
            let mut m = prf.clone();
            m.update(&u);
            u = m.finalize().into_bytes().to_vec();
            out.iter_mut().zip(&u).for_each(|(o, x)| *o ^= x);
        }
        out.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute(
        "INSERT INTO users (id, email, name, role, isActive, passwordHash, salt, createdAt, updatedAt) VALUES (1, 'a@example.com', 'A', 'user', 1, ?1, ?2, '', '')",
        [format!("1500${}", pbkdf2("e2e password", 1500)), salt.to_string()],
    )
    .unwrap();
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    let login = |body: &str| {
        exchange(
            front.port,
            "POST /api/auth/login HTTP/1.1\r\nContent-Type: application/json\r\n",
            body,
        )
    };

    let wrong = login(r#"{"email":"a@example.com","password":"nope"}"#);
    assert!(
        wrong.starts_with("HTTP/1.1 401") && !wrong.contains("x-from: fake-node"),
        "{wrong}"
    );
    let right = login(r#"{"email":" A@Example.com ","password":"e2e password","clientType":"tv"}"#);
    assert!(
        right.starts_with("HTTP/1.1 200") && !right.contains("x-from: fake-node"),
        "{right}"
    );
    assert!(right.contains("x-iptv: online"));
    let answer = json_body(&right);
    assert_eq!(
        answer["user"],
        serde_json::json!({ "id": 1, "email": "a@example.com", "name": "A", "role": "user", "avatarUrl": null })
    );
    let (client, last): (String, Option<String>) = conn
        .query_row("SELECT t.clientType, u.lastLogin FROM refresh_tokens t JOIN users u ON u.id = t.userId", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(client, "tv");
    assert!(last.is_some());
    // The new session refreshes here too.
    let refreshed = exchange(
        front.port,
        "POST /api/auth/refresh HTTP/1.1\r\nContent-Type: application/json\r\n",
        &format!(
            r#"{{"refreshToken":"{}"}}"#,
            answer["refreshToken"].as_str().unwrap()
        ),
    );
    assert!(refreshed.starts_with("HTTP/1.1 200"), "{refreshed}");
    // A non-ASCII email is left to Node.
    assert!(login(r#"{"email":"ä@example.com","password":"x"}"#).contains("x-from: fake-node"));
}

#[test]
fn the_tv_pairing_poll_is_answered_here() {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute(
        "INSERT INTO users (id, email, name, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.com', 'A', 'user', 1, '', '')",
        [],
    )
    .unwrap();
    let soon = portalcast_date(60_000);
    for (code, status, user) in [
        ("waiting", "pending", None),
        ("approved", "authorized", Some(1)),
    ] {
        conn.execute(
            "INSERT INTO device_codes (deviceCode, userCode, userId, status, expiresAt, createdAt, updatedAt) VALUES (?1, 'ABCDEF', ?2, ?3, ?4, '', '')",
            rusqlite::params![code, user, status, soon],
        )
        .unwrap();
    }
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    let poll = |code: &str| {
        exchange(
            front.port,
            "POST /api/auth/device/poll HTTP/1.1\r\nContent-Type: application/json\r\n",
            &format!(r#"{{"deviceCode":"{code}"}}"#),
        )
    };
    let waiting = poll("waiting");
    assert!(
        waiting.starts_with("HTTP/1.1 200") && !waiting.contains("x-from: fake-node"),
        "{waiting}"
    );
    assert_eq!(
        json_body(&waiting),
        serde_json::json!({ "status": "pending" })
    );
    let approved = poll("approved");
    assert!(!approved.contains("x-from: fake-node"), "{approved}");
    let answer = json_body(&approved);
    assert_eq!(answer["status"], "authorized");
    assert!(answer["accessToken"].is_string() && answer["refreshToken"].is_string());
    // The code is used up; the TV's session is a TV one.
    assert_eq!(
        json_body(&poll("approved")),
        serde_json::json!({ "status": "expired" })
    );
    let client: String = conn
        .query_row("SELECT clientType FROM refresh_tokens", [], |r| r.get(0))
        .unwrap();
    assert_eq!(client, "tv");
}

/// A date as Sequelize writes it, this many milliseconds from now.
fn portalcast_date(from_now_ms: u64) -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + from_now_ms;
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:03} +00:00",
        rem / 3600,
        rem / 60 % 60,
        rem % 60,
        ms % 1000
    )
}

#[test]
fn a_tv_gets_its_pairing_code_here() {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("PUBLIC_BASE_URL", "https://tv.example.org/"),
    ]);
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    // As the TV app sends it: no body, no content type.
    let got = exchange(
        front.port,
        "POST /api/auth/device/code HTTP/1.1\r\nContent-Length: 0\r\n",
        "",
    );
    assert!(
        got.starts_with("HTTP/1.1 200") && !got.contains("x-from: fake-node"),
        "{got}"
    );
    let answer = json_body(&got);
    let code = answer["userCode"].as_str().unwrap();
    assert_eq!(
        answer["verificationUrl"],
        format!("https://tv.example.org/#/verify?code={code}")
    );
    assert_eq!(answer["expiresIn"], 300);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    let (stored, status): (String, String) = conn
        .query_row(
            "SELECT userCode, status FROM device_codes WHERE deviceCode = ?1",
            [answer["deviceCode"].as_str().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (stored, status.as_str()),
        (code.replace('-', ""), "pending")
    );
    // The TV's next poll is answered here too.
    let poll = exchange(
        front.port,
        "POST /api/auth/device/poll HTTP/1.1\r\nContent-Type: application/json\r\n",
        &format!(
            r#"{{"deviceCode":"{}"}}"#,
            answer["deviceCode"].as_str().unwrap()
        ),
    );
    assert_eq!(json_body(&poll), serde_json::json!({ "status": "pending" }));
    // A signed-in viewer approves it here, and the TV's
    // next poll gets its tokens.
    let approve = |authorization: &str| {
        exchange(
            front.port,
            &format!(
                "POST /api/auth/device/authorize HTTP/1.1\r\nContent-Type: application/json\r\n{authorization}"
            ),
            &format!(r#"{{"userCode":"{}"}}"#, code.to_lowercase()),
        )
    };
    // Without a valid token: Node answers.
    assert!(approve("").contains("x-from: fake-node"));
    conn.execute_batch("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.com', 'user', 1, '', '');").unwrap();
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    let access = token(
        &secret,
        &format!(r#"{{"userId":1,"role":"user","exp":{exp}}}"#),
    );
    let approved = approve(&format!("Authorization: Bearer {access}\r\n"));
    assert!(
        approved.starts_with("HTTP/1.1 200") && !approved.contains("x-from: fake-node"),
        "{approved}"
    );
    assert!(
        approved.contains("x-home-version: boot.7.0.0.1.2.5.0.1.0.20426.1.c"),
        "{approved}"
    );
    assert_eq!(json_body(&approved)["success"], true);
    let poll = exchange(
        front.port,
        "POST /api/auth/device/poll HTTP/1.1\r\nContent-Type: application/json\r\n",
        &format!(
            r#"{{"deviceCode":"{}"}}"#,
            answer["deviceCode"].as_str().unwrap()
        ),
    );
    let polled = json_body(&poll);
    assert_eq!(polled["status"], "authorized", "{poll}");
    assert!(polled["accessToken"].is_string(), "{poll}");
    // Their profile is answered here too (GET), with their own Home version.
    conn.execute_batch(
        r#"UPDATE users SET name = 'A', preferences = '{"b":1,"2":[1]}' WHERE id = 1;"#,
    )
    .unwrap();
    let profile = exchange(
        front.port,
        &format!("GET /api/user/profile HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(
        profile.starts_with("HTTP/1.1 200") && !profile.contains("x-from: fake-node"),
        "{profile}"
    );
    assert!(
        profile.contains("x-home-version: boot.7.0.0.1.2.5.0.1.0.20426.1.c"),
        "{profile}"
    );
    assert!(profile.contains("cache-control: no-cache"), "{profile}");
    assert_eq!(
        profile.split_once("\r\n\r\n").unwrap().1,
        r#"{"id":1,"email":"a@example.com","name":"A","role":"user","avatarUrl":null,"preferences":{"2":[1],"b":1}}"#
    );
    // The Movies category list: answered here with Node's caching, and a 304 when unchanged.
    conn.execute_batch(
        "INSERT INTO config_profiles (id, name, isActive, createdAt, updatedAt) VALUES (1, 'P', 1, '', '');
         INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES ('1_movie_5', 'Action', 1, 'action', 0, 'movie', 1, 'c', 'u');",
    )
    .unwrap();
    let groups = exchange(
        front.port,
        &format!("GET /api/v2/movie-groups HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(
        groups.starts_with("HTTP/1.1 200") && !groups.contains("x-from: fake-node"),
        "{groups}"
    );
    assert!(
        groups.contains("cache-control: private, max-age=600, must-revalidate"),
        "{groups}"
    );
    assert!(
        groups.ends_with(r#""data":[{"id":"5","title":"Action","number":1,"alias":"action","censored":0,"type":"movie","profileId":1,"createdAt":"c","updatedAt":"u"}],"errors":false,"isPortal":true}"#),
        "{groups}"
    );
    let etag = groups
        .lines()
        .find_map(|l| l.strip_prefix("etag: "))
        .unwrap()
        .to_string();
    let unchanged = exchange(
        front.port,
        &format!(
            "GET /api/v2/movie-groups HTTP/1.1\r\nAuthorization: Bearer {access}\r\nIf-None-Match: {etag}\r\n"
        ),
        "",
    );
    assert!(unchanged.starts_with("HTTP/1.1 304"), "{unchanged}");
    // No categories yet: Node (it redirects to the refresh).
    let none = exchange(
        front.port,
        &format!("GET /api/v2/series-groups HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(none.contains("x-from: fake-node"), "{none}");
    // The Live TV groups: a bare list, cached the same way; `?all=true` stays with Node.
    conn.execute_batch(
        "INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES ('1_channel_3', 'News', 2, 'news', 0, 'channel', 1, 'c', 'u');",
    )
    .unwrap();
    let live = exchange(
        front.port,
        &format!("GET /api/v2/groups HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(
        live.starts_with("HTTP/1.1 200") && !live.contains("x-from: fake-node"),
        "{live}"
    );
    assert!(
        live.contains("cache-control: private, max-age=600, must-revalidate"),
        "{live}"
    );
    assert!(
        live.ends_with(r#"[{"id":"3","title":"News","number":2,"alias":"news","censored":0,"type":"channel","profileId":1,"createdAt":"c","updatedAt":"u"}]"#),
        "{live}"
    );
    let all = exchange(
        front.port,
        &format!("GET /api/v2/groups?all=true HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(all.contains("x-from: fake-node"), "{all}");
    // "All Series": from Node's snapshot file once it is there; a search stays with Node.
    conn.execute_batch(
        "CREATE TABLE catalog_changes (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT NOT NULL, key TEXT NOT NULL, at INTEGER NOT NULL, UNIQUE (tbl, key));
         INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES ('1_series_20', 'Drama', 1, 'drama', 0, 'series', 1, 'c', 'u');",
    )
    .unwrap();
    let ask = |query: &str| {
        exchange(
            front.port,
            &format!("GET /api/v2/series?{query} HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
            "",
        )
    };
    let before = ask("category=*&page=2");
    assert!(before.contains("x-from: fake-node"), "{before}");
    let recorded =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/catalog-route");
    std::fs::create_dir_all(front.data.join("catalog")).unwrap();
    for file in std::fs::read_dir(recorded).unwrap().flatten() {
        std::fs::copy(
            file.path(),
            front.data.join("catalog").join(file.file_name()),
        )
        .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut series = ask("category=*&page=2");
    while series.contains("x-from: fake-node") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        series = ask("category=*&page=2");
    }
    assert!(!series.contains("x-from: fake-node"), "{series}");
    assert!(
        series.contains("cache-control: private, max-age=60, must-revalidate"),
        "{series}"
    );
    let page = json_body(&series);
    assert_eq!(page["total_items"], 16, "{series}");
    assert_eq!(page["data"][0]["name"], "Show 115", "{series}");
    assert!(
        page["data"][0]["screenshot_uri"]
            .as_str()
            .unwrap()
            .starts_with("https://tv.example.org/api/images/proxy?"),
        "{series}"
    );
    let year = ask("category=*&page=2&v=boot.7.0.0.1");
    assert!(
        year.contains("cache-control: private, max-age=31536000, immutable"),
        "{year}"
    );
    let search = ask("category=*&search=show%20103");
    assert!(!search.contains("x-from: fake-node"), "{search}");
    assert_eq!(
        json_body(&search)["data"][0]["name"],
        "Show 103",
        "{search}"
    );
    let season = ask("category=*&movieId=101");
    assert!(season.contains("x-from: fake-node"), "{season}");
    // A title's details come from the database, not from Node.
    conn.execute_batch(
        "INSERT INTO content_meta (id, type, tagline, runtime, createdAt, updatedAt) VALUES ('movie_7', 'movie', 'A line', 95, 'c', 'u');",
    )
    .unwrap();
    let details = |query: &str| {
        exchange(
            front.port,
            &format!(
                "GET /api/v2/discover/details?{query} HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"
            ),
            "",
        )
    };
    let found = details("id=movie_7");
    assert!(!found.contains("x-from: fake-node"), "{found}");
    assert!(
        found.contains("cache-control: private, max-age=600, must-revalidate"),
        "{found}"
    );
    let title = json_body(&found);
    assert_eq!(title["id"], "movie_7", "{found}");
    assert_eq!(title["tagline"], "A line", "{found}");
    assert_eq!(title["runtime"], 95, "{found}");
    let unknown = details("type=series&raw=404");
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");
    assert!(!unknown.contains("x-from: fake-node"), "{unknown}");
    let bad = details("id=bad");
    assert!(bad.contains("x-from: fake-node"), "{bad}");
    // Discover: answered here once its index is made, in the background.
    let signed = |method: &str, path: &str| {
        exchange(
            front.port,
            &format!("{method} {path} HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
            "",
        )
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut browse = signed("GET", "/api/v2/discover/browse?page=1");
    while browse.contains("x-from: fake-node") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        browse = signed("GET", "/api/v2/discover/browse?page=1");
    }
    assert!(!browse.contains("x-from: fake-node"), "{browse}");
    assert!(browse.contains("max-age=60, must-revalidate"), "{browse}");
    assert!(json_body(&browse)["data"].is_array(), "{browse}");
    // My List: added, listed (never kept by the app), removed.
    let add = signed("PUT", "/api/user/list/movie_7");
    assert_eq!(json_body(&add)["added"], true, "{add}");
    let ids = signed("GET", "/api/user/list/ids");
    assert_eq!(json_body(&ids)["ids"][0], "movie_7", "{ids}");
    assert!(ids.contains("cache-control: private, no-store"), "{ids}");
    let gone = signed("DELETE", "/api/user/list/movie_7");
    assert_eq!(json_body(&gone)["removed"], true, "{gone}");
    let bad = signed("PUT", "/api/user/list/nothing");
    assert!(bad.contains("x-from: fake-node"), "{bad}");
    // Home: its online lists are asked for here; without a TMDB key there are none, and the rest stands.
    let home = signed("GET", "/api/v2/home");
    assert!(!home.contains("x-from: fake-node"), "{home}");
    assert!(json_body(&home)["rows"].is_array(), "{home}");
    // Watch progress: Node's while its stamp has no parts, then written here, and the answer
    // already carries the viewer's new Home version.
    let save = || {
        exchange(
            front.port,
            &format!(
                "PUT /api/user/progress HTTP/1.1\r\nAuthorization: Bearer {access}\r\nContent-Type: application/json\r\nX-Portalcast-Call: forged\r\n"
            ),
            r#"{"mediaId":"movie_7","progress":12,"completed":false,"meta":{"type":"movie","progressPercent":30}}"#,
        )
    };
    let older = save();
    assert!(older.contains("x-from: fake-node"), "{older}");
    assert_eq!(
        json_body(&exchange(
            front.port,
            "GET /test/stamp-parts HTTP/1.1\r\n",
            ""
        ))["status"],
        204
    );
    let saved = save();
    assert!(
        saved.starts_with("HTTP/1.1 200") && !saved.contains("x-from: fake-node"),
        "{saved}"
    );
    assert!(
        saved.contains("x-home-version: boot.7.0.0.1.2.6."),
        "{saved}"
    );
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM user_progress WHERE userId = 1 AND mediaId = 'movie_7'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
    // With a query, or signed out: Node.
    let odd = exchange(
        front.port,
        &format!("GET /api/user/profile?x=1 HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(odd.contains("x-from: fake-node"), "{odd}");
    // The same code again: already used.
    let again = approve(&format!("Authorization: Bearer {access}\r\n"));
    assert!(again.starts_with("HTTP/1.1 400"), "{again}");
    // A body that is not JSON goes to Node.
    let odd = exchange(
        front.port,
        "POST /api/auth/device/code HTTP/1.1\r\nContent-Type: text/plain\r\n",
        "hello",
    );
    assert!(odd.contains("x-from: fake-node"), "{odd}");
}

#[test]
fn without_a_public_address_node_makes_the_pairing_code() {
    let front = start_with(&[("JWT_SECRET", "e2e-only-no-public-url-0123456789abcdef")]);
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    let got = exchange(
        front.port,
        "POST /api/auth/device/code HTTP/1.1\r\nContent-Length: 0\r\n",
        "",
    );
    assert!(got.contains("x-from: fake-node"), "{got}");
}

#[test]
fn jellyfin_sign_in_is_answered_here() {
    use std::io::{Read, Write};
    // A stand-in Jellyfin: one sign-in, answered as Jellyfin answers it.
    let jellyfin = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let jellyfin_port = jellyfin.local_addr().unwrap().port();
    let asked = std::thread::spawn(move || {
        let (mut stream, _) = jellyfin.accept().unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap();
            seen.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&seen).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let length: usize = text
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                if seen.len() >= end + 4 + length {
                    break;
                }
            }
        }
        let body = r#"{"User":{"Id":"0123456789abcdef0123456789abcdef","Name":"Jelly","Policy":{"IsAdministrator":false,"IsDisabled":false}},"AccessToken":"jf-token"}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        String::from_utf8(seen).unwrap()
    });

    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    for (key, value) in [
        ("jellyfinSignIn", serde_json::json!(true)),
        (
            "jellyfinUrl",
            serde_json::json!(format!("http://127.0.0.1:{jellyfin_port}/")),
        ),
        ("jellyfinApiKey", serde_json::json!("an-api-key")),
        ("jellyfinNewUsers", serde_json::json!("allow")),
    ] {
        conn.execute(
            "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, '', '')",
            [
                format!("setting:{key}"),
                serde_json::json!({ "v": value }).to_string(),
            ],
        )
        .unwrap();
    }
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    assert_eq!(
        json_body(&exchange(
            front.port,
            "GET /test/settings-changed HTTP/1.1\r\n",
            ""
        ))["status"],
        204
    );
    let sign_in = || {
        exchange(
            front.port,
            "POST /api/auth/jellyfin HTTP/1.1\r\nContent-Type: application/json\r\n",
            r#"{"username":" jelly ","password":"pw","clientType":"tv"}"#,
        )
    };
    // The settings are read again in the background.
    let mut got = sign_in();
    for _ in 0..40 {
        if !got.contains("not turned on") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        got = sign_in();
    }
    assert!(
        got.starts_with("HTTP/1.1 200") && !got.contains("x-from: fake-node"),
        "{got}"
    );
    let answer = json_body(&got);
    assert_eq!(
        answer["user"]["email"],
        "0123456789abcdef0123456789abcdef@jellyfin.invalid"
    );
    assert_eq!(answer["user"]["name"], "Jelly");
    let sent = asked.join().unwrap();
    assert!(
        sent.starts_with("POST /Users/AuthenticateByName HTTP/1.1"),
        "{sent}"
    );
    assert!(
        sent.ends_with(r#"{"Username":"jelly","Pw":"pw"}"#),
        "{sent}"
    );
    let (client, stored): (String, String) = conn
        .query_row("SELECT t.clientType, u.jellyfinTokenEnc FROM refresh_tokens t JOIN users u ON u.id = t.userId", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(client, "tv");
    // Stored encrypted, never as given.
    assert!(!stored.contains("jf-token"));
}

/// A mail relay at home: no encryption, no sign-in. Each conversation comes whole, its lines ended
/// with CR LF.
fn mail_relay() -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::{BufRead, BufReader};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let lines = BufReader::new(stream.try_clone().unwrap()).lines();
            stream.write_all(b"220 relay\r\n").unwrap();
            let mut heard = String::new();
            let mut in_letter = false;
            for line in lines {
                let Ok(line) = line else { break };
                heard.push_str(&line);
                heard.push_str("\r\n");
                if in_letter && line != "." {
                    continue;
                }
                in_letter = line == "DATA";
                let answer = match line.as_str() {
                    "DATA" => "354 go on",
                    "QUIT" => "221 bye",
                    _ => "250 fine",
                };
                if write!(stream, "{answer}\r\n").is_err() || line == "QUIT" {
                    break;
                }
            }
            if send.send(heard).is_err() {
                return;
            }
        }
    });
    (port, receive)
}

/// The next letter, its body as it reads.
fn next_letter(letters: &std::sync::mpsc::Receiver<String>) -> String {
    let letter = letters
        .recv_timeout(Duration::from_secs(20))
        .expect("a letter");
    letter.replace("=\r\n", "").replace("=3D", "=")
}

fn random_text() -> String {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn post_json(front: &Front, path: &str, extra: &str, body: serde_json::Value) -> String {
    let head = format!("POST {path} HTTP/1.1\r\nContent-Type: application/json\r\n{extra}");
    exchange(front.port, &head, &body.to_string())
}

fn stamped(front: &Front) {
    let stamp = exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", "");
    assert_eq!(json_body(&stamp)["status"], 204);
}

#[test]
fn accounts_are_made_and_passwords_set_here() {
    use serde_json::json;
    let (port, letters) = mail_relay();
    let (secret, admin_password) = (random_text(), random_text());
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("ADMIN_PASSWORD", admin_password.as_str()),
        ("ADMIN_EMAIL", "boss@example.org; second@example.org"),
        ("SMTP_HOST", "127.0.0.1"),
        ("SMTP_PORT", port.as_str()),
        ("SMTP_USER", ""),
        ("SMTP_PASS", ""),
        ("SMTP_FROM", "TV <tv@example.org>"),
        ("PUBLIC_BASE_URL", ""),
    ]);
    stamped(&front);
    let ours = |answer: &str, code: u16| {
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {code}"))
                && !answer.contains("x-from: fake-node"),
            "{answer}"
        );
    };

    // A sign-up: each admin hears of it. The same address again: the same answer, and no more letters.
    let person = json!({ "email": "New@example.org", "name": "N", "password": "Right-horse9" });
    let first = post_json(&front, "/api/auth/signup", "", person.clone());
    ours(&first, 200);
    let mut told: Vec<String> = (0..2)
        .map(|_| {
            let letter = next_letter(&letters);
            assert!(letter.contains("Email: new@example.org"), "{letter}");
            let to = letter.lines().find(|line| line.starts_with("RCPT"));
            to.unwrap().to_string()
        })
        .collect();
    told.sort();
    assert_eq!(
        told,
        ["RCPT TO:<boss@example.org>", "RCPT TO:<second@example.org>"]
    );
    let again = post_json(&front, "/api/auth/signup", "", person);
    ours(&again, 200);
    assert_eq!(json_body(&again), json_body(&first));

    // A new password by mail. The letter names no address of the request's.
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    let changed = conn.execute("UPDATE users SET isActive = 1", []).unwrap();
    assert_eq!(changed, 1);
    let elsewhere = "X-Forwarded-Host: elsewhere.example\r\nX-Forwarded-Proto: https\r\n";
    let email = json!({ "email": "new@example.org" });
    let asked = post_json(&front, "/api/auth/forgot-password", elsewhere, email);
    ours(&asked, 200);
    let letter = next_letter(&letters);
    assert!(letter.contains("RCPT TO:<new@example.org>"), "{letter}");
    assert!(
        !letter.contains("elsewhere") && !letter.contains("://"),
        "{letter}"
    );
    let token = letter
        .split_once("/#/reset-password?token=")
        .map(|(_, rest)| &rest[..64])
        .unwrap();
    let reset = json!({ "token": token, "password": "Other-horse8" });
    let done = post_json(&front, "/api/auth/reset-password", "", reset.clone());
    ours(&done, 200);
    let used = post_json(&front, "/api/auth/reset-password", "", reset);
    ours(&used, 400);
    let login = |password: &str| {
        let body = json!({ "email": "new@example.org", "password": password });
        post_json(&front, "/api/auth/login", "", body)
    };
    ours(&login("Right-horse9"), 401);
    ours(&login("Other-horse8"), 200);

    // The admin password; a wrong one is recorded.
    let admin = |password: &str| {
        let body = json!({ "password": password });
        post_json(&front, "/api/auth/admin", "", body)
    };
    ours(&admin("wrong"), 401);
    let right = admin(&admin_password);
    ours(&right, 200);
    assert_eq!(json_body(&right)["success"], true);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let recorded: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM security_events WHERE kind = 'login_failed' AND path = '/api/auth/admin' AND detail = 'admin password'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if recorded == 1 {
            break;
        }
        assert!(Instant::now() < deadline, "{recorded} events");
        std::thread::sleep(Duration::from_millis(100));
    }

    // Two sign-ups so far; past the fifth they are too many.
    for _ in 0..3 {
        ours(&post_json(&front, "/api/auth/signup", "", json!({})), 400);
    }
    let sixth = json_body(&post_json(&front, "/api/auth/signup", "", json!({})));
    assert_eq!(sixth["headers"]["x-portalcast-gate"], "throttled");
}

#[test]
fn the_first_set_up_is_answered_here() {
    use serde_json::json;
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("ADMIN_PASSWORD", ""),
        ("ADMIN_EMAIL", ""),
    ]);
    stamped(&front);
    let body = json!({ "email": "boss@example.org", "name": "Boss", "password": "ten letters" });
    let done = post_json(&front, "/api/auth/setup", "", body.clone());
    assert!(
        done.starts_with("HTTP/1.1 200") && !done.contains("x-from: fake-node"),
        "{done}"
    );
    assert_eq!(json_body(&done)["user"]["role"], "admin");
    let again = post_json(&front, "/api/auth/setup", "", body);
    assert!(again.starts_with("HTTP/1.1 409"), "{again}");
    let status = exchange(front.port, "GET /api/auth/setup/status HTTP/1.1\r\n", "");
    assert_eq!(json_body(&status)["needsSetup"], false);
    // Node hears that the admin email was saved.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let heard = exchange(front.port, "GET /test/setting-saved HTTP/1.1\r\n", "");
        if json_body(&heard) == json!({ "key": "adminEmail" }) {
            break;
        }
        assert!(Instant::now() < deadline, "{heard}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn accounts_can_be_left_to_node_and_its_mails_go_out_here() {
    let (port, letters) = mail_relay();
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("RUST_LEAVE", "accounts"),
        ("ADMIN_EMAIL", "boss@example.org"),
        ("SMTP_HOST", "127.0.0.1"),
        ("SMTP_PORT", port.as_str()),
        ("SMTP_USER", ""),
        ("SMTP_PASS", ""),
        ("SMTP_FROM", "tv@example.org"),
    ]);
    stamped(&front);
    for route in [
        "signup",
        "forgot-password",
        "reset-password",
        "setup",
        "admin",
    ] {
        let path = format!("/api/auth/{route}");
        let answer = post_json(&front, &path, "", serde_json::json!({}));
        assert!(answer.contains("x-from: fake-node"), "{answer}");
    }
    let ask = |letter: &str| {
        let head = format!("GET /test/mail?letter={letter} HTTP/1.1\r\n");
        json_body(&exchange(front.port, &head, ""))
    };
    let sent = ask("%7B%22kind%22:%22test%22,%22to%22:%22a@example.org%22%7D");
    assert_eq!(
        sent,
        serde_json::json!({ "status": 200, "said": { "ok": true } })
    );
    assert!(next_letter(&letters).contains("RCPT TO:<a@example.org>"));
    let person = "%22name%22:%22A%22,%22email%22:%22a@example.org%22%7D";
    for (kind, to) in [
        ("approved", "a@example.org"),
        ("approval", "boss@example.org"),
    ] {
        let sent = ask(&format!("%7B%22kind%22:%22{kind}%22,{person}"));
        assert_eq!(sent["said"]["ok"], true, "{sent}");
        let letter = next_letter(&letters);
        assert!(letter.contains(&format!("RCPT TO:<{to}>")), "{letter}");
    }
    assert_eq!(ask("%7B%7D")["status"], 400);
}

/// Whoever hangs up while a password is hashed misses the answer; everything else is done.
#[test]
fn hanging_up_loses_no_follow_up() {
    use serde_json::json;
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("ADMIN_PASSWORD", ""),
        ("ADMIN_EMAIL", ""),
        ("ADMIN_LOGIN_RATE_LIMIT_MAX", "1000"),
    ]);
    stamped(&front);
    let hang_up = |path: &str, body: serde_json::Value| {
        let body = body.to_string();
        let mut stream = connect(front.port);
        let length = body.len();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
        );
        stream.write_all((head + &body).as_bytes()).unwrap();
        // Long enough to be read, not to be answered.
        std::thread::sleep(Duration::from_millis(100));
    };
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    let wrong = json!({ "email": "nobody@example.org", "password": "x" });
    hang_up("/api/auth/login", wrong);
    loop {
        let sql = "SELECT COUNT(*) FROM security_events WHERE kind = 'login_failed'";
        let recorded: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        if recorded > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the wrong password is recorded");
        std::thread::sleep(Duration::from_millis(100));
    }
    let boss = json!({ "email": "boss@example.org", "password": "ten letters" });
    hang_up("/api/auth/setup", boss);
    loop {
        let heard = exchange(front.port, "GET /test/setting-saved HTTP/1.1\r\n", "");
        if json_body(&heard) == json!({ "key": "adminEmail" }) {
            break;
        }
        assert!(Instant::now() < deadline, "Node hears of the setting");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Many sign-ins at once: some are sent away, and everything that hashes nothing goes on meanwhile.
#[test]
fn a_flood_of_sign_ins_leaves_the_server_answering() {
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("ADMIN_LOGIN_RATE_LIMIT_MAX", "1000"),
        ("SECURITY_BAN_AFTER", "1000"),
    ]);
    stamped(&front);
    std::thread::scope(|scope| {
        let tries: Vec<_> = (0..40)
            .map(|i| {
                let front = &front;
                scope.spawn(move || {
                    let email = format!("nobody{i}@example.org");
                    let body = serde_json::json!({ "email": email, "password": "x" });
                    post_json(front, "/api/auth/login", "", body)
                })
            })
            .collect();
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(100));
            let began = Instant::now();
            let status = "GET /api/auth/setup/status HTTP/1.1\r\n";
            let answer = exchange(front.port, status, "");
            assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
            assert!(began.elapsed() < Duration::from_secs(3));
        }
        for answer in tries.into_iter().map(|t| t.join().unwrap()) {
            let refused = answer.starts_with("HTTP/1.1 401");
            let busy = answer.starts_with("HTTP/1.1 503") && answer.contains("retry-after: 5");
            assert!(refused || busy, "{answer}");
        }
    });
}

/// Requests that would make Node hash a password: none with a query, and one that comes too slowly takes
/// nobody's turn.
#[test]
fn what_node_hashes_is_held_back_too() {
    let secret = random_text();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    stamped(&front);
    let body = || serde_json::json!({ "email": "a@example.org", "password": "x" });
    for path in ["login?x", "signup?x=1", "setup?", "reset-password?x"] {
        let answer = post_json(&front, &format!("/api/auth/{path}"), "", body());
        assert!(answer.starts_with("HTTP/1.1 400"), "{path}: {answer}");
        assert!(!answer.contains("x-from: fake-node"), "{path}: {answer}");
    }
    let head = "POST /api/auth/login HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n";
    let mut slow: Vec<_> = (0..3).map(|_| connect(front.port)).collect();
    for stream in &mut slow {
        write!(stream, "{head}\r\n5\r\n{{\"ema").unwrap();
    }
    std::thread::sleep(Duration::from_millis(200));
    // Chunked, whole: Node reads it, as before.
    let mut stream = connect(front.port);
    let text = body().to_string();
    let length = text.len();
    write!(
        stream,
        "{head}Connection: close\r\n\r\n{length:x}\r\n{text}\r\n0\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("x-from: fake-node"), "{answer}");
    assert_eq!(json_body(&answer)["body"], text.as_str());
}

/// An admin (account 1), somebody who is none (2), and the header for each user or token.
fn with_accounts(front: &Front) {
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch(
        "INSERT INTO users (id, email, name, role, isActive, createdAt, updatedAt) VALUES
           (1, 'a@example.com', 'A', 'admin', 1, '', ''), (2, 'u@example.com', 'U', 'user', 1, '', '');",
    )
    .unwrap();
}

/// `named`: what the token says of its user, with the comma after it.
fn as_admin(secret: &str, named: &str) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let exp = now.unwrap().as_secs() + 3600;
    let token = token(secret, &format!(r#"{{{named}"role":"admin","exp":{exp}}}"#));
    format!("Authorization: Bearer {token}\r\nContent-Type: application/json\r\n")
}

/// The status and JSON of an answer made here.
fn asked_here(front: &Front, request: &str, head: &str, body: &str) -> (u16, serde_json::Value) {
    let answer = exchange(front.port, &format!("{request} HTTP/1.1\r\n{head}"), body);
    assert!(!answer.contains("x-from: fake-node"), "{request}: {answer}");
    (answer[9..12].parse().unwrap(), json_body(&answer))
}

#[test]
fn admin_settings_and_accounts_are_answered_here() {
    let secret = random_text();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    let page = "/api/admin/settings";

    // A saved setting: Node has heard of it when the answer is there, and it counts here at once.
    let (status, said) = asked_here(
        &front,
        &format!("PUT {page}/trustedProxies"),
        &admin,
        r#"{"value":"private"}"#,
    );
    assert_eq!(status, 200, "{said}");
    let told = json_body(&exchange(
        front.port,
        "GET /test/setting-saved HTTP/1.1\r\n",
        "",
    ));
    assert_eq!(told["key"], "trustedProxies");
    let (_, bans) = asked_here(&front, "GET /api/admin/security/summary", &admin, "");
    assert_eq!(bans["autoBan"]["trustedProxiesConfigured"], true);
    // Both programs' jobs are one list.
    let (_, jobs) = asked_here(&front, "GET /api/admin/jobs", &admin, "");
    assert!(
        jobs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["name"] == "sports"),
        "{jobs}"
    );

    // The recovery password's token names nobody; one that names something odd is nobody's.
    let recovery = as_admin(&secret, "");
    assert_eq!(
        asked_here(&front, &format!("GET {page}"), &recovery, "").0,
        200
    );
    for odd in [r#""userId":"1","#, r#""userId":null,"#] {
        let odd = as_admin(&secret, odd);
        assert_eq!(asked_here(&front, &format!("GET {page}"), &odd, "").0, 403);
    }

    // Accounts: one that is switched off is refused at once, though the gate has just seen it.
    let user = as_admin(&secret, r#""userId":2,"#);
    let profile = format!("GET /api/user/profile HTTP/1.1\r\n{user}");
    assert!(exchange(front.port, &profile, "").starts_with("HTTP/1.1 200"));
    let (status, said) = asked_here(
        &front,
        "PUT /api/admin/users/2",
        &admin,
        r#"{"isActive":false}"#,
    );
    assert_eq!(status, 200, "{said}");
    assert!(exchange(front.port, &profile, "").contains("x-portalcast-access\":\"unauthorized"));
    // A body without a length is not passed on: Node would let the last admin go.
    let mut stream = connect(front.port);
    write!(stream, "PUT /api/admin/users/1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{admin}Transfer-Encoding: chunked\r\n\r\n2\r\n{{}}\r\n0\r\n\r\n").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 400") && !answer.contains("x-from: fake-node"),
        "{answer}"
    );
    // Titles and categories: Node drops its copies before the answer is there.
    let hide = r#"{"display_name":"A film","hidden":true}"#;
    let (status, said) = asked_here(&front, "PUT /api/admin/items/movie/7", &admin, hide);
    assert_eq!(status, 200, "{said}");
    let told = json_body(&exchange(
        front.port,
        "GET /test/overrides HTTP/1.1\r\n",
        "",
    ));
    assert_eq!(told["changes"], 1);
    // The figures are Node's, and what this does not read.
    for request in [
        "GET /api/admin/stats",
        "GET /api/admin/overview",
        "PATCH /api/admin/users/2",
    ] {
        let answer = exchange(front.port, &format!("{request} HTTP/1.1\r\n{admin}"), "");
        assert!(answer.contains("x-from: fake-node"), "{request}: {answer}");
    }
}

#[test]
fn admin_areas_can_be_left_to_node() {
    let secret = random_text();
    let leave = ("RUST_LEAVE", "settings,users,content");
    let front = start_with(&[("JWT_SECRET", secret.as_str()), leave]);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    for path in ["settings", "jobs", "users", "genres"] {
        let answer = exchange(
            front.port,
            &format!("GET /api/admin/{path} HTTP/1.1\r\n{admin}"),
            "",
        );
        assert!(answer.contains("x-from: fake-node"), "{path}: {answer}");
    }
}

#[test]
fn admins_figures_are_kept_here_when_asked_for() {
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("PORTALCAST_PROVIDER", "rust"),
        ("PORTALCAST_M3U", "rust"),
        ("PORTALCAST_FIGURES", "rust"),
    ]);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    // What Node streams itself is among those who watch.
    let said = json_body(&exchange(front.port, "GET /test/figures HTTP/1.1\r\n", ""));
    assert_eq!(said["side"], "rust");
    assert_eq!(said["noted"], 204);
    assert_eq!(said["health"]["iptv"], "offline", "no profile yet: {said}");
    let (_, streams) = asked_here(&front, "GET /api/admin/streams", &admin, "");
    assert_eq!(streams["sessions"][0]["label"], "A film", "{streams}");
    let (_, stats) = asked_here(&front, "GET /api/admin/stats", &admin, "");
    assert_eq!(stats["activeStreams"], 1);
    let (status, page) = asked_here(&front, "GET /api/admin/overview", &admin, "");
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["watching"][0]["title"], "A film");
    assert_eq!(page["needs"]["iptvOffline"], true);
}

#[test]
fn broken_streams_are_written_and_shown_here_where_the_provider_is() {
    let secret = random_text();
    let provider = [("PORTALCAST_PROVIDER", "rust"), ("PORTALCAST_M3U", "rust")];
    let front = start_with(&[("JWT_SECRET", secret.as_str()), provider[0], provider[1]]);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    // A film of Node's failed: the row is written here, soon.
    let said = json_body(&exchange(front.port, "GET /test/failure HTTP/1.1\r\n", ""));
    assert_eq!(said["side"], "rust");
    assert_eq!(said["told"], 204);
    let page = "/api/admin/stream-failures";
    let deadline = Instant::now() + Duration::from_secs(10);
    let item = loop {
        let (status, said) = asked_here(&front, &format!("GET {page}?status=all"), &admin, "");
        assert_eq!(status, 200, "{said}");
        if let Some(item) = said["items"].get(0) {
            break item.clone();
        }
        assert!(Instant::now() < deadline, "no row was written");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(item["title"], "A film");
    assert_eq!(
        item["strikes"], 0,
        "nobody asks the provider yet: it says nothing of the film"
    );
    // Hidden by this, and shown again: Node hears of it before the answer is there.
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch("UPDATE stream_failures SET autoHidden = 1")
        .unwrap();
    let row = format!("{page}/{}", item["id"]);
    let (status, said) = asked_here(&front, &format!("POST {row}/unhide"), &admin, "");
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["item"]["autoHidden"], false);
    let told = json_body(&exchange(
        front.port,
        "GET /test/overrides HTTP/1.1\r\n",
        "",
    ));
    assert_eq!(told["changes"], 1);
    let (_, said) = asked_here(&front, &format!("DELETE {row}"), &admin, "");
    assert_eq!(said["item"]["dismissed"], true);
    // What this cannot give exactly is Node's to answer.
    conn.execute_batch("UPDATE stream_failures SET lastFailedAt = 'odd'")
        .unwrap();
    let answer = exchange(
        front.port,
        &format!("GET {page}?status=all HTTP/1.1\r\n{admin}"),
        "",
    );
    assert!(answer.contains("x-from: fake-node"), "{answer}");
}
