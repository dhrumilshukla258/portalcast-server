//! Files from a stand-in portal and a stand-in file server, both on one port of this machine: whatever
//! name a link has, the connection goes there (upstream.rs `Detour`).

use super::*;
use crate::provider_json::read_body;
use crate::provider_pace::{Knobs, Later, SystemClock};
use crate::provider_stalker::Stalker;
use crate::provider_stalker::tests::{TestMemory, profile_of};
use crate::provider_wire::{Broken, Reply, Wire, WireAsk};
use crate::upstream::Detour;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The portal's API: a session, and the links it gives, one after the other.
struct Links(Mutex<Vec<&'static str>>);

impl Wire for Links {
    fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>> {
        let body = if ask.url.contains("action=handshake") {
            json!({ "js": { "token": "a session" } })
        } else if ask.url.contains("action=create_link") {
            let mut links = self.0.lock().unwrap();
            json!({ "js": { "cmd": links.remove(0) } })
        } else {
            json!({ "js": { "id": 7 } })
        };
        let data = read_body(body.to_string().into()).unwrap();
        Box::pin(async move {
            Ok(Reply {
                status: 200,
                retry_after: None,
                data,
            })
        })
    }
}

type Heard = Arc<Mutex<Vec<String>>>;

/// A server that answers `path` with what `files` has for it.
async fn server(files: &'static [(&'static str, &'static str, &'static str)]) -> (u16, Heard) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Heard::default();
    let noted = heard.clone();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let noted = noted.clone();
            tokio::spawn(async move {
                let mut got = Vec::new();
                while let Ok(1..) = tcp.read_buf(&mut got).await {
                    if !got.ends_with(b"\r\n\r\n") {
                        continue;
                    }
                    let head = String::from_utf8(std::mem::take(&mut got)).unwrap();
                    let path = head.split(' ').nth(1).unwrap();
                    let path = path.split('?').next().unwrap().to_string();
                    noted.lock().unwrap().push(head);
                    let file = files.iter().find(|(name, ..)| *name == path);
                    let (_, first, body) = file.copied().unwrap_or(("", "404 Not Found", ""));
                    let length = body.len();
                    let answer =
                        format!("HTTP/1.1 {first}\r\nContent-Length: {length}\r\n\r\n{body}");
                    let _ = tcp.write_all(answer.as_bytes()).await;
                }
            });
        }
    });
    (port, heard)
}

/// What was got: the status, the name's ending and the bytes; and what the server heard.
async fn got(
    files: &'static [(&'static str, &'static str, &'static str)],
    links: &[&'static str],
    asked: Value,
) -> (Option<(u16, String, String)>, Vec<String>) {
    let (port, heard) = server(files).await;
    let names = ["portal.invalid", "files.invalid"];
    let names = names.map(|n| (n.to_string(), vec!["1.1.1.1".parse().unwrap()]));
    let detour = Detour {
        port,
        dead: Vec::new(),
        connected: Arc::default(),
    };
    let files = Files {
        upstream: Upstream::detoured(HashMap::from(names), Limits::IMAGES, detour),
        power: Power::ON,
    };
    let stalker = Stalker::new(
        Arc::new(Links(Mutex::new(links.to_vec()))),
        Arc::new(SystemClock::default()),
        Arc::new(TestMemory::default()),
        Arc::new(Knobs::default),
    );
    stalker.start(Some(profile_of(&Value::Null, 0)));
    let session = stalker.session().unwrap();
    let file = match files.file(&session, &asked).await.unwrap() {
        None => None,
        Some(answer) => {
            let status = answer.status().as_u16();
            let ending = answer.headers()[ENDING].to_str().unwrap().to_string();
            let bytes = answer.into_body().collect().await.unwrap().to_bytes();
            Some((status, ending, String::from_utf8(bytes.to_vec()).unwrap()))
        }
    };
    let heard = heard.lock().unwrap().clone();
    (file, heard)
}

fn film() -> Value {
    json!({ "id": "5", "series": "0", "isSeries": false })
}

/// Nothing in it says who asks.
fn is_nobodys(head: &str) -> bool {
    let head = head.to_lowercase();
    let secrets = [
        "mac=",
        "00:1a",
        "00%3a1a",
        "session",
        "cookie",
        "authorization",
        "x-user",
    ];
    head.contains("user-agent") && !secrets.iter().any(|secret| head.contains(secret))
}

