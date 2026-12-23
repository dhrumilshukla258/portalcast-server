//! outbound_way.rs: how the variables are read, and requests through a stand-in proxy on this machine.

use super::*;
use crate::upstream::{Ask, Facts, Limits, Place, Reach, Resolver, Upstream};
use http_body_util::BodyExt;
use hyper::header::HeaderMap;
use std::sync::Mutex;
use tokio::net::TcpListener;

fn ways(set: &[(&str, &str)]) -> Result<Ways, String> {
    Ways::read(|name| {
        let found = set.iter().find(|(known, _)| *known == name);
        found.map(|(_, value)| value.to_string())
    })
}

fn goes_direct(no_proxy: &str, by: By, address: &str) -> bool {
    let ways = ways(&[
        ("HTTP_PROXY", "http://proxy.invalid:3128"),
        ("NODE_USE_ENV_PROXY", "1"),
        ("https_proxy", "http://proxy.invalid:3128"),
        ("NO_PROXY", no_proxy),
    ]);
    let url = Url::parse(address).unwrap();
    let port = url.port_or_known_default().unwrap();
    let is_https = url.scheme() == "https";
    let way = ways
        .unwrap()
        .to(by, is_https, url.host_str().unwrap(), port);
    way.is_none()
}

/// axios 1.20 (proxy-from-env and its own shouldBypassProxy): either of the two lets a request go direct.
#[test]
fn exceptions_are_read_as_axios_reads_them() {
    for (no_proxy, address, wanted) in [
        ("", "http://a.example.org/", false),
        ("*", "http://a.example.org/", true),
        ("other.example.org, *", "http://a.example.org/", true),
        ("example.org", "http://example.org/", true),
        ("EXAMPLE.org", "http://Example.ORG./", true),
        ("example.org", "http://a.example.org/", false),
        (".example.org", "http://a.example.org/", true),
        (".example.org", "http://example.org/", false),
        ("*.example.org", "http://a.b.example.org/", true),
        ("*.example.org", "http://example.org/", false),
        ("*example.org", "http://anexample.org/", true),
        ("one.invalid two.invalid", "https://two.invalid/", true),
        ("example.org:8080", "http://example.org:8080/", true),
        ("example.org:8080", "http://example.org/", false),
        ("example.org:443", "https://example.org/", true),
        ("10.0.0.0/8", "http://10.200.3.4/", true),
        ("10.0.0.0/8", "http://11.0.0.1/", false),
        ("192.168.1.128/25", "http://192.168.1.127/", false),
        ("0.0.0.0/0", "http://203.0.113.9/", true),
        ("0.0.0.0/0", "http://[2001:db8::1]/", false),
        ("10.0.0.0/33", "http://10.0.0.1/", false),
        ("10.0.0.0/8", "http://ten.invalid/", false),
        ("2001:db8::/32", "http://[2001:db8:1::5]/", true),
        ("::ffff:10.0.0.0/104", "http://10.1.1.1/", true),
        ("[2001:db8::1]:8080", "http://[2001:db8::1]:8080/", true),
        ("2001:db8::1", "http://[2001:db8::1]/", true),
        ("192.168.1.5", "http://[::ffff:192.168.1.5]/", true),
        ("localhost", "http://127.0.0.1:9/", true),
        ("127.1", "http://127.0.0.1/", true),
        ("192.168.1.1-192.168.1.9", "http://192.168.1.5/", true),
        ("192.168.1.1-192.168.1.9", "http://192.168.1.10/", false),
    ] {
        let got = goes_direct(no_proxy, By::Axios, address);
        assert_eq!(got, wanted, "{no_proxy:?} {address}");
    }
}

/// undici's EnvHttpProxyAgent: a name stands for all below it.
#[test]
fn exceptions_are_read_as_fetch_reads_them() {
    for (no_proxy, address, wanted) in [
        ("example.org", "http://a.example.org/", true),
        (".example.org", "http://example.org/", true),
        ("*.example.org", "http://a.example.org/", true),
        ("example.org", "http://anexample.org/", false),
        ("example.org:81", "http://a.example.org/", false),
    ] {
        let got = goes_direct(no_proxy, By::Fetch, address);
        assert_eq!(got, wanted, "{no_proxy:?} {address}");
    }
}

