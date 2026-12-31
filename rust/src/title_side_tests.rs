//! Who runs when, what Node asks and is told, and the end. The work itself is tested where it is; both programs
//! together in rust/tests/both/titles.test.mjs. No question leads out: there is no TMDB key, and the provider's
//! wire is off here.

use super::*;
use crate::settings::Settings;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

type Told = Arc<Mutex<Vec<(String, Value)>>>;

struct World {
    folder: PathBuf,
    titles: Arc<TitleSide>,
    told: Told,
    /// Node does not answer as long as this is above 0.
    deaf: Arc<AtomicUsize>,
    /// Node takes the message and never answers.
    is_stuck: Arc<AtomicBool>,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn stamp() -> crate::api::Stamp {
    let stamp = json!({
        "iptv": "online", "titleWords": null, "contextPath": "stalker_portal", "channelLogos": {}, "liveChannels": [],
    });
    crate::api::Stamp::from_json(&stamp).unwrap()
}

impl World {
    async fn new(has_version: bool) -> World {
        let name = format!("pc-title-side-{}", crate::auth::random_uuid());
        let folder = crate::db::test_folder().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let database = folder.join("database.db");
        let c = crate::db::for_tests(&database);
        c.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        c.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        c.execute_batch(
            "INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) VALUES
                 (1, 'one', '{\"providerType\":\"xtream\",\"hostname\":\"tv.invalid\",\"port\":8080,\"username\":\"ann\",\"password\":\"word\"}', 1, 1, '', '');
             INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('profile_id_slots', '{\"1\":0}', '', '');
             INSERT INTO content_meta (id, type, name, groupKey, portalCategoryId, isRepresentative, createdAt, updatedAt) VALUES
                 ('movie_5', 'movie', 'Glass Orchard', 'movie:glass orchard:', '10', 1, '', '');
             INSERT INTO user_progress (userId, profileId, mediaId, progress, createdAt, updatedAt) VALUES (1, 1, 'movie_5', 0.5, '', '');
             INSERT INTO media_files (id, size, createdAt, updatedAt) VALUES (3, 1000, '', '');",
        )
        .unwrap();
        if has_version {
            let on = "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:catalogSnapshot', '{\"v\":true}', '', '')";
            c.execute(on, []).unwrap();
        }
        let settings = Settings::load(&c, None).unwrap();
        let security = Arc::new(Security::new(settings));
        let asks = Asks {
            accounts: true,
            playlists: true,
        };
        let side = Side::new(database.clone(), [7; 32], security.clone(), asks);
        side.switch(false, json!({}), true).await.unwrap();
        let stamps: Arc<crate::api::Stamps> = Arc::default();
        stamps.set(stamp());
        let (told, deaf) = (Told::default(), Arc::<AtomicUsize>::default());
        let (notes, is_deaf) = (told.clone(), deaf.clone());
        let is_stuck = Arc::<AtomicBool>::default();
        let stuck = is_stuck.clone();
        let node: Call = Arc::new(move |path, message| {
            let hears = is_deaf.load(Ordering::SeqCst) == 0;
            if hears {
                locked(&notes).push((path.to_string(), message));
            } else {
                is_deaf.fetch_sub(1, Ordering::SeqCst);
            }
            let is_stuck = stuck.load(Ordering::SeqCst);
            Box::pin(async move {
                if is_stuck {
                    std::future::pending::<()>().await;
                }
                let heard = hears.then(|| json!({ "ok": true }));
                heard.ok_or_else(|| "no answer in time".to_string())
            })
        });
        let titles = TitleSide::new(Given {
            catalog: Arc::new(Catalog::new(database.clone())),
            database,
            security,
            secret: Secret::from_value(&crate::auth::random_uuid()),
            stamps,
            side,
            node,
            is_streaming: Arc::new(|| false),
        });
        World {
            folder,
            titles: titles.unwrap(),
            told,
            deaf,
            is_stuck,
        }
    }