#[tokio::test]
async fn a_file_server_is_not_told_who_asks() {
    let files = &[("/a/film.mkv", "200 OK", "the film")];
    let link = "ffmpeg http://files.invalid/a/film.mkv?k=1";
    let (file, heard) = got(files, &[link], film()).await;
    assert_eq!(file, Some((200, "mkv".into(), "the film".into())));
    // Once, not twice.
    assert_eq!(heard.len(), 1);
    assert!(heard[0].starts_with("GET /a/film.mkv?k=1 HTTP/1.1\r\n"));
    assert!(is_nobodys(&heard[0]), "{}", heard[0]);
}

/// A download that goes on after a pause: where, and in which file, is asked of whoever has the file, also behind a
/// redirect. A playlist has no such place.
#[tokio::test]
async fn a_paused_file_goes_on_where_it_was() {
    let files = &[
        (
            "/get.php",
            "302 Found\r\nLocation: http://files.invalid/film.mp4",
            "",
        ),
        (
            "/film.mp4",
            "206 Partial Content\r\nContent-Range: bytes 4-7/8",
            "film",
        ),
        ("/list.m3u8", "200 OK", "#EXTM3U\n1.ts\n"),
        ("/1.ts", "200 OK", "one"),
    ];
    let mut asked = film();
    asked["range"] = "bytes=4-".into();
    asked["ifRange"] = "\"abc\"".into();
    let link = "http://portal.invalid/get.php?f=1";
    let (file, heard) = got(files, &[link], asked.clone()).await;
    // Named as the whole file is, and as Node names it: by the link, whose ending is no video's here.
    assert_eq!(file, Some((206, "mp4".into(), "film".into())));
    assert_eq!(heard.len(), 2);
    for head in &heard {
        let head = head.to_lowercase();
        assert!(head.contains("\r\nrange: bytes=4-\r\n"), "{head}");
        assert!(head.contains("\r\nif-range: \"abc\"\r\n"), "{head}");
    }
    let (file, heard) = got(files, &["http://files.invalid/list.m3u8"], asked).await;
    assert_eq!(file, Some((200, "ts".into(), "one".into())));
    let has_range = |head: &String| head.to_lowercase().contains("range:");
    assert!(!heard.iter().any(has_range), "{heard:?}");
}

/// The portal's own file: the portal knows its device. Then it sends on to another host.
#[tokio::test]
async fn a_redirect_leaves_the_session_behind() {
    let files = &[
        (
            "/get.php",
            "302 Found\r\nLocation: http://files.invalid/film.mp4",
            "",
        ),
        ("/film.mp4", "200 OK", "the film"),
    ];
    let (file, heard) = got(files, &["http://portal.invalid/get.php?f=1"], film()).await;
    assert_eq!(file, Some((200, "mp4".into(), "the film".into())));
    assert_eq!(heard.len(), 2);
    let own = &heard[0];
    assert!(own.starts_with("GET /get.php?f=1&mac=00:1A:79:00:00:01&token=a+session HTTP"));
    assert!(
        own.to_lowercase()
            .contains("authorization: bearer a session")
    );
    assert!(own.to_lowercase().contains("cookie: mac="));
    assert!(is_nobodys(&heard[1]), "{}", heard[1]);
}

/// A playlist of qualities, its segments one after the other; what stands after the `?` goes with them.
#[tokio::test]
async fn a_playlist_becomes_one_file() {
    let files = &[
        (
            "/v/index.m3u8",
            "200 OK",
            "#EXTM3U\n#EXT-X-STREAM-INF:X\nlow/list.m3u8\n",
        ),
        (
            "/v/low/list.m3u8",
            "200 OK",
            "#EXTM3U\n#EXTINF:4,\n1.ts\n#EXTINF:4,\n/x/2.ts?own=1\n",
        ),
        ("/v/low/1.ts", "200 OK", "one "),
        ("/v/low//x/2.ts", "200 OK", "two"),
    ];
    let link = "http://files.invalid/v/index.m3u8?key=9";
    let (file, heard) = got(files, &[link], film()).await;
    assert_eq!(file, Some((200, "ts".into(), "one two".into())));
    let asked: Vec<_> = heard.iter().map(|h| h.split(' ').nth(1).unwrap()).collect();
    let want = [
        "/v/index.m3u8?key=9",
        "/v/low/list.m3u8?key=9",
        "/v/low/1.ts?key=9",
        "/v/low//x/2.ts?own=1",
    ];
    assert_eq!(asked, want);
    assert!(heard.iter().all(|head| is_nobodys(head)));
}