#[test]
fn each_client_has_its_own_variables() {
    let way = |set: &[(&str, &str)], by, is_https| {
        let way = ways(set).unwrap().to(by, is_https, "a.example.org", 80);
        way.map(|proxy| (proxy.host.clone(), proxy.port, proxy.is_https))
    };
    let plain = Some(("one.invalid".to_string(), 3128, false));
    let http = [("HTTP_PROXY", "one.invalid:3128")];
    assert_eq!(way(&http, By::Axios, false), plain);
    assert_eq!(way(&http, By::Axios, true), None);
    assert_eq!(way(&http, By::Fetch, false), None);
    let all = [("all_proxy", "http://one.invalid:3128")];
    assert_eq!(way(&all, By::Axios, true), plain);
    assert_eq!(way(&all, By::Fetch, true), None);
    let fetch = [http[0], ("NODE_USE_ENV_PROXY", "1")];
    assert_eq!(way(&fetch, By::Fetch, true), plain);
    // Small letters first; an empty one is none.
    let both = [("HTTP_PROXY", "http://two.invalid"), ("http_proxy", "")];
    let two = Some(("two.invalid".to_string(), 80, false));
    assert_eq!(way(&both, By::Axios, false), two);
    // Without a scheme: that of what is asked for.
    let secure = [("HTTPS_PROXY", "one.invalid:3129")];
    let wanted = Some(("one.invalid".to_string(), 3129, true));
    assert_eq!(way(&secure, By::Axios, true), wanted);
    assert!(!ways(&[("NO_PROXY", "*")]).unwrap().is_any());
}

#[test]
fn what_is_wrong_is_said_without_the_value() {
    for value in ["socks5://user:word@one.invalid", "http://", "ht tp://word"] {
        let why = ways(&[("HTTPS_PROXY", value)]).err().expect(value);
        assert!(why.starts_with("HTTPS_PROXY is not"), "{why}");
        assert!(!why.contains("word") && !why.contains("invalid"), "{why}");
    }
}

#[test]
fn a_name_without_an_address_is_judged_by_how_it_is_written() {
    for name in ["localhost", "a.localhost"] {
        assert_eq!(near(name), Some(Near::ThisMachine), "{name}");
    }
    for name in ["nas", "nas.local", "box.home.arpa", "db.internal"] {
        assert_eq!(near(name), Some(Near::Home), "{name}");
    }
    for name in ["example.org", "local.example.org", "mylan.example"] {
        assert_eq!(near(name), None, "{name}");
    }
}

type Heard = Arc<Mutex<Vec<String>>>;

/// A proxy that notes what it is asked (first line and `Proxy-Authorization`), and answers `connect` to a CONNECT.
/// After a 200 it is the other side itself. Every other request is answered with "far".
async fn stand_in(connect: &'static str) -> (u16, Heard) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Heard::default();
    let log = heard.clone();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                while let Some(head) = head_of(&mut tcp).await {
                    let mut lines = head.lines();
                    let first = lines.next().unwrap().to_string();
                    let account = lines.find(|line| {
                        let line = line.to_ascii_lowercase();
                        line.starts_with("proxy-authorization:")
                    });
                    let answer = if first.starts_with("CONNECT ") {
                        connect
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nfar"
                    };
                    let line = match account.and_then(|line| line.split_once(' ')) {
                        Some((_, account)) => format!("{first} | {account}"),
                        None => first,
                    };
                    log.lock().unwrap().push(line);
                    if tcp.write_all(answer.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, heard)
}

async fn head_of(tcp: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(tcp.read_u8().await.ok()?);
    }
    String::from_utf8(head).ok()
}

/// base64 of `user:p@ss`, as `through` has it.
const ACCOUNT: &str = "Basic dXNlcjpwQHNz";

fn through(port: u16) -> Arc<Ways> {
    let proxy = format!("http://user:p%40ss@127.0.0.1:{port}");
    let set = [
        ("HTTP_PROXY", proxy.as_str()),
        ("HTTPS_PROXY", proxy.as_str()),
    ];
    Arc::new(ways(&set).unwrap())
}

/// `far.invalid` is on the internet, `nas.invalid` and `provider.invalid` are at home; other names have no address.
fn client(port: u16) -> Arc<Upstream> {
    client_that(port, false)
}

