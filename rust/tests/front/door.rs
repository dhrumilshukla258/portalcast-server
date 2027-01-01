//! What every request meets: forwarding, the gate, the web app, the live connection.

use super::*;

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
fn an_answer_stamp_with_every_title_word_there_can_be_is_taken() {
    let front = start();
    let answer = exchange(front.port, "GET /test/stamp-words HTTP/1.1\r\n", "");
    assert_eq!(json_body(&answer)["status"], 204);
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

    // Nothing of it is in the access log, which would show the session's id; only that a path was written oddly.
    std::thread::sleep(Duration::from_millis(300));
    let lines = from("GET /api/test/access-log", "198.51.100.4", "");
    let lines = json_body(&lines);
    let odd = "127.0.0.1: GET /x/../socket.io/ is read as /socket.io/";
    assert_eq!(lines, serde_json::json!([odd]));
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
fn a_request_nobody_can_read_goes_no_further() {
    let front = start();
    for request in [
        "OPTIONS * HTTP/1.1\r\n",
        "GET /api/v2/movies HTTP/1.1\r\nHost: [\r\n",
        "POST /\\[/%%32e%%32e/api/auth/login HTTP/1.1\r\n",
    ] {
        let answer = exchange(front.port, request, "");
        assert!(answer.starts_with("HTTP/1.1 400"), "{request}: {answer}");
        assert!(!answer.contains("fake-node"), "{request}: {answer}");
    }
    let echo = "GET /api/v2/echo HTTP/1.1\r\nX-Forwarded-For: 198.51.100.7\r\nConnection: x-forwarded-for\r\n";
    let echo = json_body(&exchange(front.port, echo, ""));
    assert_eq!(echo["headers"]["x-forwarded-for"], "198.51.100.7");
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

/// The first `count` lines of the access log, as Node reads them.
fn logged(front: &Front, count: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for _ in 0..50 {
        let said = exchange(front.port, "GET /api/test/access-log HTTP/1.1\r\n", "");
        lines = serde_json::from_value(json_body(&said)).unwrap();
        if lines.len() >= count {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    lines
}

/// By the rule of the limits and bans: what X-Forwarded-For says counts from a trusted proxy only.
#[test]
fn the_access_log_names_the_client() {
    let public = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/public");
    let public = ("PORTALCAST_PUBLIC", public.to_str().unwrap());
    let forwarded = "X-Forwarded-For: 192.0.2.1, 203.0.113.9\r\n";
    let page = format!("GET /movies/1 HTTP/1.1\r\n{forwarded}");
    let front = start_with(&[public, ("TRUSTED_PROXIES", "private")]);
    exchange(front.port, &page, "");
    // Read as another path: how it was sent is there too.
    let sent = format!("GET /m%6Fvies/2 HTTP/1.1\r\n{forwarded}");
    exchange(front.port, &sent, "");
    // A hop that is no text leaves the others as they are.
    let non_ascii = "GET /movies/3 HTTP/1.1\r\nX-Forwarded-For: caf\u{e9}, 203.0.113.9\r\n";
    exchange(front.port, non_ascii, "");
    let lines = logged(&front, 4);
    let starts = [
        "203.0.113.9: GET /movies/1 --> 200 (",
        "203.0.113.9: GET /m%6Fvies/2 is read as /movies/2",
        "203.0.113.9: GET /movies/2 --> 200 (",
        "203.0.113.9: GET /movies/3 --> 200 (",
    ];
    assert_eq!(lines.len(), 4, "{lines:?}");
    for (line, start) in lines.iter().zip(starts) {
        assert!(line.starts_with(start), "{lines:?}");
    }

    let front = start_with(&[public]);
    exchange(front.port, &page, "");
    let lines = logged(&front, 1);
    assert!(
        lines[0].starts_with("127.0.0.1: GET /movies/1 "),
        "{lines:?}"
    );
}

/// A request nobody can read has its line, and a `%` that starts no code counts towards a ban.
#[test]
fn what_nobody_can_read_leaves_a_trace() {
    let front = start_with(&[("TRUSTED_PROXIES", "private")]);
    let ask = |path: &str, more: &str, ip: &str| {
        let head = format!("GET {path} HTTP/1.1\r\nX-Forwarded-For: {ip}\r\n{more}");
        exchange(front.port, &head, "")
    };
    let is_banned = |ip: &str| {
        let echo = json_body(&ask("/api/v2/movies", "", ip));
        echo["headers"]["x-portalcast-gate"] == "banned"
    };
    for _ in 0..20 {
        let answer = ask("/%zz?password=secret", "", "203.0.113.9");
        assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
        let answer = ask("/", "Host: [\r\n", "203.0.113.10");
        assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
        let answer = ask("/%zz", "", "10.0.0.3, 192.168.1.20");
        assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    }
    assert!(is_banned("203.0.113.9"));
    assert!(!is_banned("203.0.113.10"), "a broken proxy bans nobody");
    assert!(!is_banned("192.168.1.20"), "nobody at home is banned");
    let lines = logged(&front, 60);
    assert_eq!(lines[0], "203.0.113.9: GET /%zz?password=*** --> 400");
    assert_eq!(lines[1], "203.0.113.10: GET / --> 400");
    assert_eq!(lines[2], "192.168.1.20: GET /%zz --> 400");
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
