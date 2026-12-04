//! The front door end to end: the real binary, with tests/fake-node.mjs standing in for the
//! Node server. Needs `node` on PATH (or `NODE`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Front {
    child: Child,
    port: u16,
}

impl Drop for Front {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start() -> Front {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port")
        .port();
    let entry = concat!(env!("CARGO_MANIFEST_DIR"), "/rust/tests/fake-node.mjs");
    let child = Command::new(env!("CARGO_BIN_EXE_portalcast"))
        .env("PORT", port.to_string())
        .env(
            "PORTALCAST_NODE",
            std::env::var("NODE").unwrap_or_else(|_| "node".into()),
        )
        .env("PORTALCAST_NODE_ENTRY", entry)
        .env_remove("TLS_CERT_PATH")
        .env_remove("TLS_KEY_PATH")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the front door");
    let front = Front { child, port };
    let deadline = Instant::now() + Duration::from_secs(30);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            Instant::now() < deadline,
            "the front door did not listen within 30 s"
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
    let front = start();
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