fn client_that(port: u16, proxy_resolves: bool) -> Arc<Upstream> {
    let mut resolver = Resolver::with(Arc::new(|name: &str| match name {
        "far.invalid" => Ok(vec!["203.0.113.10".parse().unwrap()]),
        "two.invalid" => Ok(vec![
            "2001:db9::7".parse().unwrap(),
            "192.168.1.6".parse().unwrap(),
            "203.0.113.11".parse().unwrap(),
        ]),
        "nas.invalid" | "provider.invalid" => Ok(vec!["192.168.1.5".parse().unwrap()]),
        _ => Err(std::io::Error::other("no such name")),
    }));
    resolver.proxy_resolves = proxy_resolves;
    Upstream::by_ways(Arc::new(resolver), Limits::IMAGES, By::Axios, through(port))
}

async fn asked(
    client: &Arc<Upstream>,
    address: &str,
    reach: Reach,
    facts: &Facts,
) -> Result<String, Failed> {
    let url = Url::parse(address).unwrap();
    let ask = Ask {
        method: hyper::Method::GET,
        url: &url,
        headers: HeaderMap::new(),
        body: None,
        reach,
        first_byte: None,
    };
    let got = client.open(ask, facts).await?;
    let body = got.body.collect().await.map_err(|_| Failed::Closed)?;
    Ok(String::from_utf8_lossy(&body.to_bytes()).into_owned())
}

const OPENED: &str = "HTTP/1.1 200 Connection established\r\n\r\n";
const RELAY: Reach = Reach::Relay {
    home_network: false,
};

#[tokio::test]
async fn an_http_address_goes_to_the_address_that_was_checked() {
    let (port, heard) = stand_in(OPENED).await;
    let client = client(port);
    let facts = Facts::default();
    let address = "http://far.invalid:8080/a?b=1#c";
    for _ in 0..2 {
        let got = asked(&client, address, Reach::Public, &facts).await;
        assert_eq!(got.as_deref(), Ok("far"));
    }
    // One connection for both, in which nothing is for the proxy any more.
    let get = "GET /a?b=1 HTTP/1.1".to_string();
    let connect = format!("CONNECT 203.0.113.10:8080 HTTP/1.1 | {ACCOUNT}");
    assert_eq!(*heard.lock().unwrap(), [connect, get.clone(), get]);
}

/// `PORTALCAST_PROXY_RESOLVES=1`: as Node does it.
#[tokio::test]
async fn an_http_address_can_be_asked_of_the_proxy() {
    let (port, heard) = stand_in("").await;
    let client = client_that(port, true);
    let facts = Facts::default();
    let address = "http://far.invalid:8080/a?b=1#c";
    for _ in 0..2 {
        let got = asked(&client, address, Reach::Public, &facts).await;
        assert_eq!(got.as_deref(), Ok("far"));
    }
    let wanted = format!("GET http://far.invalid:8080/a?b=1 HTTP/1.1 | {ACCOUNT}");
    assert_eq!(*heard.lock().unwrap(), [wanted.clone(), wanted]);
}

