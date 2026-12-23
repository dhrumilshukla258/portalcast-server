//! tls_listener.rs with certificates made for each run, and clients on this machine.

use super::*;
use portalcast_base::testing::{TempFolder, certificate, pem};
use tokio::net::TcpListener;
use tokio_rustls::TlsConnector;

/// A certificate and its key as files have them, and the certificate for whom to trust.
struct Pair {
    chain: String,
    key: String,
    trusted: Vec<u8>,
}

fn pair() -> Pair {
    let (certificate, key) = certificate();
    Pair {
        chain: pem("CERTIFICATE", &certificate),
        key: pem("PRIVATE KEY", &key),
        trusted: certificate,
    }
}

struct Files {
    folder: TempFolder,
}

impl Files {
    fn new(name: &str) -> Files {
        Files {
            folder: TempFolder::new(name),
        }
    }

    fn chain(&self) -> PathBuf {
        self.folder.0.join("chain.pem")
    }

    fn key(&self) -> PathBuf {
        self.folder.0.join("key.pem")
    }

    fn start(&self, chain: &str, key: &str) -> Result<Arc<Tls>, String> {
        std::fs::write(self.chain(), chain).unwrap();
        std::fs::write(self.key(), key).unwrap();
        Tls::at_start(&self.chain(), &self.key())
    }
}

/// Answers every connection that is accepted with what it sent first.
async fn serve(tls: Arc<Tls>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, peer)) = listener.accept().await {
            let tls = tls.clone();
            tokio::spawn(async move {
                let mut stream = tls.accept(tcp, peer.ip()).await?;
                let mut four = [0_u8; 4];
                stream.read_exact(&mut four).await.ok()?;
                stream.write_all(&four).await.ok()?;
                stream.shutdown().await.ok()
            });
        }
    });
    port
}

type Version = &'static rustls::SupportedProtocolVersion;

/// A client that trusts only this certificate; true: it was answered.
async fn is_answered(port: u16, trusted: &[u8], versions: &[Version], alpn: &[&str]) -> bool {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(trusted.to_vec().into()).unwrap();
    let mut config = rustls::ClientConfig::builder_with_provider(crate::http_out::crypto())
        .with_protocol_versions(versions)
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|name| name.as_bytes().to_vec()).collect();
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let name = "localhost".try_into().unwrap();
    let connected = TlsConnector::from(Arc::new(config)).connect(name, tcp);
    let Ok(mut stream) = connected.await else {
        return false;
    };
    let mut four = [0_u8; 4];
    stream.write_all(b"ping").await.is_ok()
        && stream.read_exact(&mut four).await.is_ok()
        && &four == b"ping"
}

#[test]
fn a_bad_file_is_named_and_not_quoted() {
    let (one, other) = (pair(), pair());
    let files = Files::new("tls-files");
    assert!(files.start(&one.chain, &one.key).is_ok());
    // Both in one file, given twice.
    let both = format!("{}{}", one.key, one.chain);
    assert!(files.start(&both, &both).is_ok());
    let half = |text: &str| text[..text.len() / 2].to_string();
    let locked = pem("ENCRYPTED PRIVATE KEY", b"whatever");
    let nonsense = pem("RSA PRIVATE KEY", b"whatever");
    for (chain, key, wanted) in [
        (&half(&one.chain), &one.key, "TLS_CERT_PATH is damaged"),
        (&one.chain, &half(&one.key), "TLS_KEY_PATH is damaged"),
        (&String::new(), &one.key, "file of TLS_CERT_PATH (PEM)"),
        (&one.chain, &one.chain, "no private key in the file"),
        (&one.chain, &locked, "without a password"),
        (&one.chain, &nonsense, "key of TLS_KEY_PATH cannot be used"),
        (&one.chain, &other.key, "is not the one of the certificate"),
    ] {
        let why = files.start(chain, key).err().expect(wanted);
        assert!(why.contains(wanted), "{why}");
        let lines = chain.lines().chain(key.lines());
        for line in lines.filter(|line| line.len() > 20) {
            assert!(!why.contains(line), "{why}");
        }
    }
    std::fs::remove_file(files.key()).unwrap();
    let why = Tls::at_start(&files.chain(), &files.key()).err().unwrap();
    assert!(
        why.starts_with("the file of TLS_KEY_PATH cannot be read"),
        "{why}"
    );
}

