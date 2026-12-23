//! The front door end to end: the real binary, with tests/fake-node.mjs standing in for the
//! Node server. Needs `node` on PATH (or `NODE`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

// By what they reach (END_TO_END in scripts/rust-areas.mjs): a change runs only those that reach it.
#[path = "front/accounts.rs"]
mod accounts;
#[path = "front/admin.rs"]
mod admin;
#[path = "front/alone.rs"]
mod alone;
#[path = "front/channel_guide.rs"]
mod channel_guide;
#[path = "front/door.rs"]
mod door;
#[path = "front/env_file.rs"]
mod env_file;
#[path = "front/https.rs"]
mod https;
#[path = "front/jobs.rs"]
mod jobs;
#[path = "front/pages.rs"]
mod pages;
#[path = "front/provider.rs"]
mod provider;
#[path = "front/start.rs"]
mod start;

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

/// The ports the servers of these tests get.
const PORTS: std::ops::Range<u16> = 20_000..32_000;

/// Whether a server listens there. While nobody does, Linux can connect the waiting one to itself, or to another test
/// that waits for its own server: it gives a connection any free port, also the one somebody asks for. Such a
/// connection begins at one of `PORTS` and says nothing; the next try has another.
fn is_up(port: u16) -> bool {
    TcpStream::connect(("127.0.0.1", port))
        .and_then(|stream| stream.local_addr())
        .is_ok_and(|from| !PORTS.contains(&from.port()))
}

/// A free port, another for each server of this run. It is asked, not taken for a moment to see: a program that
/// another test starts in that moment has the listening port too until it runs, and `is_up` took it for the server.
fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    (0..10_000)
        .map(|_| {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let place = (std::process::id() % 1000 * 64 + n) % u32::from(PORTS.end - PORTS.start);
            PORTS.start + u16::try_from(place).unwrap()
        })
        .find(|port| {
            let place = std::net::SocketAddr::from(([127, 0, 0, 1], *port));
            TcpStream::connect_timeout(&place, Duration::from_millis(50)).is_err()
        })
        .expect("a free port")
}

/// A free port and the data folder that goes with it, in memory where there is such a place: every server makes a
/// database of its own. The folder reserves the port: another run on this machine that looks for one at the same
/// moment finds it taken. One that a broken-off run left is taken over after an hour.
fn own_place() -> (u16, std::path::PathBuf) {
    let memory = std::path::Path::new("/dev/shm");
    let folder = if memory.is_dir() {
        memory.to_path_buf()
    } else {
        std::env::temp_dir()
    };
    loop {
        let port = free_port();
        let data = folder.join(format!("pc-front-data-{port}"));
        let age = std::fs::metadata(&data).and_then(|about| about.modified());
        if age.is_ok_and(|at| {
            at.elapsed()
                .is_ok_and(|age| age > Duration::from_secs(3600))
        }) {
            let _ = std::fs::remove_dir_all(&data);
        }
        match std::fs::create_dir(&data) {
            Ok(()) => return (port, data),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("test data folder: {error}"),
        }
    }
}

fn start() -> Front {
    start_with(&[])
}

fn start_with(env: &[(&str, &str)]) -> Front {
    start_prepared(env, |_| Stdio::inherit())
}

/// `prepare` is given the data folder before the start, and says where the log goes.
fn start_prepared(env: &[(&str, &str)], prepare: impl FnOnce(&std::path::Path) -> Stdio) -> Front {
    let (port, data) = own_place();
    let entry = concat!(env!("CARGO_MANIFEST_DIR"), "/rust/tests/fake-node.mjs");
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

const LIVE: &str = "/socket.io/?EIO=4&transport=polling";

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
