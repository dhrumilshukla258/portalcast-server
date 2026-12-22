//! What a recording cannot show of media_probe.rs: what a program is given, its limits, and its address.

use super::*;
use crate::testing::programs;
use portalcast_net::testing::sites::{Stub, detoured, facts};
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

/// `n`: which playback of the viewer.
fn whose(n: usize) -> Whose {
    Whose {
        stream: format!("stream {n}"),
        viewer: "nils".into(),
    }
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

/// A track whose first words are there and that then goes on without end.
fn long_track() -> Value {
    endless(json!({ "tracks": { "3": "WEBVTT\n" }, "hang": true }))
}

async fn first_words(body: &mut Body) -> Bytes {
    let first = body.frame().await.unwrap().unwrap();
    first.into_data().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_track_is_broken_off_at_its_limit() {
    let bounds = Bounds {
        conversions: 1,
        turn: Duration::from_millis(100),
        convert: Duration::from_millis(2500),
        ..Bounds::default()
    };
    let (stub, prober) = prober(bounds).await;
    stub.show(long_track());
    let mut body = prober.convert(remote(), 3, whose(1)).await.unwrap();
    let busy = prober.convert(remote(), 3, whose(2)).await;
    assert!(matches!(busy, Err(Failure::Busy)));
    assert_eq!(first_words(&mut body).await, "WEBVTT\n");
    assert!(body.frame().await.unwrap().is_err());
    assert!(body.frame().await.is_none());
    assert!(stub.is_let_go().await);
    assert_eq!(prober.conversions.available_permits(), 1);
}

/// Nobody asks this track's body for more. What it stands idle is counted from its first words, however long the
/// stand-in program takes to say them.
#[tokio::test(flavor = "multi_thread")]
async fn a_track_nobody_reads_ends_for_standing_idle() {
    let bounds = Bounds {
        convert: Duration::from_secs(60),
        idle: Duration::from_secs(1),
        first_words: Duration::from_secs(30),
        ..Bounds::default()
    };
    let (stub, prober) = prober(bounds).await;
    stub.show(long_track());
    let mut body = prober.convert(remote(), 3, whose(1)).await.unwrap();
    assert!(stub.is_let_go().await);
    assert_eq!(prober.conversions.available_permits(), CONVERSIONS);
    assert_eq!(first_words(&mut body).await, "WEBVTT\n");
    assert!(body.frame().await.unwrap().is_err());
}

/// The limit is counted from the start of the program, so this is without one.
#[tokio::test]
async fn a_track_nobody_reads_ends_by_its_limit() {
    let (held, let_go) = tokio::sync::oneshot::channel::<()>();
    let never = async move {
        let _held = held;
        std::future::pending::<Result<Bytes, BoxError>>().await
    };
    let limit = Duration::from_millis(300);
    let never = Late(Some(Box::pin(never))).boxed_unsync();
    let mut body = Leash::new(never, limit, Duration::from_secs(60)).boxed_unsync();
    let let_go = timeout(Duration::from_secs(10), let_go).await;
    assert!(let_go.expect("nobody ended it").is_err());
    assert!(body.frame().await.unwrap().is_err());
    assert!(body.frame().await.is_none());
}

#[tokio::test]
async fn an_app_that_waits_is_not_idle() {
    let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
    let slow = async move {
        let _ = receiver.await;
        Ok::<_, BoxError>(Bytes::from_static(b"late"))
    };
    let slow = Late(Some(Box::pin(slow)));
    let idle = Duration::from_millis(80);
    let mut body = Leash::new(slow.boxed_unsync(), Duration::from_secs(60), idle).boxed_unsync();
    tokio::spawn(async move {
        sleep(Duration::from_millis(400)).await;
        let _ = sender.send(());
    });
    assert_eq!(first_words(&mut body).await, "late");
    assert!(body.frame().await.is_none());
}

type Coming = Pin<Box<dyn Future<Output = Result<Bytes, BoxError>> + Send>>;

/// One piece, when it comes.
struct Late(Option<Coming>);

impl hyper::body::Body for Late {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Polled {
        let Some(coming) = &mut self.0 else {
            return Poll::Ready(None);
        };
        let piece = ready!(coming.as_mut().poll(cx));
        self.0 = None;
        Poll::Ready(Some(piece.map(Frame::data)))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_track_ends_the_oldest_of_its_stream_and_viewer() {
    let (stub, prober) = prober(Bounds::default()).await;
    stub.show(long_track());
    let mut bodies = Vec::new();
    // Three of one stream, then one each of three others: 6 in all, and 4 for the viewer.
    for n in [1, 1, 1, 2, 3, 4] {
        let mut body = prober.convert(remote(), 3, whose(n)).await.unwrap();
        assert_eq!(first_words(&mut body).await, "WEBVTT\n");
        bodies.push(body);
    }
    for (n, body) in bodies.iter_mut().enumerate() {
        let next = timeout(Duration::from_millis(100), body.frame()).await;
        assert_eq!(next.is_ok(), n < 2, "the track {n}");
    }
    assert_eq!(
        prober.conversions.available_permits(),
        CONVERSIONS - FOR_A_VIEWER
    );
    drop(bodies);
    assert!(stub.is_let_go().await);
    assert_eq!(prober.conversions.available_permits(), CONVERSIONS);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_only_node_can_speak_to_is_left_to_it() {
    let (stub, prober) = prober(Bounds::default()).await;
    let mut pages = film(json!({ "tracks": { "3": "WEBVTT\n" } }));
    pages["provider.invalid/movie/7.mkv"]["gzip"] = true.into();
    stub.show(pages);
    let track = prober.convert(remote(), 3, whose(1)).await;
    assert!(matches!(track, Err(Failure::Node("encoding"))));
    assert_eq!(prober.probe(remote()).await, Err(Failure::Node("encoding")));
    // A track that is not there is an empty text, as in Node.
    stub.show(film(json!({ "tracks": {} })));
    let mut body = prober.convert(remote(), 3, whose(1)).await.unwrap();
    assert!(body.frame().await.is_none());
}

/// A long film whose reader jumps while it reads, and falls back when that is refused.
fn jumps(times: u64) -> Value {
    const FROM: u64 = 9_000_000;
    let mut pages = film(json!({ "seek": FROM, "probe": { "format": { "duration": "7" } } }));
    let page = &mut pages["provider.invalid/movie/7.mkv"];
    page["pad"] = 20_000_000.into();
    page["refuse"] = json!({ "from": FROM, "times": times, "status": 458 });
    pages
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_jump_is_tried_again_and_then_the_old_read_goes_on() {
    let (stub, prober) = prober(Bounds::default()).await;
    for (times, asked) in [(0, 2), (1, 3), (99, 5)] {
        stub.show(jumps(times));
        let started = Instant::now();
        // The stand-in says so only when it got every byte from where it was.
        let said = prober.probe(remote()).await;
        assert!(said.unwrap().starts_with("{\"duration\":7,"), "{times}");
        assert!(started.elapsed() < Duration::from_secs(10), "{times}");
        assert_eq!(stub.films.load(Ordering::SeqCst), asked, "{times}");
    }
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

    let (status, mut first) = ask(&address, &path).await;
    assert_eq!(status, "HTTP/1.1 206 Partial Content");
    let (status, _second) = ask(&address, &path).await;
    assert_eq!(status, "HTTP/1.1 206 Partial Content");
    // Whoever waits on the first read hears at once that it is over.
    let mut rest = Vec::new();
    let ended = timeout(Duration::from_secs(2), first.read_to_end(&mut rest)).await;
    assert!(ended.is_ok(), "the first read hangs");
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
