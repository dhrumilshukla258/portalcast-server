//! Which client there is, and who is asked when there is none. No question here leads out: the wire is
//! off without the start-up value (provider_wire.rs `Power`).

use super::*;
use crate::settings::Settings;
use std::path::Path;

const KEY: [u8; 32] = [7; 32];

/// A data folder of its own, removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        let mut random = [0; 8];
        getrandom::fill(&mut random).unwrap();
        let name = format!("provider-side-{:x}", u64::from_le_bytes(random));
        let folder = crate::db::test_folder().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let conn = crate::db::for_tests(folder.join("database.db"));
        conn.execute_batch(
            "CREATE TABLE config_profiles (id INTEGER PRIMARY KEY, config JSON, isActive TINYINT(1));
             CREATE TABLE tokens (token VARCHAR(255) UNIQUE PRIMARY KEY, isValid TINYINT(1) DEFAULT 1, createdAt DATETIME NOT NULL, updatedAt DATETIME NOT NULL);
             CREATE TABLE system_config (key VARCHAR(255) PRIMARY KEY, value JSON, createdAt DATETIME, updatedAt DATETIME);
             INSERT INTO system_config (key, value) VALUES ('profile_id_slots', '{\"1\":3}');",
        )
        .unwrap();
        Folder(folder)
    }

    fn database(&self) -> PathBuf {
        self.0.join("database.db")
    }

    fn side(&self) -> Arc<Side> {
        side_on(&self.database())
    }

    fn has(&self, config: &Value) {
        let conn = crate::db::for_tests(self.database());
        conn.execute(
            "INSERT OR REPLACE INTO config_profiles (id, config, isActive) VALUES (1, ?1, 1)",
            [config.to_string()],
        )
        .unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn side_on(database: &Path) -> Arc<Side> {
    let asks = Asks {
        accounts: true,
        playlists: false,
    };
    side_asking(database, asks)
}

fn side_asking(database: &Path, asks: Asks) -> Arc<Side> {
    let security = Arc::new(Security::new(Settings::defaults()));
    Side::new(database.to_path_buf(), KEY, security, asks)
}

fn playlist() -> Value {
    json!({ "providerType": "m3u", "m3uUrl": "http://x.invalid/a" })
}

fn portal(mac: &str) -> Value {
    json!({
        "providerType": "stalker", "hostname": "portal.invalid", "port": 80,
        "contextPath": "stalker_portal", "stbType": "MAG254", "mac": mac,
    })
}

fn xtream() -> Value {
    json!({
        "providerType": "xtream", "hostname": "tv.invalid", "port": 80,
        "username": "ann", "password": "word",
    })
}

async fn says(side: &Side, op: &str) -> String {
    let asked = json!({ "op": op, "args": { "cmd": "http://cdn.invalid/1", "ms": 5 } });
    side.answer(&asked).await
}

const DOWN: &str = r#"{"down":true}"#;

#[tokio::test]
async fn the_client_is_the_active_profiles() {
    let folder = Folder::new();
    let side = folder.side();
    assert_eq!(side.now(), Now::Nobody);
    assert_eq!(says(&side, "channels").await, DOWN);
    // No profile, then a playlist: Node's.
    assert_eq!(side.switch(false, Value::Null, true).await, Ok(Now::Node));
    let list = json!({
        "providerType": "m3u", "hostname": "x.invalid", "port": 80, "m3uUrl": "http://x.invalid/a",
    });
    folder.has(&list);
    // Even when only a proxy leads out.
    assert_eq!(side.switch(true, Value::Null, false).await, Ok(Now::Node));
    folder.has(&xtream());
    assert_eq!(side.switch(true, Value::Null, true).await, Ok(Now::Xtream));
    assert_eq!(
        says(&side, "channel_link").await,
        r#"{"ok":{"js":{"id":"0","name":"","cmd":"http://cdn.invalid/1"}},"slot":3}"#
    );
    assert_eq!(says(&side, "idle").await, r#"{"ok":true,"slot":0}"#);
    // The wire is off here.
    assert_eq!(says(&side, "alive").await, r#"{"ok":false,"slot":0}"#);
    assert_eq!(
        says(&side, "nothing").await,
        r#"{"failed":null,"paused":false}"#
    );
    folder.has(&portal("00:1A:79:00:00:09"));
    assert_eq!(side.switch(true, Value::Null, true).await, Ok(Now::Stalker));
    assert!(side.xtream.account().is_none());
    let pace: Value = serde_json::from_str(&says(&side, "pace").await).unwrap();
    assert_eq!(pace["ok"]["signIn"], Value::Null);
    assert_eq!(pace["ok"]["hasNoLocks"], false);
    assert!(pace["ok"]["portals"].is_array());
}

/// What is saved does not open: there is no client, not the old one. When the server only says it
/// again, the one there is stays.
#[tokio::test]
async fn a_switch_that_fails_leaves_nobody() {
    let folder = Folder::new();
    let side = folder.side();
    folder.has(&portal("enc:damaged"));
    assert!(side.switch(false, Value::Null, true).await.is_err());
    assert_eq!(says(&side, "channels").await, DOWN);
    folder.has(&portal("00:1A:79:00:00:09"));
    assert_eq!(
        side.switch(false, Value::Null, true).await,
        Ok(Now::Stalker)
    );
    let session = side.stalker.session().unwrap();
    folder.has(&portal("enc:damaged"));
    assert!(side.switch(false, Value::Null, true).await.is_err());
    let still = side.stalker.session().unwrap();
    assert!(Arc::ptr_eq(&session, &still));
    assert!(side.switch(true, Value::Null, true).await.is_err());
    assert!(side.stalker.session().is_none());
    assert_eq!(says(&side, "channels").await, DOWN);
    // Only a proxy leads out, which Node alone may know.
    folder.has(&portal("00:1A:79:00:00:09"));
    assert!(side.switch(true, Value::Null, false).await.is_err());
    assert_eq!(side.now(), Now::Nobody);
}

/// A switch that waited for its turn asks once more whether it is still wanted: it must not undo a newer one.
#[tokio::test]
async fn a_switch_that_came_too_late_does_nothing() {
    let folder = Folder::new();
    let side = folder.side();
    folder.has(&portal("00:1A:79:00:00:09"));
    let is_wanted = AtomicBool::new(true);
    let held = side.switching.lock().await;
    let wanted = || is_wanted.load(Ordering::Acquire);
    let late = side.switch_if(true, Value::Null, true, &wanted);
    let newer = async {
        // The late one waits already.
        tokio::task::yield_now().await;
        is_wanted.store(false, Ordering::Release);
        drop(held);
    };
    let (late, ()) = tokio::join!(late, newer);
    assert_eq!(late, None);
    assert_eq!(side.now(), Now::Nobody);
    is_wanted.store(true, Ordering::Release);
    let made = side.switch_if(true, Value::Null, true, &wanted).await;
    assert_eq!(made, Some(Ok(Now::Stalker)));
}

/// What is kept of the session can't be read: there is no client, so nobody signs in, until it can.
#[tokio::test]
async fn a_session_that_cannot_be_read_is_waited_for() {
    let folder = Folder::new();
    folder.has(&portal("00:1A:79:00:00:09"));
    let change = |sql: &str| {
        let conn = crate::db::for_tests(folder.database());
        conn.execute_batch(sql).unwrap();
    };
    change("ALTER TABLE tokens RENAME TO away");
    let side = folder.side();
    let why = side.switch(false, Value::Null, true).await.unwrap_err();
    assert!(why.starts_with("the stored session can't be read"), "{why}");
    assert_eq!(side.now(), Now::Nobody);
    assert_eq!(says(&side, "channels").await, DOWN);
    change("ALTER TABLE away RENAME TO tokens");
    assert_eq!(
        side.switch(false, Value::Null, true).await,
        Ok(Now::Stalker)
    );
}

/// Two servers on one data folder: the second asks nobody until the first has gone.
#[tokio::test]
async fn one_server_alone_asks() {
    let folder = Folder::new();
    folder.has(&portal("00:1A:79:00:00:09"));
    let first = folder.side();
    assert_eq!(
        first.switch(false, Value::Null, true).await,
        Ok(Now::Stalker)
    );
    let second = folder.side();
    let why = second.switch(false, Value::Null, true).await.unwrap_err();
    assert!(why.starts_with("another server"), "{why}");
    assert_eq!(says(&second, "channels").await, DOWN);
    first.stop().await;
    drop(first);
    assert_eq!(
        second.switch(false, Value::Null, true).await,
        Ok(Now::Stalker)
    );
}

/// A playlist needs no lock: Node downloads it, whoever holds the other one. And a lock that can't be
/// made is said to be that, not another server.
#[tokio::test]
async fn the_lock_is_for_those_who_ask() {
    let folder = Folder::new();
    folder.has(&xtream());
    let first = folder.side();
    assert_eq!(
        first.switch(false, Value::Null, true).await,
        Ok(Now::Xtream)
    );
    let second = folder.side();
    folder.has(&json!({
        "providerType": "m3u", "hostname": "x.invalid", "port": 80, "m3uUrl": "http://x.invalid/a",
    }));
    assert_eq!(second.switch(false, Value::Null, true).await, Ok(Now::Node));
    // The first lets it go when it has no client any more.
    assert_eq!(first.switch(true, Value::Null, true).await, Ok(Now::Node));
    folder.has(&xtream());
    assert_eq!(
        second.switch(true, Value::Null, true).await,
        Ok(Now::Xtream)
    );
    drop(second);
    std::fs::remove_file(folder.0.join(LOCK)).unwrap();
    std::fs::create_dir(folder.0.join(LOCK)).unwrap();
    let why = first.switch(true, Value::Null, true).await.unwrap_err();
    assert!(why.starts_with("provider.lock in the data folder"), "{why}");
}

/// A data folder that became read-only: the lock's file is there from before, and films go on.
#[cfg(unix)]
#[tokio::test]
async fn a_lock_that_cannot_be_written_is_still_a_lock() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Folder::new();
    folder.has(&xtream());
    let lock = folder.0.join(LOCK);
    std::fs::write(&lock, "").unwrap();
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o444)).unwrap();
    let first = folder.side();
    let taken = first.switch(false, Value::Null, true).await;
    assert_eq!(taken, Ok(Now::Xtream));
    let why = folder.side().switch(false, Value::Null, true).await;
    assert!(why.unwrap_err().starts_with("another server"));
}

