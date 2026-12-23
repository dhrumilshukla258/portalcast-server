//! Which side asks the provider.

use super::*;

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

/// A provider on this machine: `/film.mp4` is ten bytes; `/long.mp4` goes on for as long as somebody takes it, and
/// what is said here is when nobody does any more.
fn provider_of_files() -> (u16, std::sync::mpsc::Receiver<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (left, gone) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (mut stream, left) = (stream.unwrap(), left.clone());
            std::thread::spawn(move || {
                let mut asked = Vec::new();
                let mut byte = [0];
                while !asked.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        return;
                    }
                    asked.push(byte[0]);
                }
                let is_long = asked.starts_with(b"GET /long.mp4");
                let length = if is_long { 1_u64 << 40 } else { 10 };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n"
                );
                stream.write_all(head.as_bytes()).unwrap();
                if !is_long {
                    let _ = stream.write_all(b"0123456789");
                    return;
                }
                while stream.write_all(&[0; 16 * 1024]).is_ok() {}
                let _ = left.send(());
            });
        }
    });
    (port, gone)
}

/// A link to a file of that provider, as Node made it, and what the app opens with it.
fn download_link(front: &Front, port: u16, file: &str) -> String {
    let id = random_text()[..32].to_string();
    let cmd = format!("http://127.0.0.1:{port}/{file}");
    let ask = format!("GET /test/download?id={id}&cmd={cmd} HTTP/1.1\r\n");
    let said = json_body(&exchange(front.port, &ask, ""));
    assert_eq!(said["stamped"], 204, "{said}");
    assert_eq!(said["put"]["refused"], serde_json::json!([]), "{said}");
    format!("/api/v2/download?t={id}")
}

#[test]
fn a_download_needs_its_link_and_nothing_else() {
    let front = start();
    let (port, gone) = provider_of_files();
    let link = download_link(&front, port, "film.mp4");
    let get = |path: &str, more: &str| {
        let answer = exchange(front.port, &format!("GET {path} HTTP/1.1\r\n{more}"), "");
        assert!(!answer.contains("x-from: fake-node"), "{answer}");
        answer
    };
    let whole = get(&link, "");
    assert!(whole.starts_with("HTTP/1.1 200"), "{whole}");
    assert!(whole.ends_with("\r\n\r\n0123456789"), "{whole}");
    let name = "attachment; filename=\"A film 100_.mp4\"; filename*=UTF-8''A%20film%20100%25.mp4";
    assert!(whole.contains(name), "{whole}");
    let part = get(&link, "Range: bytes=2-4\r\n");
    assert!(part.starts_with("HTTP/1.1 206"), "{part}");
    assert!(part.contains("content-range: bytes 2-4/10"), "{part}");
    assert!(part.ends_with("\r\n\r\n234"), "{part}");
    let none = get(&link, "Range: bytes=20-\r\n");
    assert!(none.starts_with("HTTP/1.1 416"), "{none}");

    // Without a link, or with one nobody made, nothing is opened here.
    for path in ["/api/v2/download", "/api/v2/download?t=nothing"] {
        let answer = exchange(front.port, &format!("GET {path} HTTP/1.1\r\n"), "");
        assert!(answer.contains("x-from: fake-node"), "{path}: {answer}");
    }

    // The app goes in the middle: the provider's connection ends.
    let link = download_link(&front, port, "long.mp4");
    let mut app = connect(front.port);
    write!(app, "GET {link} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    app.read_exact(&mut [0; 64 * 1024]).unwrap();
    assert!(gone.try_recv().is_err(), "it is still being sent");
    drop(app);
    gone.recv_timeout(Duration::from_secs(10))
        .expect("the provider's connection ends with the app's");
}

#[test]
fn downloads_can_be_left_to_node() {
    let front = start_with(&[("RUST_LEAVE", "downloads,local-hls")]);
    let (port, _gone) = provider_of_files();
    let link = download_link(&front, port, "film.mp4");
    let answer = exchange(front.port, &format!("GET {link} HTTP/1.1\r\n"), "");
    assert!(answer.contains("x-from: fake-node"), "{answer}");
}