#[tokio::test]
async fn clients_of_both_versions_are_answered() {
    let one = pair();
    let files = Files::new("tls-versions");
    let port = serve(files.start(&one.chain, &one.key).unwrap()).await;
    let (new, old) = (&rustls::version::TLS13, &rustls::version::TLS12);
    for version in [new, old] {
        assert!(is_answered(port, &one.trusted, &[version], &["http/1.1"]).await);
        assert!(is_answered(port, &one.trusted, &[version], &["h2", "http/1.1"]).await);
        assert!(is_answered(port, &one.trusted, &[version], &[]).await);
        assert!(!is_answered(port, &one.trusted, &[version], &["h2"]).await);
    }
    // Not the certificate this client trusts.
    assert!(!is_answered(port, &pair().trusted, &[new], &[]).await);
}

/// openssl's older form of the same key: what `PRIVATE KEY` holds, without the frame around it.
#[tokio::test]
async fn a_key_in_the_sec1_form_is_read() {
    let (certificate, key) = certificate();
    let inner = &key[key.len() - 109..];
    assert_eq!(inner[..2], [0x30, 0x6b]);
    let files = Files::new("tls-sec1");
    let (chain, key) = (
        pem("CERTIFICATE", &certificate),
        pem("EC PRIVATE KEY", inner),
    );
    let port = serve(files.start(&chain, &key).unwrap()).await;
    assert!(is_answered(port, &certificate, &[&rustls::version::TLS13], &[]).await);
}

#[tokio::test]
async fn a_renewed_pair_is_taken_and_half_of_one_is_not() {
    let (old, new) = (pair(), pair());
    let files = Files::new("tls-renewed");
    let tls = files.start(&old.chain, &old.key).unwrap();
    let port = serve(tls.clone()).await;
    let versions: [Version; 1] = [&rustls::version::TLS13];
    let answers = async |who: &Pair| is_answered(port, &who.trusted, &versions, &[]).await;
    assert_eq!(tls.look(), Look::Same);
    // The certificate is there, its key not yet.
    std::fs::write(files.chain(), &new.chain).unwrap();
    assert!(matches!(tls.look(), Look::Kept(why) if why.contains("is not the one")));
    // Said once.
    assert_eq!(tls.look(), Look::Same);
    std::fs::write(files.key(), &new.key[..new.key.len() / 2]).unwrap();
    assert!(matches!(tls.look(), Look::Kept(why) if why.contains("damaged")));
    std::fs::remove_file(files.key()).unwrap();
    assert!(matches!(tls.look(), Look::Kept(why) if why.contains("cannot be read")));
    assert_eq!(tls.look(), Look::Same);
    assert!(answers(&old).await);
    std::fs::write(files.key(), &new.key).unwrap();
    assert_eq!(tls.look(), Look::Renewed);
    assert_eq!(tls.look(), Look::Same);
    assert!(answers(&new).await);
    assert!(!answers(&old).await);
}