/// Two servers must never ask with one account: without a lock on a file that can only be read, nobody asks.
#[test]
fn a_file_that_can_only_be_read_must_give_its_lock() {
    let none = || Err(TryLockError::Error(ErrorKind::Unsupported.into()));
    assert_eq!(is_locked(Ok(()), true), Ok(true));
    assert_eq!(is_locked(none(), false), Ok(false));
    assert!(is_locked(none(), true).is_err());
    let held = is_locked(Err(TryLockError::WouldBlock), true);
    assert!(held.unwrap_err().starts_with("another server"));
}

/// Playlists alone: a profile with an account is Node's, whatever is wrong with it, and there is no lock.
#[tokio::test]
async fn playlists_move_alone() {
    let folder = Folder::new();
    let asks = Asks {
        accounts: false,
        playlists: true,
    };
    let side = side_asking(&folder.database(), asks);
    folder.has(&portal("enc:damaged"));
    assert_eq!(side.switch(false, Value::Null, false).await, Ok(Now::Node));
    assert!(!side.is_away());
    folder.has(&playlist());
    assert!(side.switch(true, Value::Null, false).await.is_err());
    assert_eq!(side.switch(true, Value::Null, true).await, Ok(Now::M3u));
    assert!(!folder.0.join(LOCK).exists());
    // The wire is off, so the list can't be had: that is waited out, and Admin is told.
    assert_eq!(says(&side, "channels").await, DOWN);
    let pace: Value = serde_json::from_str(&says(&side, "pace").await).unwrap();
    assert_eq!(pace["ok"]["signIn"]["why"], "away");
    assert!(side.is_away());
    assert_eq!(pace["ok"]["guide"], Value::Null);
    assert_eq!(says(&side, "expiry").await, r#"{"ok":null,"slot":3}"#);
    assert_eq!(says(&side, "alive").await, r#"{"ok":false,"slot":0}"#);
    let message = json!({ "cmd": "x" });
    let live = side.live_call("/__front/channel-link", &message).await;
    assert!(live.unwrap().unwrap_err().starts_with("409"));
    // Rust's own routes ask here too; TMDB is Node's to ask.
    let node = Node::default();
    let doors = Doors {
        node: Door(node.clone()),
        side: Some(side.clone()),
    };
    let answer = doors.ask_provider(Op::Movies, json!({})).await;
    assert!(matches!(answer, Answer::Down));
    assert!(locked(&node.0).is_empty());
    folder.has(&xtream());
    assert_eq!(side.switch(true, Value::Null, true).await, Ok(Now::Node));
    assert!(side.m3u.list().is_none());
    doors.ask_provider(Op::Movies, json!({})).await;
    assert_eq!(locked(&node.0).len(), 1);
}

/// That a title is gone is Node's to hear, whoever asks the provider: only questions about live are answered here.
#[tokio::test]
async fn a_title_that_is_gone_is_told_to_node() {
    let folder = Folder::new();
    folder.has(&xtream());
    let asks = Asks {
        accounts: true,
        playlists: true,
    };
    let side = side_asking(&folder.database(), asks);
    let gone = json!({ "id": "movie_5", "category": "1", "slot": 3, "titles": 0 });
    let is_told = async || side.live_call("/__front/title-gone", &gone).await.is_none();
    assert_eq!(side.now(), Now::Nobody);
    assert!(is_told().await);
    for (profile, now) in [
        (xtream(), Now::Xtream),
        (portal("00:1A:79:00:00:09"), Now::Stalker),
        (playlist(), Now::M3u),
    ] {
        folder.has(&profile);
        assert_eq!(side.switch(true, Value::Null, true).await, Ok(now));
        assert!(is_told().await, "{now:?}");
    }
}

#[derive(Clone, Default)]
struct Node(Arc<Mutex<Vec<String>>>);

impl AskText for Node {
    async fn ask_text(
        &self,
        path: &'static str,
        message: Value,
        _limit: Duration,
    ) -> Result<String, String> {
        locked(&self.0).push(format!("{path} {}", message["op"].as_str().unwrap_or("-")));
        Ok(r#"{"ok":1}"#.into())
    }
}

/// Rust's own routes: Node is asked for what is not the provider's, and for a playlist's titles.
#[tokio::test]
async fn the_door_leads_to_one_side() {
    let folder = Folder::new();
    folder.has(&xtream());
    let side = folder.side();
    let node = Node::default();
    let doors = Doors {
        node: Door(node.clone()),
        side: Some(side.clone()),
    };
    let args = json!({ "id": 5, "series": "0" });
    let answer = doors.ask_provider(Op::MovieLink, args.clone()).await;
    assert!(matches!(answer, Answer::Down));
    side.switch(false, Value::Null, true).await.unwrap();
    // The wire is off, so the file's ending is not known.
    match doors.ask_provider(Op::MovieLink, args.clone()).await {
        Answer::Ok(given) => {
            assert!(given.json.ends_with("/movie/ann/word/5.mp4\"}}"));
            assert_eq!(given.slot, Some(3));
        }
        _ => panic!("no link"),
    }
    assert!(locked(&node.0).is_empty());
    doors.ask_provider(Op::TmdbSeason, json!({})).await;
    let message = json!({ "cmd": "x" });
    let live = side.live_call("/__front/channel-link", &message).await;
    assert!(live.unwrap().unwrap_err().starts_with("409"));
    folder.has(&json!({
        "providerType": "m3u", "hostname": "x.invalid", "port": 80, "m3uUrl": "http://x.invalid/a",
    }));
    side.switch(true, Value::Null, true).await.unwrap();
    doors.ask_provider(Op::MovieLink, args).await;
    assert!(
        side.live_call("/__front/channel-link", &message)
            .await
            .is_none()
    );
    let asked = locked(&node.0).clone();
    let want = [
        "/__front/provider tmdb_season",
        "/__front/provider movie_link",
    ];
    assert_eq!(asked, want);
}
