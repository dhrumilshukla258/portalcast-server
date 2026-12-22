//! What a recording cannot show of media_probe.rs: what a program is given, its limits, and its address.

use super::*;
use crate::subtitles::tests::{Stub, detoured, facts, programs};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

const FILM: &str = "http://provider.invalid/movie/7.mkv?word=hidden";

fn remote() -> Source {
    Source::Provider(Remote::of(FILM, &facts(), true).unwrap().unwrap())
}

/// A film that says what its reader does.
fn film(script: Value) -> Value {
    let text = format!("{script}\n");
    json!({ "provider.invalid/movie/7.mkv": { "text": text, "pad": 3000, "ranges": true } })
}

/// The same, and the provider never ends it.
fn endless(script: Value) -> Value {
    let mut pages = film(script);
    pages["provider.invalid/movie/7.mkv"]["frame"] = "open".into();
    pages
}

async fn prober(bounds: Bounds) -> (Arc<Stub>, Arc<Prober>) {
    let (stub, port) = Stub::start().await;
    let provider = Arc::new(Provider(detoured(port, LIMITS)));
    (stub, Arc::new(Prober::new(provider, programs(), bounds)))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_is_given_an_address_of_ours() {
    let (stub, prober) = prober(Bounds::default()).await;
    stub.show(film(json!({ "probe": "arguments" })));
    let said = prober.probe(remote()).await.unwrap();
    let said: Value = serde_json::from_str(&said).unwrap();
    let arguments = said["subtitles"][0]["title"].as_str().unwrap();
    assert!(arguments.contains("-protocol_whitelist http,tcp"));
    assert!(arguments.contains(&format!("-format_whitelist {FORMATS}")));
    let address = arguments.split(' ').next_back().unwrap();
    assert!(address.starts_with("http://127.0.0.1:"), "{address}");
    assert!(address.ends_with("/film.mkv"), "{address}");
    for hidden in ["provider", "movie", "hidden"] {
        assert!(!arguments.contains(hidden), "{hidden}");
    }
    assert!(stub.is_let_go().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_probe_ends_at_its_limit_and_only_so_many_run() {
    let bounds = Bounds {
        probes: 1,
        turn: Duration::from_millis(100),
        probe: Duration::from_millis(1500),
        ..Bounds::default()
    };
    let (stub, prober) = prober(bounds).await;
    stub.show(endless(json!({ "hang": true })));
    let first = tokio::spawn({
        let prober = prober.clone();
        async move { prober.probe(remote()).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(prober.probe(remote()).await, Err(Failure::Busy));
    assert_eq!(first.await.unwrap(), Err(Failure::Failed));
    assert!(stub.is_let_go().await);

    // Its place is free again; one whose viewer leaves gives it back at once.
    let left = tokio::spawn({
        let prober = prober.clone();
        async move { prober.probe(remote()).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    left.abort();
    assert!(left.await.is_err());
    assert!(stub.is_let_go().await);
    assert_eq!(prober.probes.available_permits(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_track_is_broken_off_at_its_limit() {
    let bounds = Bounds {
        conversions: 1,
        turn: Duration::from_millis(100),
        convert: Duration::from_millis(1500),
        ..Bounds::default()
    };
    let (stub, prober) = prober(bounds).await;
    stub.show(endless(
        json!({ "tracks": { "3": "WEBVTT\n" }, "hang": true }),
    ));
    let mut body = prober.convert(remote(), 3).await.unwrap();
    let busy = prober.convert(remote(), 3).await;
    assert!(matches!(busy, Err(Failure::Busy)));
    let first = body.frame().await.unwrap().unwrap();
    assert_eq!(&**first.data_ref().unwrap(), b"WEBVTT\n");
    assert!(body.frame().await.unwrap().is_err());
    drop(body);
    assert!(stub.is_let_go().await);
    assert_eq!(prober.conversions.available_permits(), 1);
}

/// Asks a loopback address for a path; the answer's first line, and the connection still open.
async fn ask(address: &str, path: &str) -> (String, TcpStream) {
    let url = Url::parse(address).unwrap();
    let port = url.port().unwrap();
    let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nhost: x\r\nrange: bytes=0-\r\n\r\n");
    tcp.write_all(request.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    while !got.windows(2).any(|w| w == b"\r\n") {
        assert!(tcp.read_buf(&mut got).await.unwrap() > 0);
    }
    let text = String::from_utf8_lossy(&got);
    (text.lines().next().unwrap().to_string(), tcp)
}

#[tokio::test]
async fn an_address_is_for_one_run_and_one_read_at_a_time() {
    let (stub, port) = Stub::start().await;
    stub.show(endless(json!({})));
    let provider = Arc::new(Provider(detoured(port, LIMITS)));
    let loopback = Loopback::open(remote(), provider).await.unwrap();
    let address = loopback.address.clone();
    let path = Url::parse(&address).unwrap().path().to_string();

    let (status, _) = ask(&address, "/").await;
    assert_eq!(status, "HTTP/1.1 404 Not Found");
    let (status, _) = ask(&address, &path.replace("film", "other")).await;
    assert_eq!(status, "HTTP/1.1 404 Not Found");
    assert_eq!(stub.films.load(Ordering::SeqCst), 0);

    let (status, _first) = ask(&address, &path).await;
    assert_eq!(status, "HTTP/1.1 206 Partial Content");
    let (status, _second) = ask(&address, &path).await;
    assert_eq!(status, "HTTP/1.1 206 Partial Content");
    // The first read's connection ended before the second one's began, or as it did.
    for _ in 0..50 {
        if stub.holding.load(Ordering::SeqCst) == 1 {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(stub.holding.load(Ordering::SeqCst), 1);

    drop(loopback);
    assert!(stub.is_let_go().await);
    let port = Url::parse(&address).unwrap().port().unwrap();
    for _ in 0..50 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            return;
        }
        sleep(Duration::from_millis(20)).await;
    }
    panic!("the address outlives its run");
}

#[test]
fn a_length_is_read_as_javascript_reads_it() {
    for (text, want) in [
        ("5400.123000", "5400.123"),
        ("0", "0"),
        (" 12.250s", "12.25"),
        ("7200.000000", "7200"),
        ("-1.5.5", "-1.5"),
        (".5", "0.5"),
        ("N/A", "null"),
        ("", "null"),
        ("-", "null"),
    ] {
        assert_eq!(duration_json(text).as_deref(), Some(want), "{text}");
    }
}

#[test]
fn only_plain_ranges_are_read() {
    let of = |text: &str| span_of(&HeaderValue::from_str(text).unwrap());
    assert_eq!(of("bytes=0-"), Some((0, None)));
    assert_eq!(of("bytes=5-9"), Some((5, Some(9))));
    for text in ["bytes=-5", "bytes=a-", "bytes=1-2,3-4", "0-1", "bytes=+1-"] {
        assert_eq!(of(text), None, "{text}");
    }
}

#[test]
fn a_playlist_is_known_by_its_start() {
    assert!(is_playlist(b"#EXTM3U\n"));
    assert!(is_playlist(b"\xef\xbb\xbf\r\n #EXTM3U"));
    assert!(!is_playlist(b"\x1aE\xdf\xa3#EXTM3U"));
}