/// Not to be had as a download: as it is played, then. And neither way.
#[tokio::test]
async fn what_is_no_download_is_taken_as_it_is_played() {
    let files = &[
        ("/none.mp4", "200 OK", "error: nothing_to_play"),
        ("/film.mp4", "200 OK", "the film"),
    ];
    let none = "http://files.invalid/none.mp4";
    let film_link = "http://files.invalid/film.mp4";
    let (file, _) = got(files, &[none, film_link], film()).await;
    assert_eq!(file.unwrap().2, "the film");
    let gone = "http://files.invalid/gone.mp4";
    let (file, _) = got(files, &[gone, film_link], film()).await;
    assert_eq!(file.unwrap().2, "the film");
    let said = "http://portal.invalid/?error=nothing_to_play";
    let (file, heard) = got(files, &[said, ""], film()).await;
    assert_eq!(file, None);
    assert!(heard.is_empty());
    // By its path at the portal, as old links have it.
    let path = json!({ "path": "/film.mp4" });
    let files = &[("/stalker_portal/film.mp4", "206 Partial Content", "a part")];
    let (file, heard) = got(files, &[], path).await;
    assert_eq!(file, Some((206, "mp4".into(), "a part".into())));
    assert!(heard[0].contains("token=a+session"));
}

/// Whether the provider is there: any answer says so, and nothing in the question says who asks.
#[tokio::test]
async fn a_knock_is_nobodys() {
    let (port, heard) = server(&[]).await;
    let names = [(
        "portal.invalid".to_string(),
        vec!["1.1.1.1".parse().unwrap()],
    )];
    let detour = Detour {
        port,
        dead: Vec::new(),
        connected: Arc::default(),
    };
    let files = Files {
        upstream: Upstream::detoured(HashMap::from(names), Limits::IMAGES, detour),
        power: Power::ON,
    };
    let there = profile_of(&Value::Null, 0).facts();
    assert!(files.knock(&there, true).await, "a 404 is an answer");
    let nowhere = profile_of(&json!({ "hostname": "none.invalid" }), 0).facts();
    assert!(!files.knock(&nowhere, true).await);
    let heard = heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 1);
    assert!(heard[0].starts_with("GET / HTTP/1.1\r\n"));
    assert!(!heard[0].to_lowercase().contains("mac"));
}

#[test]
fn addresses_are_read_as_node_reads_them() {
    let (root, base) = ("http://p.invalid:80", "http://p.invalid:80/portal");
    let read = |cmd: &str| address_in(cmd, root, base).unwrap_or_default();
    for (cmd, want) in [
        ("ffmpeg http://f.invalid/a b", "http://f.invalid/a"),
        ("x \"https://f.invalid/a\"", "https://f.invalid/a"),
        (" /portal/x.mpg ", "http://p.invalid:80/portal/x.mpg"),
        ("/media/x.mpg", "http://p.invalid:80/portal/media/x.mpg"),
        ("auto media/x.mpg", "http://p.invalid:80/portal/media/x.mpg"),
        ("  ", ""),
    ] {
        assert_eq!(read(cmd), want, "{cmd}");
    }
    let bare = address_in("/x.ts", root, root);
    assert_eq!(bare.as_deref(), Some("http://p.invalid:80/x.ts"));
    for (url, want) in [
        ("http://f.invalid/a.mkv?x=.b", "mkv"),
        ("http://f.invalid/a", "mp4"),
        ("http://f.invalid/a.b/c", "mp4"),
        ("http://f.invalid/a.long1", "mp4"),
        ("http://f.invalid/a.MKV", "MKV"),
        ("http://f.invalid/a.exe", "mp4"),
        ("http://f.invalid/a.html", "mp4"),
    ] {
        assert_eq!(ending_of(url), want, "{url}");
    }
    assert_eq!(lines_of("#EXTM3U\n", "http://f.invalid/a"), Lines::Nothing);
    // The query stays with the host that gave it.
    let list = "a.ts\nhttp://f.invalid/b.ts\nhttp://g.invalid/c.ts\nhttp://g.invalid/d.ts?e=1";
    let want = [
        "http://f.invalid/v/a.ts?key=9",
        "http://f.invalid/b.ts?key=9",
        "http://g.invalid/c.ts",
        "http://g.invalid/d.ts?e=1",
    ];
    let found = lines_of(list, "http://f.invalid/v/list.m3u8?key=9");
    assert_eq!(found, Lines::Segments(want.map(String::from).to_vec()));
    // Short lines that a long query makes large: refused before they fill the memory.
    let long = format!("http://f.invalid/a?{}", "k".repeat(4000));
    assert_eq!(lines_of(&"a\n".repeat(100_000), &long), Lines::Nothing);
    let Lines::Segments(film) = lines_of(&"a\n".repeat(7200), &long[..300]) else {
        panic!("a film of four hours");
    };
    assert_eq!(film.len(), 7200);
}
