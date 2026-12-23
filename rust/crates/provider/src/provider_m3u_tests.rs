//! Replays rust/tests/cases/provider-m3u-client.json: every download, every answer, the waits and the file
//! that is kept, on a clock of its own. Then what is not in it.

use super::*;
use crate::provider_pace::Later;
use crate::provider_stalker::tests::{TestClock, profile_of};
use crate::provider_wire::CUT;
use crate::settings::js_trim;
use tokio::sync::mpsc;

const START: u64 = 1_800_000_000_000;

fn recorded() -> Value {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("rust/tests/cases/provider-m3u-client.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// What the addresses give, and what was asked for.
#[derive(Default)]
struct TestFiles {
    pages: Mutex<Value>,
    asked: Mutex<Vec<WireAsk>>,
}

impl TestFiles {
    /// The addresses asked for since the last call.
    fn asked(&self) -> Vec<String> {
        let asked = std::mem::take(&mut *locked(&self.asked));
        asked.into_iter().map(|ask| ask.url).collect()
    }

    fn give(&self, pages: &Value) {
        let mut all = locked(&self.pages);
        for (url, page) in pages.as_object().into_iter().flatten() {
            all[url] = page.clone();
        }
    }
}

impl Downloads for TestFiles {
    fn open(&self, ask: WireAsk) -> Later<Result<Download, Broken>> {
        let page = locked(&self.pages)[&ask.url].clone();
        locked(&self.asked).push(ask);
        Box::pin(async move {
            if page.is_null() {
                return Err(Broken::new("ECONNREFUSED", true, true));
            }
            let body = match page["b64"].as_str() {
                Some(packed) => crate::crypto::base64_decode(packed).unwrap(),
                None => page["text"].as_str().unwrap_or_default().into(),
            };
            let is_cut = page["cut"] == true;
            let end = if is_cut { body.len() / 2 } else { body.len() };
            let (pipe, pieces) = mpsc::channel(2);
            tokio::spawn(async move {
                for piece in body[..end].chunks(1000) {
                    if pipe.send(Ok(Bytes::copy_from_slice(piece))).await.is_err() {
                        return;
                    }
                }
                if is_cut {
                    let _ = pipe.send(Err(CUT)).await;
                }
            });
            Ok(Download {
                status: page["status"].as_u64().unwrap_or(200) as u16,
                coding: page["coding"].as_str().unwrap_or_default().into(),
                pieces,
            })
        })
    }
}

struct World {
    files: Arc<TestFiles>,
    clock: Arc<TestClock>,
    data: PathBuf,
    profile: Profile,
    m3u: M3u,
}

impl World {
    fn new(name: &str, changes: &Value, slot: u64, pages: &Value) -> World {
        let mut profile = profile_of(&json!({}), slot);
        let text = |name: &str| changes[name].as_str().map(|text| js_trim(text).to_string());
        profile.kind = Kind::M3u;
        profile.m3u_url = text("m3uUrl").unwrap_or("http://lists.invalid/get.php?u=ann".into());
        profile.xmltv_url = text("xmltvUrl").unwrap_or_default();
        profile.user_agent = text("userAgent").unwrap_or_default();
        let name = format!("provider-m3u-{name}-{}", std::process::id());
        let data = crate::db::test_folder().join(name);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let files = Arc::new(TestFiles {
            pages: Mutex::new(json!({})),
            ..TestFiles::default()
        });
        files.give(pages);
        let clock = TestClock::at(START);
        let m3u = M3u::new(files.clone(), clock.clone(), data.clone());
        m3u.start(Some(profile.clone()));
        World {
            files,
            clock,
            data,
            profile,
            m3u,
        }
    }

    fn list(&self) -> Arc<List> {
        self.m3u.list().unwrap()
    }

    fn restart(&mut self) {
        let (files, clock) = (self.files.clone(), self.clock.clone());
        self.m3u.start(None);
        self.m3u = M3u::new(files, clock, self.data.clone());
        self.m3u.start(Some(self.profile.clone()));
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

/// Until nothing is downloaded any more.
async fn settled(list: &List) {
    loop {
        let (library, guide) = {
            let state = list.state();
            let library = under_way(state.loading.as_ref());
            (library, under_way(state.guide_loading.as_ref()))
        };
        match (library, guide) {
            (Some(told), _) => drop(answer_of(told).await),
            (None, Some(told)) => drop(answer_of(told).await),
            (None, None) => return,
        }
    }
}

/// One answer, as the recording writes it.
async fn answer(list: &Arc<List>, op: &str, args: &Value) -> Value {
    let text = |name: &str| args[name].as_str().unwrap_or_default();
    let got = match op {
        "channel_groups" => list.channel_groups().await,
        "channels" => list.channels().await,
        "movie_groups" => list.movie_groups().await,
        "series_groups" => list.series_groups().await,
        "channel_link" => Ok(list.channel_link(text("cmd"))),
        "vod_link" => Ok(list.command_link(text("cmd"))),
        "epg" => list.guide(text("id")).await,
        "movies" => list.movies(TitleAsk::from_args(args)).await,
        "series" => list.series(TitleAsk::from_args(args)).await,
        "movie_link" => list.movie_link(LinkAsk::from_args(args)).await,
        "series_link" => list.series_link(LinkAsk::from_args(args)).await,
        "token" => Ok(list.token()),
        "expiry" => Ok(list.expiry()),
        "idle" => Ok(plain(
            list.slot(),
            list.is_idle(args["ms"].as_u64().unwrap()).to_string(),
        )),
        "file" => Ok(plain(
            list.slot(),
            std::fs::read_to_string(&list.file).unwrap(),
        )),
        "clear" => {
            list.forget();
            Ok(plain(list.slot(), "null".into()))
        }
        "hour" => {
            list.look_at_age();
            Ok(plain(list.slot(), "null".into()))
        }
        other => panic!("{other}"),
    };
    match got {
        Ok(given) => {
            // Node takes no answer of another profile's range.
            assert_eq!(given.slot, list.slot(), "{op}");
            json!({ "ok": &*given.json })
        }
        Err(trouble) if trouble.is_down() => json!({ "down": true }),
        Err(trouble) => {
            let is_paused = matches!(trouble, Trouble::Paused { .. });
            json!({ "failed": trouble.status(), "paused": is_paused })
        }
    }
}

#[tokio::test]
async fn a_playlist_is_downloaded_and_answered_as_in_node() {
    let all = recorded();
    let (mut steps, mut wrong) = (0, Vec::new());
    for (n, sequence) in all["sequences"].as_array().unwrap().iter().enumerate() {
        let slot = sequence["slot"].as_u64().unwrap();
        let (changes, pages) = (&sequence["profile"], &sequence["pages"]);
        let mut world = World::new(&format!("replay-{n}"), changes, slot, pages);
        for (at, step) in sequence["steps"].as_array().unwrap().iter().enumerate() {
            steps += 1;
            let pass = step["pass"].as_u64().unwrap_or(0);
            // Without the hourly look, which is a step of its own.
            world.clock.skip(pass);
            world.files.give(&step["pages"]);
            let list = world.list();
            let op = step["op"].as_str().unwrap();
            let got = match op {
                "restart" => {
                    world.restart();
                    json!({ "ok": "null" })
                }
                "together" => {
                    let ops = step["args"]["ops"].as_array().unwrap();
                    let none = Value::Null;
                    let ask = |n: usize| answer(&list, ops[n].as_str().unwrap(), &none);
                    let (a, b, c) = tokio::join!(ask(0), ask(1), ask(2));
                    let texts = [a, b, c].map(|got| got["ok"].as_str().unwrap().to_string());
                    json!({ "ok": format!("[{}]", texts.join(",")) })
                }
                op => answer(&list, op, &step["args"]).await,
            };
            settled(&list).await;
            let asked = locked(&world.files.asked).clone();
            for ask in &asked {
                let of = |name: &str| ask.headers.iter().find(|(n, _)| *n == name).unwrap();
                let agent = format!("{} {}", of("User-Agent").1, of("Accept").1);
                assert_eq!(json!([agent]), sequence["agents"]);
            }
            let (asked, want) = (json!(world.files.asked()), &step["got"]);
            let name = format!("{}, step {at} ({op} {})", sequence["name"], step["args"]);
            if asked != step["asked"] {
                wrong.push(format!("{name} asked {asked}, not {}", step["asked"]));
            }
            if got != *want {
                wrong.push(format!("{name}:\n   got {got}\n  want {want}"));
            }
        }
    }
    let count = wrong.len();
    wrong.truncate(12);
    assert!(wrong.is_empty(), "{count} differ:\n{}", wrong.join("\n"));
    assert!(steps > 300, "{steps}");
}

const ONE: &str = "#EXTM3U\n#EXTINF:-1 group-title=\"A\",One\nhttp://tv.invalid/1.ts\n";

fn at(url: &str, page: Value) -> Value {
    let mut pages = json!({});
    pages[url] = page;
    pages
}

const LIST: &str = "http://lists.invalid/get.php?u=ann";

/// The account in the address goes where Node sends it, and is not in the address asked for.
#[tokio::test]
async fn the_account_is_a_header() {
    let all = recorded();
    let wire = &all["wire"];
    let changes = json!({ "m3uUrl": wire["link"] });
    let pages = at("http://lists.invalid/list.m3u", json!({ "text": ONE }));
    let world = World::new("account", &changes, 0, &pages);
    assert!(world.list().channels().await.is_ok());
    let ask = locked(&world.files.asked)[0].clone();
    assert_eq!(ask.url, "http://lists.invalid/list.m3u");
    let seen = ["Accept", "Authorization", "User-Agent"];
    let headers = ask.headers.iter().filter(|(name, _)| seen.contains(name));
    let mut headers: Vec<_> = headers.map(|(name, value)| json!([name, value])).collect();
    headers.sort_by_key(ToString::to_string);
    assert_eq!(Value::from(headers), wire["headers"]);
    // Whether the server is there is asked without it.
    let list = world.list();
    assert_eq!(list.server().unwrap().0.as_str(), "http://lists.invalid/");
    let coding = ask.headers.iter().find(|(n, _)| *n == "Accept-Encoding");
    assert_eq!(coding.unwrap().1, "gzip");
    // What cannot be asked for from here is a failure, and nobody is asked.
    for link in ["data:text/plain,x", "file:///etc/passwd", "no link"] {
        assert!(parted(link).is_none(), "{link}");
    }
    assert_eq!(opened("a%20b%4%zz%C3%A9"), "a b%4%zzé".as_bytes());
}

/// The same profile saved again keeps its library and only stops waiting. Another one ends the old one's
/// download in the middle, which leaves nothing behind.
#[tokio::test]
async fn a_switch_ends_what_was_under_way() {
    let world = World::new("switch", &json!({}), 0, &at(LIST, json!({ "status": 404 })));
    let old = world.list();
    assert!(old.channels().await.is_err());
    assert_eq!(old.waits(), [Some((30_000, "refused")), None]);
    let mut again = world.profile.clone();
    again.slot = 3;
    world.m3u.switch(Some(again));
    assert!(Arc::ptr_eq(&old, &world.list()));
    assert_eq!((old.waits(), old.slot()), ([None, None], 3));

    let (pipe, pieces) = mpsc::channel(1);
    let download = Download {
        status: 200,
        coding: String::new(),
        pieces,
    };
    let list = old.clone();
    let reading = tokio::task::spawn_blocking(move || {
        let reader = playlist::Reader::default();
        read_all(download, reader, MAX_PLAYLIST, &|| list.is_open()).map(|reader| reader.count())
    });
    pipe.send(Ok(Bytes::from(ONE))).await.unwrap();
    world.m3u.switch(None);
    let _ = pipe.send(Ok(Bytes::from(ONE))).await;
    drop(pipe);
    assert!(matches!(reading.await.unwrap(), Err(NoFile::Unwanted)));
    assert!(matches!(old.channels().await, Err(Trouble::Switched)));
    assert!(world.m3u.list().is_none());
    assert!(!old.file.exists());
}

/// Packed or not, a file is no larger than it may be; and a coding that was not offered is not guessed at.
#[tokio::test]
async fn a_file_has_its_limits() {
    let read = |bytes: Vec<u8>, most: usize| async move {
        let (pipe, pieces) = mpsc::channel(1);
        tokio::spawn(async move {
            for piece in bytes.chunks(7) {
                let _ = pipe.send(Ok(Bytes::copy_from_slice(piece))).await;
            }
        });
        let download = Download {
            status: 200,
            coding: String::new(),
            pieces,
        };
        let read = tokio::task::spawn_blocking(move || {
            read_all(download, playlist::Reader::default(), most, &|| true)
        });
        read.await.unwrap().map(|reader| reader.count())
    };
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    packed.write_all(ONE.repeat(3).as_bytes()).unwrap();
    let packed = packed.finish().unwrap();
    // Two packed files one after the other are one.
    let twice = [packed.clone(), packed.clone()].concat();
    assert!(matches!(read(packed.clone(), 1000).await, Ok(3)));
    assert!(matches!(read(twice, 1000).await, Ok(6)));
    let long = "larger than it may be";
    for bytes in [packed, ONE.repeat(3).into()] {
        assert!(matches!(read(bytes, 100).await, Err(NoFile::Unread(why)) if why == long));
    }
    let page = json!({ "text": ONE, "coding": "br" });
    let world = World::new("coding", &json!({}), 0, &at(LIST, page));
    assert!(world.list().channels().await.is_err());
    assert_eq!(world.list().waits(), [Some((30_000, "away")), None]);
}

/// Nobody has to ask: an open list is looked at every hour.
#[tokio::test]
async fn the_age_is_looked_at_every_hour() {
    let world = World::new("hourly", &json!({}), 0, &at(LIST, json!({ "text": ONE })));
    let list = world.list();
    assert!(list.channels().await.is_ok());
    assert_eq!(world.files.asked().len(), 1);
    world.clock.pass(24 * HOUR_MS).await;
    settled(&list).await;
    assert!(world.files.asked().is_empty());
    world.clock.pass(HOUR_MS).await;
    settled(&list).await;
    assert_eq!(world.files.asked().len(), 1);
    // A damaged file is no library, and not the end either.
    std::fs::write(&list.file, "{\"builtAt\":1").unwrap();
    let again = M3u::new(world.files.clone(), world.clock.clone(), world.data.clone());
    again.start(Some(world.profile.clone()));
    assert!(again.list().unwrap().channels().await.is_ok());
    assert_eq!(world.files.asked().len(), 1);
}
