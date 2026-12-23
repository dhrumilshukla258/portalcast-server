//! What begins and ends with a profile, Node's questions, and the end. The work itself is tested where it is
//! (list_warm_tests.rs, list_catchup_tests.rs, list_routes.rs, guide_download.rs); both programs together in
//! rust/tests/both/lists.test.mjs. No question leads out: the provider's wire is off here.

use super::*;
use crate::list_store::write;
use crate::provider_side::{Asks, Now};
use crate::settings::Settings;
use std::sync::atomic::{AtomicUsize, Ordering};

type Told = Arc<Mutex<Vec<(String, Value)>>>;
/// Node does not answer as long as this is above 0.
type Deaf = Arc<AtomicUsize>;

struct World {
    folder: PathBuf,
    side: Arc<Side>,
    lists: Arc<Lists>,
    told: Told,
    deaf: Deaf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn config() -> Value {
    json!({
        "providerType": "xtream", "hostname": "tv.invalid", "port": 8080, "username": "ann",
        "password": "word", "groups": ["News"],
    })
}

impl World {
    async fn new() -> World {
        let name = format!("pc-list-side-{}", crate::outcome::random_uuid());
        let folder = crate::db::test_folder().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let database = folder.join("database.db");
        let c = crate::db::for_tests(&database);
        c.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        c.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        c.execute(
            "INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) \
             VALUES (1, 'one', ?1, 1, 1, '', '')",
            [config().to_string()],
        )
        .unwrap();
        c.execute_batch(
            "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('profile_id_slots', '{\"1\":0}', '', '');
             INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('epg_empty_1', '{}', '', '');
             INSERT INTO genres (id, title, type, profileId, createdAt, updatedAt) VALUES ('1_movie_10', 'Films', 'movie', 1, '', '');
             INSERT INTO channels (id, name, profileId, createdAt, updatedAt) VALUES ('1_7', 'Seven', 1, '', '');",
        )
        .unwrap();
        let films = r#"[{"num":1,"stream_id":5},{"num":2,"stream_id":6}]"#;
        let now = crate::time::now_ms();
        write(&c, "vod_streams_10", films, now).unwrap();
        write(&c, "tmdb_movie_5", "{}", now).unwrap();
        let asks = Asks {
            accounts: true,
            playlists: true,
        };
        let security = Arc::new(Security::new(Settings::defaults()));
        let side = Side::new(database.clone(), [7; 32], security.clone(), asks);
        let defaults = json!({ "playCensored": true, "https": false });
        let now = side.switch(false, defaults, true).await;
        assert_eq!(now, Ok(Now::Xtream));
        let told: Told = Arc::default();
        let deaf = Deaf::default();
        let (notes, is_deaf) = (told.clone(), deaf.clone());
        let node: Call = Arc::new(move |path, message| {
            let hears = is_deaf.load(Ordering::SeqCst) == 0;
            if hears {
                locked(&notes).push((path.to_string(), message));
            } else {
                is_deaf.fetch_sub(1, Ordering::SeqCst);
            }
            Box::pin(async move {
                let heard = hears.then(|| json!({ "ok": true }));
                heard.ok_or_else(|| "no answer in time".to_string())
            })
        });
        let lists = Lists::new(side.clone(), database, security, node);
        World {
            folder,
            side,
            lists,
            told,
            deaf,
        }
    }

