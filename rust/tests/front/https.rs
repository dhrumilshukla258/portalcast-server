//! HTTPS on the public port (rust/crates/net/src/tls_listener.rs), and starts that its files or the proxy's variables end.

use super::*;
use portalcast_base::testing::{TempFolder, certificate, pem};
use std::sync::Arc;

/// A certificate for `localhost` and its key in files, and the environment that names them.
struct Files {
    folder: TempFolder,
    trusted: Vec<u8>,
}

impl Files {
    fn new(name: &str) -> Files {
        let folder = TempFolder::new(name);
        let (certificate, key) = certificate();
        let chain = pem("CERTIFICATE", &certificate);
        std::fs::write(folder.0.join("chain.pem"), chain).unwrap();
        std::fs::write(folder.0.join("key.pem"), pem("PRIVATE KEY", &key)).unwrap();
        Files {
            folder,
            trusted: certificate,
        }
    }

    fn path(&self, name: &str) -> String {
        self.folder.0.join(name).to_str().unwrap().to_string()
    }

    /// A start with these files and `more`.
    fn start(&self, more: &[(&str, &str)]) -> Front {
        let (chain, key) = (self.path("chain.pem"), self.path("key.pem"));
        let mut env = vec![
            ("TLS_CERT_PATH", chain.as_str()),
            ("TLS_KEY_PATH", key.as_str()),
        ];
        env.extend_from_slice(more);
        start_with(&env)
    }

    /// A connection that trusts this certificate only.
    fn connect(&self, port: u16) -> impl Read + Write {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(self.trusted.clone().into()).unwrap();
        #[expect(deprecated)] // as http_out.rs
        let crypto = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(crypto)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = "localhost".try_into().unwrap();
        let client = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        rustls::StreamOwned::new(client, connect(port))
    }

    fn get(&self, port: u16, path: &str) -> String {
        let mut stream = self.connect(port);
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = Vec::new();
        // The end may come without a goodbye.
        let _ = stream.read_to_end(&mut answer);
        String::from_utf8(answer).unwrap()
    }
}

#[test]
fn a_server_with_a_certificate_answers_over_https() {
    let files = Files::new("front-https");
    // The live connection left to Node: its upgrades are the only ones there are.
    let front = files.start(&[("PORTALCAST_TLS", "rust"), ("RUST_LEAVE", "sockets")]);
    let answer = files.get(front.port, "/api/v2/echo?a=1");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let echo = json_body(&answer);
    assert_eq!(echo["url"], "/api/v2/echo?a=1");
    assert_eq!(echo["headers"]["x-portalcast-peer"], "127.0.0.1");

    let mut stream = files.connect(front.port);
    stream
        .write_all(b"GET /socket.io/?EIO=4&transport=websocket HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
        .unwrap();
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(head.contains("x-peer: 127.0.0.1"), "{head}");
    stream.write_all(b"ping").unwrap();
    let mut echo = [0_u8; 4];
    stream.read_exact(&mut echo).unwrap();
    assert_eq!(&echo, b"ping");

    let plain = exchange(front.port, "GET /api/health HTTP/1.1\r\n", "");
    assert!(plain.starts_with("HTTP/1.1 400"), "{plain}");
}

#[test]
fn a_server_without_node_answers_over_https() {
    let files = Files::new("front-https-alone");
    let front = files.start(&[
        ("PORTALCAST_ALONE", "1"),
        ("PORTALCAST_NODE", "there-is-no-node"),
        ("TZ", "UTC"),
        ("RUST_LEAVE", ""),
    ]);
    let answer = files.get(front.port, "/api/health");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let head = answer.to_ascii_lowercase();
    assert!(head.contains("strict-transport-security:"), "{answer}");
}

/// What the program says when it does not start with this environment.
fn refused(env: &[(&str, &str)]) -> String {
    let data = TempFolder::new(&format!("front-refused-{}", free_port()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_portalcast"))
        .env("PORT", free_port().to_string())
        .env("PORTALCAST_NODE", "there-is-no-node")
        .env("SQLITE_DB_PATH", &data.0)
        .env_remove("TLS_CERT_PATH")
        .env_remove("TLS_KEY_PATH")
        .env_remove("RUST_LEAVE")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the front door");
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("it started");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut log = String::new();
    let mut errors = child.stderr.take().unwrap();
    errors.read_to_string(&mut log).unwrap();
    assert!(!child.wait().unwrap().success(), "{log}");
    assert_eq!(std::fs::read_dir(&data.0).unwrap().count(), 0, "{log}");
    log
}

#[test]
fn what_cannot_be_used_ends_the_start_with_its_name() {
    let files = Files::new("front-https-refused");
    let (chain, none) = (files.path("chain.pem"), files.path("none.pem"));
    let said = refused(&[
        ("PORTALCAST_TLS", "rust"),
        ("TLS_CERT_PATH", &chain),
        ("TLS_KEY_PATH", &none),
    ]);
    assert!(said.contains("the file of TLS_KEY_PATH"), "{said}");
    // Asked for, and not possible with what is there.
    for env in [
        &[("PORTALCAST_TLS", "rust")][..],
        &[
            ("PORTALCAST_TLS", "rust"),
            ("TLS_CERT_PATH", chain.as_str()),
        ],
        &[("PORTALCAST_ALONE", "1"), ("TLS_CERT_PATH", chain.as_str())],
    ] {
        let said = refused(env);
        assert!(said.contains("needs both TLS_CERT_PATH and"), "{said}");
    }
    let said = refused(&[
        ("PORTALCAST_ALONE", "1"),
        ("RUST_LEAVE", ""),
        ("HTTPS_PROXY", "socks5://user:a-word@proxy.invalid:1080"),
    ]);
    assert!(said.contains("HTTPS_PROXY is not the address"), "{said}");
    assert!(!said.contains("a-word"), "{said}");
}

/// Without the switch such a server is Node's alone, as it was: it holds the port itself.
#[cfg(unix)]
#[test]
fn without_the_switch_node_serves_https() {
    let files = Files::new("front-https-node");
    let log = files.folder.0.join("front.log");
    let (chain, key) = (files.path("chain.pem"), files.path("key.pem"));
    let env = [
        ("TLS_CERT_PATH", chain.as_str()),
        ("TLS_KEY_PATH", key.as_str()),
        ("PORTALCAST_TLS", ""),
    ];
    let mut front = start_prepared(&env, |_| std::fs::File::create(&log).unwrap().into());
    // Asked after its first moments: a stand-in that ends by itself is seen every time, not now and then.
    std::thread::sleep(std::time::Duration::from_millis(300));
    // The stand-in speaks plain HTTP: it is asked without anything between.
    let answer = exchange(front.port, "GET /api/v2/echo HTTP/1.1\r\n", "");
    // Asked to end, it takes Node with it.
    let id = front.child.id().to_string();
    let told = Command::new("kill").args(["-TERM", &id]).status();
    let ended = front.child.wait();
    let said = std::fs::read_to_string(&log).unwrap();
    assert!(told.unwrap().success() && ended.unwrap().success());
    assert!(said.contains("front_skipped"), "{said}");
    let echo = json_body(&answer);
    assert!(echo["headers"]["x-portalcast-peer"].is_null(), "{echo}");
}