    fn conn(&self) -> Connection {
        crate::db::for_tests(self.folder.join("database.db"))
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    async fn ask(&self, path: &str, message: Value) -> Result<Value, String> {
        let said = self.titles.answer(path, &message).await.unwrap()?;
        let said: Value = serde_json::from_str(&said).unwrap();
        Ok(said["ok"].clone())
    }

    fn told(&self) -> Vec<Value> {
        let told = std::mem::take(&mut *locked(&self.told));
        told.into_iter().map(|(_, message)| message).collect()
    }
}

#[tokio::test]
async fn a_title_that_is_gone_keeps_what_viewers_have() {
    let world = World::new(false).await;
    let message = json!({ "id": "movie_5", "category": "10", "slot": 1 });
    assert_eq!(world.ask("/titles/hide", message).await, Ok(json!(false)));
    let gone = "SELECT COUNT(*) FROM content_meta";
    assert_eq!(world.count(gone), 1, "another profile's");
    let node = world.titles.for_lists();
    let message = json!({ "id": "movie_5", "category": "10", "slot": 0 });
    let said = node("/__front/list-gone", message).await;
    assert_eq!(said, Ok(json!({ "ok": true })));
    assert_eq!(world.count(gone), 0);
    assert_eq!(world.count("SELECT COUNT(*) FROM user_progress"), 1);
    let noted = "SELECT COUNT(*) FROM system_config WHERE key = 'hidden_titles'";
    assert_eq!(world.count(noted), 1);
    // Not Node's to answer; what is not about titles is.
    assert!(world.told().is_empty());
    node("/__front/lists-changed", json!({})).await.unwrap();
    assert_eq!(world.told(), [json!({})]);
}

#[tokio::test]
async fn nodes_questions() {
    let world = World::new(false).await;
    let of = |season: &str| format!("{SEASONS}{season}");
    let season = json!({ "key": of("7_2"), "value": { "_none": true } });
    assert_eq!(world.ask("/titles/season", season).await, Ok(json!(true)));
    for bad in [
        json!({ "key": "vod_streams_1", "value": [] }),
        json!({ "key": of("7_x"), "value": [] }),
        json!({ "key": of("7_2") }),
    ] {
        assert!(world.ask("/titles/season", bad).await.is_err());
    }
    let frames = |size: i64| json!({ "file": 3, "size": size, "times": [0, 4.5] });
    assert_eq!(
        world.ask("/titles/keyframes", frames(999)).await,
        Ok(json!(false)),
        "another file"
    );
    assert_eq!(
        world.ask("/titles/keyframes", frames(1000)).await,
        Ok(json!(true))
    );
    let stored = "SELECT COUNT(*) FROM media_files WHERE keyframes = '[0,4.5]'";
    assert_eq!(world.count(stored), 1);
    assert_eq!(
        world.ask("/titles/person", json!({ "id": 9 })).await,
        Ok(Value::Null)
    );
    list_store::write(&world.conn(), "vod_streams_1", "[]", now_ms()).unwrap();
    let all = json!({ "prefix": "" });
    assert_eq!(world.ask("/titles/clear", all).await, Ok(json!(1)));
    assert_eq!(world.count("SELECT COUNT(*) FROM xtream_cache"), 1);
    assert!(
        world
            .titles
            .answer("/titles/other", &json!({}))
            .await
            .is_none()
    );
}

/// A title's page asks TMDB by the provider's door; there is no key here, so nothing is known and nothing is kept.
#[tokio::test]
async fn what_a_page_asks_of_tmdb_is_answered_here() {
    let world = World::new(false).await;
    let ask = |op: &str, args: Value| {
        let (titles, message) = (world.titles.clone(), json!({ "op": op, "args": args }));
        async move { titles.of_tmdb(&message).await }
    };
    let nothing = Some(Ok(r#"{"ok":null}"#.to_string()));
    let season = json!({ "tmdbId": 7, "season": 2 });
    assert_eq!(ask("tmdb_season", season).await, nothing);
    let stored = "SELECT COUNT(*) FROM xtream_cache";
    assert_eq!(world.count(stored), 0);
    let count = || ask("tmdb_season_count", json!({ "tmdbId": 7 }));
    assert_eq!(count().await, nothing);
    // One that is known is not asked for again that day.
    locked(&world.titles.counts).insert(7, (Instant::now(), Some(9)));
    assert_eq!(count().await, Some(Ok(r#"{"ok":9}"#.to_string())));
    for (op, args) in [
        ("movies", json!({})),
        ("tmdb_season", json!({ "tmdbId": 7 })),
        ("tmdb_season_count", json!({ "tmdbId": 0 })),
    ] {
        assert_eq!(ask(op, args).await, None, "{op}");
    }
}

#[tokio::test]
async fn node_hears_of_the_version_until_it_has_heard() {
    let world = World::new(true).await;
    let keeper = world.titles.keeper().unwrap();
    keeper.look().await;
    world.deaf.store(1, Ordering::SeqCst);
    world.titles.changed().await;
    assert!(world.told().is_empty());
    world.titles.tell().await.unwrap();
    let told = world.told();
    assert_eq!(
        (told.len(), &told[0]["titles"], &told[0]["count"]),
        (1, &json!(true), &json!(2))
    );
    assert_eq!(told[0]["kept"], json!(true));
    // Nothing new is not said.
    world.titles.tell().await.unwrap();
    assert!(world.told().is_empty());
    // What Node saw: only the version is news.
    let note = json!({ "what": "override" });
    assert_eq!(world.ask("/titles/note", note).await, Ok(json!(true)));
    assert!(world.told().iter().all(|told| told["titles"] == false));
}

#[tokio::test]
async fn a_first_message_node_missed_is_said_again() {
    let world = World::new(false).await;
    world.deaf.store(1, Ordering::SeqCst);
    assert!(world.titles.tell().await.is_err());
    assert!(world.told().is_empty());
    world.titles.tell().await.unwrap();
    assert_eq!(
        world.told().len(),
        1,
        "nothing changed since, but Node knows nothing yet"
    );
    world.titles.tell().await.unwrap();
    assert!(world.told().is_empty(), "heard: not said twice");
}

#[tokio::test]
async fn what_was_being_told_stays_noted_when_its_caller_leaves() {
    let world = World::new(false).await;
    world.titles.tell().await.unwrap();
    world.told();
    world.titles.note(Input::TitlesCleared, true);
    world.is_stuck.store(true, Ordering::SeqCst);
    let left = tokio::time::timeout(Duration::from_millis(50), world.titles.tell()).await;
    assert!(left.is_err());
    world.is_stuck.store(false, Ordering::SeqCst);
    world.told();
    world.titles.tell().await.unwrap();
    let told = world.told();
    assert_eq!(
        (&told[0]["titles"], &told[0]["progress"]),
        (&json!(true), &json!(true))
    );
}

#[tokio::test]
async fn without_the_setting_there_is_no_version() {
    let world = World::new(false).await;
    assert!(!world.titles.has_keeper());
    world.titles.changed().await;
    let told = world.told();
    assert_eq!(
        (&told[0]["kept"], &told[0]["version"]),
        (&json!(false), &Value::Null)
    );
}

#[tokio::test]
async fn one_pass_at_a_time_and_the_matching_after_it() {
    let world = World::new(false).await;
    let turn = world.titles.turn.lock().await;
    let said = world.titles.imdb_or_later("imdb-verify").await.unwrap();
    assert!(said.unwrap().starts_with("follows"));
    world.titles.want_pass(false);
    world.titles.want_pass(true);
    {
        let wanted = locked(&world.titles.wanted);
        assert!(wanted.is_on && wanted.pass && wanted.backdrops);
        assert!(wanted.imdb.contains("imdb-verify"));
    }
    drop(turn);
    let waits = async {
        while locked(&world.titles.wanted).is_on {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), waits)
        .await
        .unwrap();
    let steps = "SELECT COUNT(*) FROM system_config WHERE key = 'meta_fixup_steps'";
    assert_eq!(world.count(steps), 1);
    assert!(world.told().iter().any(|told| told["titles"] == true));
}

#[tokio::test]
async fn what_a_stopped_pass_left_is_asked_for_again_a_few_times() {
    let world = World::new(false).await;
    let turn = world.titles.turn.lock().await;
    let soon = Duration::from_millis(5);
    world.titles.once_more(soon);
    let begins = async {
        while !locked(&world.titles.wanted).open {
            tokio::time::sleep(soon).await;
        }
    };
    let limit = Duration::from_secs(20);
    tokio::time::timeout(limit, begins).await.unwrap();
    for _ in 0..5 {
        world.titles.once_more(limit);
    }
    assert_eq!(locked(&world.titles.wanted).again, AGAIN_TIMES);
    // A whole pass asks for the open ones too, and the count begins anew.
    world.titles.want_pass(false);
    drop(turn);
    let waits = async {
        while locked(&world.titles.wanted).is_on {
            tokio::time::sleep(soon).await;
        }
    };
    tokio::time::timeout(limit, waits).await.unwrap();
    let wanted = locked(&world.titles.wanted);
    assert_eq!((wanted.open, wanted.again), (false, 0));
}

#[tokio::test]
async fn the_providers_dates_are_read_in_their_turn() {
    let world = World::new(false).await;
    let c = world.conn();
    let category = "INSERT INTO genres (id, title, type, profileId, createdAt, updatedAt) VALUES ('1_movie_10', 'Films', 'movie', 1, '', '')";
    c.execute(category, []).unwrap();
    let list = json!([{ "stream_id": 5, "name": "Glass Orchard", "added": "2026-01-01 00:00:00" }]);
    list_store::write(&c, "vod_streams_10", &list.to_string(), now_ms()).unwrap();
    let dated = "SELECT COUNT(*) FROM content_meta WHERE providerAddedAt IS NOT NULL";
    let has_begun = || world.count(dated) == 1;
    // Nobody who reads waits for it.
    let viewer = async { assert_eq!(world.count("SELECT COUNT(*) FROM content_meta"), 1) };
    let work = world.titles.clone().dates();
    let done = heavy_turn::waits_its_turn(work, has_begun, viewer).await;
    assert_eq!(done, Ok("1 titles read, 1 dates changed".to_string()));
}

#[tokio::test]
async fn the_end_waits_for_nothing() {
    let world = World::new(false).await;
    let titles = world.titles.clone();
    let work = tokio::spawn(async move {
        titles
            .apart(|_| Box::pin(std::future::pending::<()>()))
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    tokio::time::timeout(LAST_WORK, world.titles.stop())
        .await
        .unwrap();
    assert_eq!(work.await.unwrap(), None);
    // Nothing begins any more.
    assert_eq!(
        world
            .titles
            .apart(|_| Box::pin(std::future::pending::<()>()))
            .await,
        None
    );
}

#[tokio::test]
async fn logos_take_the_place_of_nodes_in_the_stamp() {
    let world = World::new(false).await;
    let insert = "INSERT INTO channels (id, name, logo, profileId, createdAt, updatedAt) VALUES ('1_7', 'ZEE5 HD', 'z.png', 1, '', '')";
    world.conn().execute(insert, []).unwrap();
    world.titles.read_logos().await;
    let stamp = world.titles.given.stamps.get().unwrap();
    assert_eq!(stamp.live_channels, Some(vec!["Zee5".to_string()]));
    let logo = &stamp.channel_logos.unwrap()["Zee5"];
    assert_eq!(logo, "/stalker_portal/misc/logos/320/z.png");
}

#[test]
fn it_is_on_only_when_nothing_is_left_without_a_writer() {
    // The value itself is not set here.
    let asks = Asks {
        accounts: true,
        playlists: true,
    };
    assert_eq!(is_wanted(asks, |_| true), Ok(false));
}

#[tokio::test]
async fn without_node_changed_words_and_seasons_are_seen_to_here() {
    let world = World::new(false).await;
    let titles = &world.titles;
    let set = |tag: &str| {
        let mut all = json!({ "iptv": "online", "contextPath": "stalker_portal", "channelLogos": {}, "liveChannels": [] });
        all["titleWords"] = json!({ "tags": { "add": [tag] } });
        let stamp = crate::api::Stamp::from_json(&all).unwrap();
        titles.given.stamps.set(stamp);
    };
    let waiting = || locked(&titles.words).after_pass.clone();
    let holds = |all: &[&str]| all.iter().map(|word| word.to_string()).collect();
    let (path, message) = ("/__front/profile-changed", json!({ "missing": false }));
    // While a pass runs, they wait for its end too: that is what is looked at here.
    locked(&titles.words).in_pass = true;
    assert_eq!(titles.without_node(path, &message).await, None);
    assert_eq!(waiting(), BTreeSet::new(), "nothing changed");
    set("amber");
    titles.without_node(path, &message).await;
    assert_eq!(waiting(), holds(&["amber"]));
    locked(&titles.words).after_pass.clear();
    titles.without_node(path, &message).await;
    assert_eq!(waiting(), BTreeSet::new(), "the same again");
    set("copper");
    titles.without_node(path, &message).await;
    assert_eq!(waiting(), holds(&["amber", "copper"]));
    // TMDB cannot be asked here: no names, nothing kept, and the page is shown.
    let ask = json!({ "op": "tmdb_season", "args": { "tmdbId": 7, "season": 2 } });
    let said = titles.without_node("/__front/provider", &ask).await;
    assert_eq!(said.as_deref(), Some(r#"{"ok":null}"#));
    assert_eq!(world.count("SELECT COUNT(*) FROM xtream_cache"), 0);
    let other = json!({ "op": "expiry", "args": {} });
    assert_eq!(titles.without_node("/__front/provider", &other).await, None);
}