    fn conn(&self) -> Connection {
        crate::db::for_tests(self.folder.join("database.db"))
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    async fn ask(&self, path: &str, message: Value) -> Result<String, String> {
        self.lists.answer(path, &message).await.unwrap()
    }
}

#[test]
fn a_profile_says_what_the_lists_need() {
    let defaults =
        json!({ "hostname": "none.invalid", "port": 80, "https": false, "playCensored": true });
    let read = |config: Value| Config::of(&config, &defaults);
    let all = read(
        json!({ "hostname": "tv.invalid", "port": "8080", "https": true, "playCensored": false, "groups": ["A", "B"] }),
    );
    assert_eq!(all.icon_base, "https://tv.invalid:8080");
    assert_eq!((all.play_censored, all.groups.len()), (false, 2));
    let none = read(json!({}));
    assert_eq!(none.icon_base, "http://none.invalid:80");
    assert!(none.play_censored && none.groups.is_empty());
}

#[tokio::test]
async fn what_began_for_a_profile_ends_with_its_edit() {
    let world = World::new().await;
    let begun = world.lists.begin(true).await;
    assert_eq!((begun.source.slot(), begun.facts.profile), (0, Some(1)));
    assert_eq!(begun.config.groups, ["News"]);
    assert_eq!(begun.series_flag, "is_series");
    // Node says at a restart of its own what is known: nothing changes.
    world.side.switch(false, json!({}), true).await.unwrap();
    assert_eq!(begun.source.slot(), 0);
    // The same profile, saved by an admin: another portal, maybe.
    world.side.switch(true, json!({}), true).await.unwrap();
    assert_eq!(begun.source.slot(), NO_SLOT);
    assert_eq!(world.lists.begin(true).await.source.slot(), 0);
    // None at all.
    world
        .conn()
        .execute("UPDATE config_profiles SET isActive = 0", [])
        .unwrap();
    world.side.switch(true, json!({}), true).await.unwrap();
    let begun = world.lists.begin(true).await;
    assert_eq!((begun.source.slot(), begun.facts.profile), (NO_SLOT, None));
}

#[tokio::test]
async fn nodes_questions() {
    let world = World::new().await;
    let listed = world.ask("/lists/category", json!({ "series": false, "id": "10" }));
    assert_eq!(
        listed.await.unwrap(),
        r#"{"ok":[{"num":1,"stream_id":5},{"num":2,"stream_id":6}]}"#
    );
    // One that Node has already is not sent once more, and Node hears that nobody answered.
    let old = json!({ "series": false, "id": "10" });
    let refreshed = world.ask("/lists/refresh", old).await;
    assert_eq!(refreshed.unwrap(), r#"{"ok":false}"#);
    let hidden = json!({ "id": "movie_5", "categories": ["10", "11"] });
    let hidden = world.ask("/lists/hide", hidden).await;
    assert_eq!(hidden.unwrap(), r#"{"ok":["vod_streams_10"]}"#);
    let listed = world.ask("/lists/category", json!({ "series": false, "id": "10" }));
    // As it was, its number too.
    assert_eq!(listed.await.unwrap(), r#"{"ok":[{"num":2,"stream_id":6}]}"#);
    // The provider is not asked in a test.
    let missed = world.ask("/lists/series-info", json!({ "id": 9 })).await;
    assert!(!missed.unwrap().contains("ok"));

    let cleared = world.ask("/lists/clear", json!({ "prefix": "tmdb" })).await;
    assert_eq!(cleared.unwrap(), r#"{"ok":0}"#);
    let cleared = world.ask("/lists/clear", json!({ "prefix": "" })).await;
    assert_eq!(cleared.unwrap(), r#"{"ok":1}"#);
    assert_eq!(
        world.count("SELECT COUNT(*) FROM xtream_cache"),
        1,
        "Node's"
    );

    let forgotten = json!({ "profile": 1, "emptyMark": false });
    world.ask("/lists/forget", forgotten).await.unwrap();
    let left = "SELECT (SELECT COUNT(*) FROM channels) + (SELECT COUNT(*) FROM genres)";
    assert_eq!(world.count(left), 0);
    let mark = "SELECT COUNT(*) FROM system_config WHERE key = 'epg_empty_1'";
    assert_eq!(world.count(mark), 1);
    let forgotten = json!({ "profile": 1, "emptyMark": true });
    world.ask("/lists/forget", forgotten).await.unwrap();
    assert_eq!(world.count(mark), 0);

    assert!(
        world
            .ask("/lists/run", json!({ "task": "what" }))
            .await
            .is_err()
    );
    assert!(world.ask("/lists/refresh", json!({})).await.is_err());
    assert!(
        world
            .ask("/lists/hide", json!({ "id": "movie_5" }))
            .await
            .is_err()
    );
    let unknown = world.lists.answer("/lists/other", &json!({})).await;
    assert!(unknown.is_none());
}

/// The provider is away: the rows stay, and Node is told of nothing.
#[tokio::test]
async fn a_refresh_without_an_answer_changes_nothing() {
    let world = World::new().await;
    let said = world.lists.route(list_routes::Asked::FilmGroups).await;
    assert_eq!(said.unwrap().status, 500);
    assert_eq!(world.count("SELECT COUNT(*) FROM genres"), 1);
    assert!(locked(&world.told).is_empty());
}

#[tokio::test]
async fn node_is_told_what_changed_and_asked_to_hide() {
    let world = World::new().await;
    let begun = world.lists.begin(true).await;
    let node = world.lists.node_for(&begun);
    node.changed(vec!["vod_streams_10".into()], true)
        .await
        .unwrap();
    node.gone("movie_5".into(), "10".into()).await.unwrap();
    // Nothing changed: nothing is said.
    node.changed(Vec::new(), false).await.unwrap();
    let told = locked(&world.told).clone();
    assert_eq!(told.len(), 2);
    assert_eq!(told[0].0, "/__front/lists-changed");
    assert_eq!(told[0].1["keys"], json!(["vod_streams_10"]));
    let gone = json!({ "id": "movie_5", "category": "10", "slot": 0 });
    assert_eq!(told[1], ("/__front/list-gone".to_string(), gone));
}

/// A list is written: Node hears of it at once, whoever had it written, and what it did not hear is said again.
#[tokio::test]
async fn node_hears_of_every_category_until_it_has() {
    let world = World::new().await;
    world.lists.go(world.lists.clone().tells());
    let hide = |id: &str| {
        let message = json!({ "id": id, "categories": ["10"] });
        world.ask("/lists/hide", message)
    };
    let heard = async |count: usize| {
        for _ in 0..200 {
            if locked(&world.told).len() == count {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    };
    hide("movie_5").await.unwrap();
    assert!(heard(1).await);
    assert_eq!(locked(&world.told)[0].1["keys"], json!(["vod_streams_10"]));

    world.deaf.store(1, Ordering::SeqCst);
    let guide = world.lists.tell(&Changed::default(), true).await;
    assert!(guide.is_err());
    // With the next news, or by itself after a while.
    hide("movie_6").await.unwrap();
    assert!(heard(2).await);
    let told = locked(&world.told)[1].1.clone();
    assert_eq!(
        (&told["guide"], &told["keys"]),
        (&json!(true), &json!(["vod_streams_10"]))
    );
}

#[tokio::test]
async fn the_end_does_not_wait_for_work_that_waits() {
    let world = World::new().await;
    let (began, is_there) = oneshot::channel();
    world.lists.go(async move {
        let _ = began.send(());
        std::future::pending::<()>().await;
    });
    is_there.await.unwrap();
    let since = Instant::now();
    world.lists.stop().await;
    assert!(since.elapsed() < LAST_WORK, "it was dropped at once");
    // Nothing begins any more.
    let hidden = json!({ "id": "movie_5", "categories": ["10"] });
    assert!(world.ask("/lists/hide", hidden).await.is_err());
    let list = "SELECT COUNT(*) FROM xtream_cache WHERE value LIKE '%\"stream_id\":5%'";
    assert_eq!(world.count(list), 1);
}