#[tokio::test]
async fn plain_http_is_told_so() {
    let one = pair();
    let files = Files::new("tls-plain");
    let port = serve(files.start(&one.chain, &one.key).unwrap()).await;
    let said = async |request: &[u8]| {
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tcp.write_all(request).await.unwrap();
        let mut answer = Vec::new();
        let _ = tcp.read_to_end(&mut answer).await;
        String::from_utf8(answer).unwrap()
    };
    let answer = said(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{head}");
    assert!(
        head.contains(&format!("Content-Length: {}\r\n", body.len())),
        "{head}"
    );
    // What is no request at all gets no answer.
    assert_eq!(said(b"\x00\x01\x02").await, "");
}

#[tokio::test]
async fn a_handshake_that_takes_too_long_ends() {
    let one = pair();
    let files = Files::new("tls-slow");
    let mut tls = files.start(&one.chain, &one.key).unwrap();
    Arc::get_mut(&mut tls).unwrap().handshake = Duration::from_millis(200);
    let port = serve(tls.clone()).await;
    // One says nothing; the other begins and does not go on.
    for begun in [&b""[..], b"\x16\x03\x01"] {
        let started = Instant::now();
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tcp.write_all(begun).await.unwrap();
        // The end, or a reset.
        assert!(!matches!(tcp.read(&mut [0_u8; 16]).await, Ok(n) if n > 0));
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert!(started.elapsed() < HANDSHAKE);
    }
    // Given back a moment after the client sees the end.
    let is_empty = || locked(&tls.unfinished.0).1.is_empty();
    for _ in 0..200 {
        if is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(is_empty());
}

/// More silent connections than one address may have: those who mean it are still answered.
#[tokio::test]
async fn a_flood_does_not_keep_others_out() {
    let one = pair();
    let files = Files::new("tls-flood");
    let tls = files.start(&one.chain, &one.key).unwrap();
    let port = serve(tls.clone()).await;
    let mut silent = Vec::new();
    for _ in 0..PER_NETWORK * 2 {
        silent.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
    }
    assert!(is_answered(port, &one.trusted, &[&rustls::version::TLS13], &[]).await);
    assert!(locked(&tls.unfinished.0).1.len() <= PER_NETWORK);
}

#[test]
fn whoever_has_the_most_gives_way() {
    let four = |n: usize| IpAddr::from([203, 0, 113, u8::try_from(n).unwrap()]);
    let all: Arc<Unfinished> = Arc::default();
    let count = |network: IpAddr| {
        let list = locked(&all.0);
        list.1.iter().filter(|e| e.network == network).count()
    };
    // One waits quietly; others come with as many as they may.
    let now = Instant::now();
    let (quiet, mut quiet_ended) = all.enter(four(0), now);
    let mut flood = Vec::new();
    for i in 0..IN_ALL * 2 {
        flood.push(all.enter(four(1 + i % 20), now));
    }
    assert_eq!(locked(&all.0).1.len(), IN_ALL);
    assert_eq!(count(four(0)), 1);
    assert!(matches!(
        quiet_ended.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    // The oldest of the flood was told to end.
    assert!(matches!(
        flood[0].1.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    drop((quiet, flood));
    assert!(locked(&all.0).1.is_empty());
    // One address alone.
    let held: Vec<_> = (0..PER_NETWORK + 5)
        .map(|_| all.enter(four(1), now))
        .collect();
    assert_eq!(count(four(1)), PER_NETWORK);
    drop(held);
    assert_eq!(count(four(1)), 0);
}

/// Many addresses with one silent connection each: they go before anyone who has just come.
#[test]
fn the_old_ones_go_first_when_there_is_no_room() {
    let one = |n: usize| IpAddr::from([198, 51, 100, u8::try_from(n).unwrap()]);
    let all: Arc<Unfinished> = Arc::default();
    let start = Instant::now();
    let later = start + OLD + Duration::from_millis(1);
    let silent: Vec<_> = (0..IN_ALL - 2).map(|i| all.enter(one(i), start)).collect();
    // Two from one address, just now: the most anyone has.
    let new = [all.enter(one(255), later), all.enter(one(255), later)];
    assert_eq!(locked(&all.0).1.len(), IN_ALL);
    let next = all.enter(one(254), later);
    assert_eq!(locked(&all.0).1.len(), 3);
    drop((silent, new, next));
    assert!(locked(&all.0).1.is_empty());
}

#[test]
fn one_line_of_the_internet_counts_once() {
    let network = |text: &str| network_of(text.parse().unwrap()).to_string();
    assert_eq!(network("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::");
    assert_eq!(network("::ffff:203.0.113.9"), "203.0.113.9");
    assert_eq!(network("203.0.113.9"), "203.0.113.9");
}