#[tokio::test]
async fn a_proxy_for_port_443_only_is_told_apart() {
    for (answer, is_named) in [
        ("HTTP/1.1 403 Forbidden\r\n\r\n", true),
        ("HTTP/1.1 405 Method Not Allowed\r\n\r\n", true),
        ("HTTP/1.1 407 Proxy Authentication Required\r\n\r\n", false),
        ("HTTP/1.1 502 Bad Gateway\r\n\r\n", false),
    ] {
        let (port, heard) = stand_in(answer).await;
        let facts = Facts::default();
        let got = asked(&client(port), "http://far.invalid/", Reach::Public, &facts).await;
        let why = got.unwrap_err().to_string();
        assert_eq!(
            why.contains("PORTALCAST_PROXY_RESOLVES=1"),
            is_named,
            "{why}"
        );
        // Never by name after all.
        assert_eq!(heard.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn where_a_request_may_lead_is_checked_with_a_proxy_too() {
    let (port, heard) = stand_in(OPENED).await;
    let client = client(port);
    let provider = Place {
        host: "provider.invalid".into(),
        port: 80,
    };
    let facts = Facts {
        provider: Some(provider),
        ..Facts::default()
    };
    let nobody = Facts::default();
    let home = || Err(Failed::Refused { home: true });
    let here = || Err(Failed::Refused { home: false });
    let none = || Err(Failed::Lookup);
    let gone = Facts {
        provider: Some(Place {
            host: "gone.invalid".into(),
            port: 80,
        }),
        ..Facts::default()
    };
    let far = || Ok("far".to_string());
    for (address, reach, facts, wanted) in [
        // It leads home as seen from here.
        ("http://nas.invalid/", Reach::Public, &nobody, home()),
        ("http://nas.invalid/", RELAY, &nobody, home()),
        ("http://192.168.1.9/", Reach::Public, &nobody, home()),
        ("http://127.0.0.1/", RELAY, &nobody, here()),
        ("http://127.0.0.1../", RELAY, &nobody, here()),
        // No address here.
        ("http://unknown.invalid/", Reach::Public, &nobody, none()),
        ("http://unknown.invalid/", RELAY, &facts, none()),
        ("https://unknown.invalid/", RELAY, &facts, none()),
        ("http://nas.lan../", RELAY, &facts, none()),
        // The provider's own.
        ("http://provider.invalid/", RELAY, &facts, far()),
        ("http://gone.invalid/", RELAY, &gone, far()),
        ("http://gone.invalid/", Reach::Public, &gone, none()),
    ] {
        let got = asked(&client, address, reach, facts).await;
        assert_eq!(got, wanted, "{address} {reach:?}");
    }
    let wanted = [
        format!("CONNECT 192.168.1.5:80 HTTP/1.1 | {ACCOUNT}"),
        "GET / HTTP/1.1".to_string(),
        // Without an address: by name.
        format!("GET http://gone.invalid/ HTTP/1.1 | {ACCOUNT}"),
    ];
    assert_eq!(*heard.lock().unwrap(), wanted);
}

/// `PORTALCAST_PROXY_RESOLVES=1`: names without an address here are the proxy's to look up, but for those that say
/// themselves where they are.
#[tokio::test]
async fn the_proxy_may_be_left_to_resolve() {
    let (port, heard) = stand_in("").await;
    let client = client_that(port, true);
    let facts = Facts::default();
    let home = || Err(Failed::Refused { home: true });
    for (address, reach, wanted) in [
        (
            "http://unknown.invalid../",
            Reach::Public,
            Ok("far".to_string()),
        ),
        (
            "http://localhost../",
            Reach::Public,
            Err(Failed::Refused { home: false }),
        ),
        ("http://nas.lan../", RELAY, home()),
        ("http://nas.lan/", Reach::Public, home()),
        // What has an address here is still checked.
        ("http://nas.invalid/", RELAY, home()),
    ] {
        let got = asked(&client, address, reach, &facts).await;
        assert_eq!(got, wanted, "{address}");
    }
    // The name as it was judged.
    let wanted = format!("GET http://unknown.invalid/ HTTP/1.1 | {ACCOUNT}");
    assert_eq!(*heard.lock().unwrap(), [wanted]);
}

/// The proxy never hears the name of an https address, and only addresses that passed the check.
#[tokio::test]
async fn the_proxy_connects_to_the_address_that_was_checked() {
    let (port, heard) = stand_in("HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
    let facts = Facts::default();
    let client = client(port);
    let got = asked(&client, "https://two.invalid/", Reach::Public, &facts).await;
    assert_eq!(got, Err(refused(502)));
    let connect = |to: &str| format!("CONNECT {to}:443 HTTP/1.1 | {ACCOUNT}");
    let wanted = [connect("203.0.113.11"), connect("[2001:db9::7]")];
    assert_eq!(*heard.lock().unwrap(), wanted);
}

/// Names whose lookups hang take every place: another name is not let through for that, whoever resolves.
#[tokio::test]
async fn too_many_lookups_decide_nothing() {
    let (port, heard) = stand_in("").await;
    let mut resolver = Resolver::with(Arc::new(|_: &str| {
        std::thread::sleep(Duration::from_secs(2));
        Err(std::io::Error::other("nobody there"))
    }));
    resolver.proxied_limit = Duration::from_millis(100);
    resolver.proxy_resolves = true;
    let ways = through(port);
    let client = Upstream::by_ways(Arc::new(resolver), Limits::IMAGES, By::Axios, ways);
    let facts = Facts::default();
    let mut hanging = tokio::task::JoinSet::new();
    for i in 0..4 {
        let client = client.clone();
        hanging.spawn(async move {
            let address = format!("http://slow{i}.invalid/");
            asked(&client, &address, Reach::Public, &Facts::default()).await
        });
    }
    while hanging.join_next().await.is_some() {}
    let before = heard.lock().unwrap().len();
    let got = asked(&client, "http://next.invalid/", Reach::Public, &facts).await;
    assert_eq!(got, Err(Failed::Busy));
    assert_eq!(heard.lock().unwrap().len(), before);
}

/// A name server that never answers does not hold a request up for long, where the proxy has one of its own.
#[tokio::test]
async fn a_silent_name_server_is_waited_for_once() {
    let (port, _) = stand_in("").await;
    let asks = Arc::new(Mutex::new(0));
    let count = asks.clone();
    let mut resolver = Resolver::with(Arc::new(move |_: &str| {
        *count.lock().unwrap() += 1;
        std::thread::sleep(Duration::from_secs(1));
        Err(std::io::Error::other("nobody there"))
    }));
    resolver.proxied_limit = Duration::from_millis(100);
    resolver.proxy_resolves = true;
    let ways = through(port);
    let client = Upstream::by_ways(Arc::new(resolver), Limits::IMAGES, By::Axios, ways);
    for _ in 0..3 {
        let facts = Facts::default();
        let got = asked(&client, "http://slow.invalid/", Reach::Public, &facts).await;
        assert_eq!(got.as_deref(), Ok("far"));
    }
    assert_eq!(*asks.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_proxy_that_refuses_says_so() {
    let odd = || Failed::Proxy("its answer is not one of a proxy".into());
    for (answer, wanted) in [
        (
            "HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 2\r\n\r\nno",
            refused(407),
        ),
        ("HTTP/1.0 403 Forbidden\r\n\r\n", refused(403)),
        ("HTTP/1.1 200 OK\r\n\r\nmore", odd()),
        ("SSH-2.0-server\r\n\r\n", odd()),
    ] {
        let (port, heard) = stand_in(answer).await;
        let client = client(port);
        let facts = Facts::default();
        let got = asked(&client, "https://far.invalid/a", Reach::Public, &facts).await;
        assert_eq!(got, Err(wanted), "{answer:?}");
        let line = format!("CONNECT 203.0.113.10:443 HTTP/1.1 | {ACCOUNT}");
        assert_eq!(*heard.lock().unwrap(), [line]);
    }
    // Nobody there.
    let facts = Facts::default();
    let got = asked(&client(1), "https://far.invalid/", Reach::Public, &facts).await;
    let why = got.unwrap_err().to_string();
    assert!(
        why.starts_with("the outbound proxy: no connection"),
        "{why}"
    );
    assert!(!why.contains("127.0.0.1") && !why.contains("user"), "{why}");
}

/// Once open, the connection is the other side's: what is written comes there, and back.
#[tokio::test]
async fn an_opened_connection_leads_through() {
    let (port, heard) = stand_in(OPENED).await;
    let proxy = through(port).to(By::Axios, true, "[2001:db8::1]", 8443);
    let opened = proxy.unwrap().open(Some(("2001:db8::1", 8443))).await;
    let mut wire = opened.expect("a connection");
    wire.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
    let mut answer = [0_u8; 15];
    wire.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200 OK");
    let heard = heard.lock().unwrap();
    assert!(heard[0].starts_with("CONNECT [2001:db8::1]:8443 HTTP/1.1"));
    // The account is for the proxy only.
    assert_eq!(heard[1], "GET / HTTP/1.1");
}

#[test]
fn an_account_in_an_address_goes_out_as_a_header() {
    let of = |address: &str| {
        let header = account_header(&Url::parse(address).unwrap()).unwrap();
        assert!(header.is_sensitive());
        header.to_str().unwrap().to_string()
    };
    // As it is read, not as it is written: `ann:p@ss`.
    assert_eq!(
        of("http://ann:p%40ss@host.invalid/a.ts"),
        "Basic YW5uOnBAc3M="
    );
    assert_eq!(of("http://ann@host.invalid/a.ts"), "Basic YW5uOg==");
}
